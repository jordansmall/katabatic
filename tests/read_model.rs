//! The read model is how Katabatic's readers see the Events database: read-only, and honest
//! about why there is nothing to show.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::events::{Event, Writer};
use katabatic::events_database::FILE_NAME;
use katabatic::read_model::{self, Holder, Outcome, Reason, RequestAnswer, Unavailable};
use katabatic::requests::{Kind, Origin, Refusal};
use rusqlite::Connection;

fn scratch(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "katabatic-read-model-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}

#[test]
fn a_state_root_without_an_events_database_is_missing() {
    let root = scratch("missing");

    let opened = read_model::open(&root);

    assert_eq!(opened.err(), Some(Unavailable::Missing));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_directory_where_the_events_database_goes_is_unopenable() {
    let root = scratch("unopenable");
    fs::create_dir(root.join(FILE_NAME)).unwrap();

    let opened = read_model::open(&root);

    match opened.err() {
        Some(Unavailable::Unopenable(why)) => assert!(!why.is_empty(), "keeps why it failed"),
        other => panic!("expected Unopenable, got {other:?}"),
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_events_database_without_the_views_has_no_views() {
    let root = scratch("no-views");
    Connection::open(root.join(FILE_NAME))
        .unwrap()
        .execute_batch("CREATE TABLE unrelated (x INTEGER);")
        .unwrap();

    let opened = read_model::open(&root);

    assert_eq!(opened.err(), Some(Unavailable::NoViews));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_read_that_fails_after_opening_is_unreadable() {
    let root = scratch("unreadable");
    // Opening only counts the views, so views over a dropped table open fine and fail on read.
    Connection::open(root.join(FILE_NAME))
        .unwrap()
        .execute_batch(
            "CREATE TABLE source (id TEXT);
             CREATE VIEW events_v1 AS SELECT id FROM source;
             CREATE VIEW children_v1 AS SELECT id FROM source;
             DROP TABLE source;",
        )
        .unwrap();
    let model = read_model::open(&root).expect("both views exist, so it opens");

    let read = model.has_event("any");

    assert!(
        matches!(read, Err(Unavailable::Unreadable(_))),
        "expected Unreadable, got {read:?}"
    );
    let _ = fs::remove_dir_all(&root);
}

/// Seeds `events` through the real Writer, a second apart, and opens the Read model over them.
fn seeded(name: &str, events: &[Event]) -> (PathBuf, read_model::ReadModel) {
    let root = scratch(name);
    let mut writer = Writer::new(&root, Vec::new()).unwrap();
    for (at, event) in events.iter().enumerate() {
        let at = UNIX_EPOCH + Duration::from_secs(1_782_000_000 + at as u64);
        writer.write(at, event).unwrap();
    }
    let model = read_model::open(&root).expect("the Writer made the Events database");
    (root, model)
}

fn child_id(id: u64) -> String {
    format!("01945f2c-0000-7000-8000-{id:012x}")
}

/// A `child-started` of `project`'s Child `child` in `slot`, keyed by `id`.
fn started(project: &str, slot: u32, child: u64, id: u64) -> Event {
    Event::ChildStarted {
        project: project.into(),
        slot,
        child,
        child_id: Some(child_id(id)),
        kind: "work".into(),
        child_log: format!("/var/lib/katabatic/projects/{project}/logs/child-{child}.log"),
        pin: "0123456789abcdef".into(),
        spindrift_version: "1.0.0".into(),
        configuration_revision: None,
        model_account: None,
    }
}

fn live(slot: u64, project: &str, child: u64) -> Holder<'_> {
    Holder {
        slot,
        project,
        child,
        leftover: false,
    }
}

fn leftover(slot: u64, project: &str, child: u64) -> Holder<'_> {
    Holder {
        leftover: true,
        ..live(slot, project, child)
    }
}

/// The Slot and Child identity of each Child a Slot is paired with.
fn pairs(model: &read_model::ReadModel, holders: &[Holder]) -> Vec<(u64, String)> {
    let found = model.children_of_slots(holders);
    assert_eq!(found.unavailable, None);
    found
        .children
        .into_iter()
        .map(|(slot, child)| (slot, child.id.expect("the Events database keys it")))
        .collect()
}

#[test]
fn a_live_child_is_paired_with_the_row_of_its_project_number_and_slot() {
    let (root, model) = seeded(
        "pairs-live",
        &[
            started("demo", 2, 7, 1),
            started("demo", 3, 7, 2),
            started("other", 2, 7, 3),
        ],
    );

    let paired = pairs(&model, &[live(3, "demo", 7), live(2, "other", 7)]);

    assert_eq!(paired, [(3, child_id(2)), (2, child_id(3))]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_leftover_child_is_paired_with_its_slot_even_when_a_restart_moved_it() {
    let (root, model) = seeded(
        "pairs-leftover",
        &[started("demo", 1, 4, 1), started("other", 2, 9, 2)],
    );

    let paired = pairs(&model, &[leftover(2, "demo", 4), leftover(3, "other", 9)]);

    assert_eq!(paired, [(2, child_id(1)), (3, child_id(2))]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_leftover_never_takes_the_row_a_live_child_holds() {
    let (root, model) = seeded(
        "pairs-taken",
        &[
            started("demo", 1, 4, 1),
            started("demo", 2, 4, 2),
            started("demo", 3, 5, 3),
        ],
    );

    // The live Child of Slot 2 holds the newer row, so the leftover of Slot 3 can only be the older.
    let paired = pairs(&model, &[leftover(3, "demo", 4), live(2, "demo", 4)]);
    assert_eq!(paired, [(2, child_id(2)), (3, child_id(1))]);

    // With no older row, the leftover finds nothing.
    let paired = pairs(&model, &[leftover(1, "demo", 5), live(3, "demo", 5)]);
    assert_eq!(paired, [(3, child_id(3))]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn slots_the_read_model_cannot_answer_for_give_the_reason() {
    let root = scratch("pairs-unreadable");
    Connection::open(root.join(FILE_NAME))
        .unwrap()
        .execute_batch(
            "CREATE TABLE source (id TEXT);
             CREATE VIEW events_v1 AS SELECT id FROM source;
             CREATE VIEW children_v1 AS SELECT id FROM source;
             DROP TABLE source;",
        )
        .unwrap();
    let model = read_model::open(&root).expect("both views exist, so it opens");

    let found = model.children_of_slots(&[live(1, "demo", 4), leftover(2, "demo", 5)]);

    assert!(found.children.is_empty());
    assert!(matches!(
        found.unavailable,
        Some(Unavailable::Unreadable(_))
    ));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_lookup_that_fails_leaves_the_children_the_others_found() {
    let (root, _) = seeded(
        "pairs-partial",
        &[started("demo", 2, 7, 1), started("other", 3, 9, 2)],
    );
    // A child-ended event that is not JSON fails the lookup of the Child it names, and only that
    // one: the settle reason is read from it.
    Connection::open(root.join(FILE_NAME))
        .unwrap()
        .execute(
            "INSERT INTO events (id, at, kind, child_id, event)
             VALUES ('bad', '2026-06-21T00:00:00Z', 'child-ended', ?1, '{')",
            [child_id(2)],
        )
        .unwrap();
    let model = read_model::open(&root).expect("the Events database is still there");

    let found = model.children_of_slots(&[live(2, "demo", 7), leftover(3, "other", 9)]);

    let slots: Vec<_> = found.children.iter().map(|(slot, _)| *slot).collect();
    assert_eq!(slots, [2]);
    assert_eq!(found.children[0].1.id, Some(child_id(1)));
    assert!(matches!(
        found.unavailable,
        Some(Unavailable::Unreadable(_))
    ));
    let _ = fs::remove_dir_all(&root);
}

fn rust_sources(path: &Path, found: &mut Vec<PathBuf>) {
    if path.is_dir() {
        for entry in fs::read_dir(path).unwrap() {
            rust_sources(&entry.unwrap().path(), found);
        }
    } else if path.extension().is_some_and(|ext| ext == "rs") {
        found.push(path.to_path_buf());
    }
}

/// The Program and the scheduler are library modules, so no library module but the Read model
/// itself may name it: readers live in the binaries (the Dashboard, and the command entry points
/// in `main.rs`). That no decision reads the database is a rule the code keeps, and this keeps it.
#[test]
fn no_library_module_the_program_decides_with_names_the_read_model() {
    let src = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/src"));
    let not_the_library = ["bin", "main.rs", "read_model.rs", "lib.rs"];
    let mut sources = Vec::new();
    for entry in fs::read_dir(src).unwrap() {
        let path = entry.unwrap().path();
        if !not_the_library.contains(&path.file_name().unwrap().to_str().unwrap()) {
            rust_sources(&path, &mut sources);
        }
    }

    let naming: Vec<_> = sources
        .iter()
        .filter(|path| {
            let text = fs::read_to_string(path).unwrap();
            text.contains("read_model") || text.contains("ReadModel")
        })
        .collect();

    assert!(naming.is_empty(), "these name the Read model: {naming:?}");
}

fn accepted(request: &str, target: &str) -> Event {
    Event::RequestAccepted {
        request: request.into(),
        kind: Kind::CheckNow.into(),
        target: target.into(),
        origin: Origin::Dashboard.into(),
    }
}

fn model_with(name: &str, events: &[Event]) -> (PathBuf, read_model::ReadModel) {
    let root = scratch(name);
    let mut writer = Writer::new(&root, Vec::new()).unwrap();
    for event in events {
        writer.write(SystemTime::now(), event).unwrap();
    }
    drop(writer);
    let model = read_model::open(&root).unwrap();
    (root, model)
}

#[test]
fn a_request_nothing_has_answered_is_pending() {
    let (root, model) = model_with("answer-pending", &[accepted("other", "demo")]);

    assert_eq!(model.request_answer("r1"), Ok(RequestAnswer::Pending));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_accepted_request_is_answered_with_what_it_asked() {
    let (root, model) = model_with("answer-accepted", &[accepted("r1", "demo")]);

    match model.request_answer("r1").unwrap() {
        RequestAnswer::Answered {
            at,
            kind,
            target,
            outcome,
        } => {
            assert!(at.ends_with('Z'), "the event's time: {at}");
            assert_eq!(kind, Some(Kind::CheckNow));
            assert_eq!(target.as_deref(), Some("demo"));
            assert_eq!(outcome, Outcome::Accepted);
        }
        other => panic!("expected an answer, got {other:?}"),
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_refused_request_is_answered_with_its_typed_reason() {
    let refused = Event::RequestRefused {
        request: "r1".into(),
        kind: Some(Kind::TryAgain.into()),
        target: Some("demo".into()),
        origin: Some(Origin::Dashboard.into()),
        reason: Refusal::NotBackingOff.into(),
    };
    let (root, model) = model_with("answer-refused", &[refused]);

    match model.request_answer("r1").unwrap() {
        RequestAnswer::Answered {
            kind,
            target,
            outcome,
            ..
        } => {
            assert_eq!(kind, Some(Kind::TryAgain));
            assert_eq!(target.as_deref(), Some("demo"));
            assert_eq!(
                outcome,
                Outcome::Refused(Reason::Known(Refusal::NotBackingOff))
            );
        }
        other => panic!("expected an answer, got {other:?}"),
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_refusal_of_an_unreadable_request_names_neither_kind_nor_target() {
    let refused = Event::RequestRefused {
        request: "r1".into(),
        kind: None,
        target: None,
        origin: None,
        reason: Refusal::Unreadable.into(),
    };
    let (root, model) = model_with("answer-unreadable", &[refused]);

    match model.request_answer("r1").unwrap() {
        RequestAnswer::Answered { kind, target, .. } => {
            assert_eq!((kind, target), (None, None));
        }
        other => panic!("expected an answer, got {other:?}"),
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_reason_this_build_does_not_know_keeps_its_text() {
    assert_eq!(Reason::of(Some("stale")), Reason::Known(Refusal::Stale));
    assert_eq!(
        Reason::of(Some("from-the-future")),
        Reason::Unknown(Some("from-the-future".into()))
    );
    assert_eq!(Reason::of(None), Reason::Unknown(None));
}

#[test]
fn an_accepted_answer_whose_kind_this_build_does_not_know_is_still_accepted() {
    let (root, model) = model_with("answer-future-kind", &[accepted("other", "demo")]);
    drop(model);
    // A build from the future wrote a kind this one has no word for; only a raw row can carry it.
    Connection::open(root.join(FILE_NAME))
        .unwrap()
        .execute(
            "INSERT INTO events (id, at, kind, event) VALUES ('future', '2030-01-01T00:00:00Z',
             'request-accepted',
             '{\"event\":\"request-accepted\",\"request\":\"r9\",\"kind\":\"pause-all\",\"target\":\"demo\"}')",
            [],
        )
        .unwrap();
    let model = read_model::open(&root).unwrap();

    match model.request_answer("r9").unwrap() {
        RequestAnswer::Answered {
            kind,
            target,
            outcome,
            ..
        } => {
            assert_eq!(kind, None);
            assert_eq!(target.as_deref(), Some("demo"));
            assert_eq!(outcome, Outcome::Accepted);
        }
        other => panic!("expected an answer, got {other:?}"),
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_check_now_and_a_try_again_belong_to_their_target_project_and_an_abort_to_none() {
    assert_eq!(
        read_model::request_project(Kind::CheckNow, "demo"),
        Some("demo")
    );
    assert_eq!(
        read_model::request_project(Kind::TryAgain, "demo"),
        Some("demo")
    );
    assert_eq!(read_model::request_project(Kind::Abort, "child-1"), None);

    let request = |id: &str, kind: Kind| Event::RequestAccepted {
        request: id.into(),
        kind: kind.into(),
        target: if kind == Kind::Abort {
            "child-1"
        } else {
            "demo"
        }
        .into(),
        origin: Origin::Dashboard.into(),
    };
    let (root, model) = model_with(
        "answer-project",
        &[
            request("check", Kind::CheckNow),
            request("again", Kind::TryAgain),
            request("abort", Kind::Abort),
        ],
    );
    let project = |id| match model.request_answer(id).unwrap() {
        answer @ RequestAnswer::Answered { .. } => answer.project().map(str::to_string),
        other => panic!("expected an answer, got {other:?}"),
    };

    assert_eq!(project("check").as_deref(), Some("demo"));
    assert_eq!(project("again").as_deref(), Some("demo"));
    assert_eq!(project("abort"), None);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_answer_whose_event_sorts_before_the_request_id_is_still_found() {
    // The event id comes from Katabatic's clock and the request id from the CLI's, so the two
    // cannot be ordered: a cut-off on the event id would lose this answer.
    let id = "ffffffff-ffff-7fff-bfff-ffffffffffff";
    let (root, model) = model_with("answer-sorts-lower", &[accepted(id, "alpha")]);

    assert!(matches!(
        model.request_answer(id),
        Ok(RequestAnswer::Answered {
            outcome: Outcome::Accepted,
            ..
        })
    ));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_state_root_whose_path_is_not_text_is_still_read() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let root = scratch("answer-non-utf8").join(OsStr::from_bytes(b"state-\xff"));
    fs::create_dir_all(&root).unwrap();
    let mut writer = Writer::new(&root, Vec::new()).unwrap();
    writer
        .write(SystemTime::now(), &accepted("r1", "demo"))
        .unwrap();
    drop(writer);

    let model = read_model::open(&root).unwrap();

    assert!(matches!(
        model.request_answer("r1"),
        Ok(RequestAnswer::Answered { .. })
    ));
    let _ = fs::remove_dir_all(root.parent().unwrap());
}

/// The Request of each `request-accepted` entry on a feed page, in page order.
fn page_requests(page: &read_model::FeedPage) -> Vec<String> {
    page.entries
        .iter()
        .map(|entry| match &entry.reading {
            read_model::Reading::Known { event, .. } => match &**event {
                Event::RequestAccepted { request, .. } => request.clone(),
                other => panic!("expected request-accepted, got {other:?}"),
            },
            _ => panic!("expected a known event"),
        })
        .collect()
}

fn accepted_requests(count: usize) -> Vec<Event> {
    (1..=count)
        .map(|n| accepted(&format!("r{n}"), "alpha"))
        .collect()
}

#[test]
fn a_feed_page_is_the_newest_events_first_and_names_where_the_older_ones_start() {
    let (root, model) = seeded("feed-paging", &accepted_requests(5));
    let none = read_model::FeedFilter::default();

    let first = model.feed(none, None, 3, &[]).unwrap();

    assert_eq!(page_requests(&first), ["r5", "r4", "r3"]);
    assert_eq!(first.older.as_deref(), Some(first.entries[2].id.as_str()));
    let second = model.feed(none, first.older.as_deref(), 3, &[]).unwrap();
    assert_eq!(page_requests(&second), ["r2", "r1"]);
    assert_eq!(second.older, None);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_feed_page_exactly_the_size_asked_has_no_older_page() {
    let (root, model) = seeded("feed-exact", &accepted_requests(3));

    let page = model
        .feed(read_model::FeedFilter::default(), None, 3, &[])
        .unwrap();

    assert_eq!(page_requests(&page), ["r3", "r2", "r1"]);
    assert_eq!(page.older, None);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_feed_cursor_naming_no_event_answers_the_newest_page() {
    let (root, model) = seeded("feed-cursor", &accepted_requests(3));
    let none = read_model::FeedFilter::default();
    let newest = model.feed(none, None, 3, &[]).unwrap();
    let known = newest.entries[1].id.clone();

    let unknown = model.feed(none, Some("no-such-event"), 2, &[]).unwrap();
    let named = model.feed(none, Some(&known), 2, &[]).unwrap();

    assert_eq!(page_requests(&unknown), ["r3", "r2"]);
    assert_eq!(unknown.before, None);
    assert_eq!(page_requests(&named), ["r1"]);
    assert_eq!(named.before, Some(known.as_str()));
    let _ = fs::remove_dir_all(&root);
}
