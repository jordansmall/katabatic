//! The read model is how Katabatic's readers see the Events database: read-only, and honest
//! about why there is nothing to show.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::child;
use katabatic::events::{Event, Open, Writer};
use katabatic::events_database::FILE_NAME;
use katabatic::read_model::{
    self, ChildResult, HistoryFilter, Holder, Outcome, Reason, RequestAnswer, Unavailable,
};
use katabatic::requests::{Kind, Origin, Refusal};
use katabatic::schedule;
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
             CREATE VIEW children_v2 AS SELECT id FROM source;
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
             CREATE VIEW children_v2 AS SELECT id FROM source;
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
    // Skipped where the file system refuses a name that is not UTF-8 (EILSEQ), as macOS's always
    // do and ZFS does with utf8only: no state root there can have such a path.
    if let Err(e) = fs::create_dir_all(&root) {
        let _ = fs::remove_dir_all(root.parent().unwrap());
        assert_eq!(e.raw_os_error(), Some(libc::EILSEQ), "{e}");
        eprintln!("skipped: the file system refuses a name that is not UTF-8");
        return;
    }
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

    let first = model.feed(none, None, None, 3, &[]).unwrap();

    assert_eq!(page_requests(&first), ["r5", "r4", "r3"]);
    assert_eq!(first.older.as_deref(), Some(first.entries[2].id.as_str()));
    let second = model
        .feed(none, first.older.as_deref(), None, 3, &[])
        .unwrap();
    assert_eq!(page_requests(&second), ["r2", "r1"]);
    assert_eq!(second.older, None);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_feed_page_exactly_the_size_asked_has_no_older_page() {
    let (root, model) = seeded("feed-exact", &accepted_requests(3));

    let page = model
        .feed(read_model::FeedFilter::default(), None, None, 3, &[])
        .unwrap();

    assert_eq!(page_requests(&page), ["r3", "r2", "r1"]);
    assert_eq!(page.older, None);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_feed_cursor_naming_no_event_answers_the_newest_page() {
    let (root, model) = seeded("feed-cursor", &accepted_requests(3));
    let none = read_model::FeedFilter::default();
    let newest = model.feed(none, None, None, 3, &[]).unwrap();
    let known = newest.entries[1].id.clone();

    let unknown = model
        .feed(none, Some("no-such-event"), None, 2, &[])
        .unwrap();
    let named = model.feed(none, Some(&known), None, 2, &[]).unwrap();

    assert_eq!(page_requests(&unknown), ["r3", "r2"]);
    assert_eq!(unknown.before, None);
    assert_eq!(page_requests(&named), ["r1"]);
    assert_eq!(named.before, Some(known.as_str()));
    let _ = fs::remove_dir_all(&root);
}

fn box_built(project: &str, result: &str) -> Event {
    Event::BoxBuilt {
        project: project.into(),
        result: result.into(),
        output: String::new(),
        seconds: 1,
    }
}

fn demand_changed(project: &str) -> Event {
    Event::DemandChanged {
        project: project.into(),
        research: 0,
        work: 1,
        recover: 0,
        security: 0,
    }
}

fn box_started(project: &str) -> Event {
    Event::BoxStarted {
        project: project.into(),
        slot: 1,
        child: 1,
        child_id: None,
        issue: Some("1".into()),
        source: None,
        phase: None,
        pass_log: None,
    }
}

fn child_claimed(project: &str) -> Event {
    Event::ChildClaimed {
        project: project.into(),
        slot: 1,
        child: 1,
        child_id: None,
        issue: Some("1".into()),
        source: None,
        record_id: None,
    }
}

fn paused(project: &str) -> Event {
    Event::Paused {
        project: project.into(),
        made: None,
        origin: None,
        ends: "2026-01-01T12:00:00Z".into(),
    }
}

/// The `event` tag of each entry on a feed page, in page order.
fn page_kinds(page: &read_model::FeedPage) -> Vec<String> {
    page.entries
        .iter()
        .map(|entry| match &entry.reading {
            read_model::Reading::Known { fields, .. }
            | read_model::Reading::Unknown { fields, .. } => {
                fields["event"].as_str().unwrap().to_string()
            }
            _ => "raw".to_string(),
        })
        .collect()
}

#[test]
fn routine_events_are_hidden_from_the_feed_unless_asked_for() {
    let (root, model) = seeded(
        "feed-routine",
        &[
            box_built("alpha", "passed"),
            demand_changed("alpha"),
            box_started("alpha"),
            child_claimed("alpha"),
            box_built("alpha", "failed"),
            paused("alpha"),
            // Only a passed build is routine; a timeout is worth reading.
            box_built("alpha", "timed-out"),
            started("alpha", 1, 1, 1),
        ],
    );
    let hidden = read_model::FeedFilter::default();
    let shown = read_model::FeedFilter {
        routine: true,
        ..hidden
    };
    let box_built_only = read_model::FeedFilter {
        kind: Some("box-built"),
        ..hidden
    };

    let by_default = model.feed(hidden, None, None, 10, &[]).unwrap();
    let asked_for = model.feed(shown, None, None, 10, &[]).unwrap();
    let of_a_kind = model.feed(box_built_only, None, None, 10, &[]).unwrap();

    assert_eq!(
        page_kinds(&by_default),
        ["child-started", "box-built", "paused", "box-built"]
    );
    assert_eq!(asked_for.entries.len(), 8);
    assert_eq!(page_kinds(&of_a_kind), ["box-built"; 3]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn project_and_kind_narrow_the_feed_alone_and_together() {
    let abort_of_a_child = Event::RequestAccepted {
        request: "r2".into(),
        kind: Kind::Abort.into(),
        target: "alpha".into(),
        origin: Origin::Dashboard.into(),
    };
    let (root, model) = seeded(
        "feed-narrow",
        &[
            // A Child's own `kind` field is not the event's kind.
            started("beta", 1, 1, 1),
            box_started("alpha"),
            box_built("alpha", "passed"),
            box_built("beta", "failed"),
            paused("alpha"),
            paused("beta"),
            // Aimed at the Project alpha, which it names as its target.
            accepted("r1", "alpha"),
            // Aimed at a Child, so it belongs to no Project, though the target reads "alpha".
            abort_of_a_child,
            Event::Resumed {
                project: "alpha".into(),
            },
        ],
    );
    let ask = |project, kind| {
        let filter = read_model::FeedFilter {
            project,
            kind,
            routine: false,
        };
        page_kinds(&model.feed(filter, None, None, 10, &[]).unwrap())
    };

    assert_eq!(
        ask(Some("alpha"), None),
        ["resumed", "request-accepted", "paused"]
    );
    assert_eq!(ask(None, Some("paused")), ["paused", "paused"]);
    assert_eq!(ask(Some("beta"), Some("paused")), ["paused"]);
    assert_eq!(ask(Some("alpha"), Some("request-accepted")).len(), 1);
    assert_eq!(ask(None, None).len(), 7);
    // The Project's routine events stay hidden, but a routine kind asked for shows.
    assert_eq!(
        ask(Some("beta"), None),
        ["paused", "box-built", "child-started"]
    );
    assert_eq!(ask(Some("alpha"), Some("box-built")), ["box-built"]);
    assert_eq!(ask(Some("alpha"), Some("box-started")), ["box-started"]);
    assert_eq!(ask(Some("beta"), Some("box-started")), Vec::<String>::new());
    // `work` names no event, so it is ignored rather than matched against the Child's field.
    assert_eq!(ask(None, Some("work")), ask(None, None));
    let with_routine = read_model::FeedFilter {
        project: Some("alpha"),
        kind: None,
        routine: true,
    };
    assert_eq!(
        page_kinds(&model.feed(with_routine, None, None, 10, &[]).unwrap()),
        [
            "resumed",
            "request-accepted",
            "paused",
            "box-built",
            "box-started"
        ]
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_size_cap_counts_only_the_rows_the_filter_kept() {
    let mut events = vec![paused("alpha"), paused("alpha"), paused("alpha")];
    events.extend((0..5).map(|_| paused("beta")));
    let (root, model) = seeded("feed-cap", &events);
    let alpha = read_model::FeedFilter {
        project: Some("alpha"),
        ..Default::default()
    };

    let first = model.feed(alpha, None, None, 2, &[]).unwrap();
    let second = model
        .feed(alpha, first.older.as_deref(), None, 2, &[])
        .unwrap();

    assert_eq!(first.entries.len(), 2);
    assert!(first.older.is_some());
    assert_eq!(second.entries.len(), 1);
    assert_eq!(second.older, None);
    let ids: Vec<_> = first
        .entries
        .iter()
        .chain(&second.entries)
        .map(|e| &e.id)
        .collect();
    let mut newest_first = ids.clone();
    newest_first.sort_by(|a, b| b.cmp(a));
    assert_eq!(ids, newest_first);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_project_or_kind_nothing_names_is_ignored_as_if_not_asked() {
    let (root, model) = seeded("feed-ignored", &[paused("alpha"), paused("beta")]);
    let nothing_names = read_model::FeedFilter {
        project: Some("nowhere"),
        kind: Some("from-the-future"),
        routine: true,
    };

    let page = model.feed(nothing_names, None, None, 10, &[]).unwrap();

    assert_eq!(
        page.filter,
        read_model::FeedFilter {
            routine: true,
            ..Default::default()
        }
    );
    assert_eq!(page_kinds(&page), ["paused", "paused"]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_project_only_the_status_file_names_is_known() {
    let (root, model) = seeded("feed-status-project", &[paused("alpha")]);
    let gamma = read_model::FeedFilter {
        project: Some("gamma"),
        ..Default::default()
    };

    let page = model
        .feed(gamma, None, None, 10, &["gamma".to_string()])
        .unwrap();

    assert_eq!(page.filter, gamma);
    assert!(page.entries.is_empty());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_project_and_kind_in_the_table_but_newer_than_the_page_are_still_known() {
    let (root, model) = seeded(
        "feed-beyond-the-page",
        &[
            paused("beta"),
            Event::Resumed {
                project: "alpha".into(),
            },
        ],
    );
    let newest = model
        .feed(read_model::FeedFilter::default(), None, None, 1, &[])
        .unwrap();
    let ask = read_model::FeedFilter {
        project: Some("alpha"),
        kind: Some("resumed"),
        routine: false,
    };

    // The only older row is beta's `paused`: alpha and `resumed` are in the table, not on the page.
    let page = model
        .feed(ask, Some(newest.entries[0].id.as_str()), None, 10, &[])
        .unwrap();

    assert_eq!(page.filter, ask);
    assert!(page.entries.is_empty());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_raw_row_stays_in_the_feed_unless_a_project_or_kind_is_asked_for() {
    let root = scratch("feed-raw");
    let mut writer = Writer::new(&root, Vec::new()).unwrap();
    writer.write(SystemTime::now(), &paused("alpha")).unwrap();
    drop(writer);
    // The Writer only writes this build's events, so the other lines go in as a foreign writer
    // would leave them; their ids sort after the Writer's, so they are the newest.
    let mut db = katabatic::events_database::open(&root.join(FILE_NAME)).unwrap();
    let tx = db.transaction().unwrap();
    katabatic::events_database::insert(
        &tx,
        "zzz-1",
        r#"{"schema":99,"at":"2026-01-01T00:00:00Z","event":"paused"}"#,
    )
    .unwrap();
    katabatic::events_database::insert(
        &tx,
        "zzz-2",
        r#"{"schema":99,"at":"2026-01-01T00:00:00Z","event":"paused","project":"alpha"}"#,
    )
    .unwrap();
    tx.commit().unwrap();
    drop(db);
    let model = read_model::open(&root).unwrap();
    let ask = |project, kind| {
        let filter = read_model::FeedFilter {
            project,
            kind,
            routine: false,
        };
        page_kinds(&model.feed(filter, None, None, 10, &[]).unwrap())
    };

    assert_eq!(ask(None, None), ["raw", "raw", "paused"]);
    let routine = read_model::FeedFilter {
        routine: true,
        ..Default::default()
    };
    assert_eq!(
        page_kinds(&model.feed(routine, None, None, 10, &[]).unwrap()),
        ["raw", "raw", "paused"]
    );
    assert_eq!(ask(Some("alpha"), None), ["paused"]);
    assert_eq!(ask(None, Some("paused")), ["paused"]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_projects_of_a_feed_are_the_status_files_and_every_one_read() {
    let (root, model) = seeded(
        "feed-projects",
        &[
            paused("alpha"),
            paused("beta"),
            box_built("gamma", "passed"),
        ],
    );
    let beta = read_model::FeedFilter {
        project: Some("beta"),
        ..Default::default()
    };

    let page = model
        .feed(beta, None, None, 10, &["delta".to_string()])
        .unwrap();

    // gamma's only row is routine, so it is read but not kept; it is still a choice to offer.
    let names: Vec<_> = page.projects.iter().map(String::as_str).collect();
    assert_eq!(names, ["alpha", "beta", "delta", "gamma"]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_root_whose_events_are_all_routine_has_read_rows_though_none_is_kept() {
    let (root, model) = seeded("feed-all-routine", &[box_built("alpha", "passed")]);

    let page = model
        .feed(read_model::FeedFilter::default(), None, None, 10, &[])
        .unwrap();

    assert!(page.entries.is_empty());
    assert!(page.read_any);
    let _ = fs::remove_dir_all(&root);
}

/// A `child-ended` of `project`'s Child `child`, keyed by `id`, with the given words.
fn ended(
    project: &str,
    child: u64,
    id: u64,
    outcome: Option<&str>,
    recover: Option<&str>,
    reason: Option<&str>,
) -> Event {
    Event::ChildEnded {
        project: project.into(),
        slot: 1,
        child,
        child_id: Some(child_id(id)),
        issue: None,
        source: None,
        exit: "exited".into(),
        code: Some(0),
        signal: None,
        reason: reason.map(Into::into),
        time_limit_seconds: None,
        outcome: outcome.map(Into::into),
        recover: recover.map(Into::into),
        note: None,
        why: None,
        settle_reason: None,
        pr_url: None,
        child_log: format!("/var/lib/katabatic/projects/{project}/logs/child-{child}.log"),
        pass_logs: Vec::new(),
        stopped_on_request: false,
    }
}

#[test]
fn a_child_reads_back_with_typed_facts_and_keeps_a_word_this_build_has_no_case_for() {
    let (root, model) = seeded(
        "typed-child",
        &[
            started("demo", 1, 11, 1),
            ended("demo", 11, 1, Some("complete"), Some("landed"), None),
            started("demo", 1, 12, 2),
            ended("demo", 12, 2, None, None, Some("nothing-to-do")),
            started("demo", 1, 13, 3),
            ended(
                "demo",
                13,
                3,
                Some("from-later"),
                Some("from-later"),
                Some("from-later"),
            ),
        ],
    );
    let read = |id| {
        model
            .child(&child_id(id))
            .expect("readable")
            .expect("the Child is there")
    };

    let complete = read(1);
    assert_eq!(complete.number, 11);
    assert_eq!(complete.kind, Some(Open::Known(schedule::Kind::Work)));
    assert_eq!(
        complete.outcome,
        Some(Open::Known(child::Outcome::Complete))
    );
    assert_eq!(
        complete.recover,
        Some(Open::Known(child::RecoverOutcome::Landed))
    );
    assert_eq!(complete.reason, None);

    let idle = read(2);
    assert_eq!(idle.number, 12);
    assert_eq!(idle.outcome, None);
    assert_eq!(idle.reason, Some(Open::Known(child::Reason::NothingToDo)));

    let later = read(3);
    let word = || serde_json::json!("from-later");
    assert_eq!(later.outcome, Some(Open::Unknown(word())));
    assert_eq!(later.reason, Some(Open::Unknown(word())));
    assert_eq!(later.recover, Some(Open::Unknown(word())));
    let _ = fs::remove_dir_all(&root);
}

/// The `(outcome, recover, reason)` words a Child can end with, and the result each comes to.
type Ending = (
    Option<&'static str>,
    Option<&'static str>,
    Option<&'static str>,
    ChildResult,
);

/// Every ending this build has a case for, and one with words it has none for.
const ENDINGS: [Ending; 10] = [
    (Some("complete"), None, None, ChildResult::Succeeded),
    (None, Some("landed"), None, ChildResult::Succeeded),
    (None, None, Some("nothing-to-do"), ChildResult::FoundNothing),
    (
        None,
        None,
        Some("none-dispatchable"),
        ChildResult::FoundNothing,
    ),
    (
        None,
        None,
        Some("nothing-claimed"),
        ChildResult::FoundNothing,
    ),
    (Some("failed"), None, None, ChildResult::Failed),
    (None, None, Some("box-absent"), ChildResult::Failed),
    (None, Some("released"), None, ChildResult::Failed),
    (None, None, None, ChildResult::Failed),
    (
        Some("from-later"),
        Some("from-later"),
        Some("from-later"),
        ChildResult::Failed,
    ),
];

#[test]
fn an_ended_child_succeeded_found_nothing_or_failed() {
    let mut events = Vec::new();
    for (at, (outcome, recover, reason, _)) in ENDINGS.iter().enumerate() {
        let n = at as u64 + 1;
        events.push(started("demo", 1, n, n));
        events.push(ended("demo", n, n, *outcome, *recover, *reason));
    }
    let (root, model) = seeded("child-result", &events);
    for (at, (outcome, recover, reason, expected)) in ENDINGS.iter().enumerate() {
        let child = model
            .child(&child_id(at as u64 + 1))
            .expect("readable")
            .expect("the Child is there");
        let words = (outcome, recover, reason);
        assert_eq!(child.result(), *expected, "{words:?}");
        assert_eq!(
            ChildResult::of_words(*outcome, *recover, *reason),
            *expected,
            "{words:?}"
        );
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_history_filter_keeps_the_failed_children_of_its_project() {
    // Odd numbers belong to alpha, even to beta; each is seeded and ended in number order.
    let mut events = Vec::new();
    for (at, (outcome, recover, reason, _)) in ENDINGS.iter().enumerate() {
        let n = at as u64 + 1;
        let project = if n % 2 == 1 { "alpha" } else { "beta" };
        events.push(started(project, 1, n, n));
        events.push(ended(project, n, n, *outcome, *recover, *reason));
    }
    let (root, model) = seeded("history-filter", &events);
    let numbers = |filter: HistoryFilter| -> Vec<u64> {
        model
            .history(filter, None, None, None, 100)
            .expect("readable")
            .children
            .iter()
            .map(|child| child.number)
            .collect()
    };

    let failures = HistoryFilter {
        project: None,
        failures_only: true,
    };
    assert_eq!(numbers(failures), [10, 9, 8, 7, 6]);
    let alpha_failures = HistoryFilter {
        project: Some("alpha"),
        ..failures
    };
    assert_eq!(numbers(alpha_failures), [9, 7]);
    assert_eq!(
        numbers(HistoryFilter::default()),
        [10, 9, 8, 7, 6, 5, 4, 3, 2, 1]
    );
    let _ = fs::remove_dir_all(&root);
}

/// Four of `demo`'s Children, each followed by one event of `demo`'s own (a pause after the odd
/// ones, a Request after the even), and by a pause and a Request of `other`'s that belong to none
/// of `demo`'s pages.
fn history_with_events() -> Vec<Event> {
    let mut events = Vec::new();
    for n in 1..=4 {
        events.push(started("demo", 1, n, n));
        events.push(ended("demo", n, n, Some("merged"), None, None));
        events.push(if n % 2 == 1 {
            paused("demo")
        } else {
            accepted(&format!("r{n}"), "demo")
        });
        events.push(paused("other"));
        events.push(accepted(&format!("o{n}"), "other"));
    }
    events
}

/// The `event` tag of each of `history`'s Project events, with a Request's id or a pause's Project.
fn events_of(history: &read_model::History) -> Vec<String> {
    history
        .events
        .iter()
        .map(|event| match &event.reading {
            read_model::Reading::Known { fields, .. } => {
                let tag = fields["event"].as_str().unwrap();
                let name = fields.get("request").or_else(|| fields.get("project"));
                format!("{tag} {}", name.and_then(|name| name.as_str()).unwrap())
            }
            _ => "unread".to_string(),
        })
        .collect()
}

#[test]
fn one_history_call_carries_its_projects_requests_and_pauses_within_the_page() {
    let (root, model) = seeded("history-events", &history_with_events());
    let demo = HistoryFilter {
        project: Some("demo"),
        failures_only: false,
    };

    // The newest page ends at Child 3, so its span runs from that Child's finish up: the pause
    // right after it shows here with the Request after Child 4, and nothing before.
    let first = model.history(demo, None, None, None, 2).unwrap();
    assert_eq!(first.older.as_deref(), Some(child_id(3).as_str()));
    assert_eq!(events_of(&first), ["request-accepted r4", "paused demo"]);

    // The Older page starts below Child 3 and ends where the first began.
    let older = model
        .history(demo, None, Some(&child_id(3)), None, 2)
        .unwrap();
    assert_eq!(older.older, None);
    assert_eq!(events_of(&older), ["request-accepted r2", "paused demo"]);

    // A `through` page reads events to the depth cap, not the size.
    let through = model
        .history(demo, None, None, Some(&child_id(2)), 1)
        .unwrap();
    assert_eq!(through.children.len(), 3);
    assert_eq!(
        events_of(&through),
        ["request-accepted r4", "paused demo", "request-accepted r2"]
    );

    let other = HistoryFilter {
        project: Some("other"),
        ..demo
    };
    assert_eq!(
        events_of(&model.history(other, None, None, None, 10).unwrap()).len(),
        8
    );
    let failures = HistoryFilter {
        failures_only: true,
        ..demo
    };
    for filter in [failures, HistoryFilter::default()] {
        let history = model.history(filter, None, None, None, 5).unwrap();
        assert!(history.events.is_empty());
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_event_at_the_finish_of_the_pages_oldest_child_shows_there_and_not_on_the_next_page() {
    // Children 1 and 2 finish at the same second, and a pause lands at that second too. History
    // breaks between them (ties order by id), so the pause sits at the finish of page one's
    // oldest Child while Child 2, which finished at that moment, is on the Older page.
    let root = scratch("history-event-tie");
    let mut writer = Writer::new(&root, Vec::new()).unwrap();
    let at = |seconds: u64| UNIX_EPOCH + Duration::from_secs(1_782_000_000 + seconds);
    writer.write(at(0), &started("demo", 1, 1, 1)).unwrap();
    writer.write(at(1), &started("demo", 1, 2, 2)).unwrap();
    writer
        .write(at(10), &ended("demo", 1, 1, Some("merged"), None, None))
        .unwrap();
    writer
        .write(at(10), &ended("demo", 2, 2, Some("merged"), None, None))
        .unwrap();
    writer.write(at(10), &paused("demo")).unwrap();
    let model = read_model::open(&root).expect("the Writer made the Events database");
    let demo = HistoryFilter {
        project: Some("demo"),
        failures_only: false,
    };

    let first = model.history(demo, None, None, None, 1).unwrap();
    assert_eq!(first.older.as_deref(), Some(child_id(1).as_str()));
    assert_eq!(events_of(&first), ["paused demo"]);

    let older = model
        .history(demo, None, Some(&child_id(1)), None, 1)
        .unwrap();
    assert_eq!(older.children.len(), 1);
    assert_eq!(older.children[0].id.as_deref(), Some(child_id(2).as_str()));
    assert!(events_of(&older).is_empty());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_history_page_holds_children_newest_ended_first_and_says_whether_older_ones_follow() {
    let (root, model) = seeded("history-page", &history_with_events());
    let page = |before: Option<String>, size| {
        let history = model
            .history(
                HistoryFilter::default(),
                None,
                before.as_deref(),
                None,
                size,
            )
            .unwrap();
        let numbers: Vec<u64> = history.children.iter().map(|child| child.number).collect();
        (numbers, history.older)
    };

    assert_eq!(page(None, 3), (vec![4, 3, 2], Some(child_id(2))));
    assert_eq!(page(Some(child_id(2)), 3), (vec![1], None));
    assert_eq!(page(None, 4), (vec![4, 3, 2, 1], None));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_through_page_and_the_failures_only_filter_keep_the_children_they_always_did() {
    // Failures are Children 6 to 10, as in `ENDINGS`; each ends a second after the last.
    let mut events = Vec::new();
    for (at, (outcome, recover, reason, _)) in ENDINGS.iter().enumerate() {
        let n = at as u64 + 1;
        events.push(started("demo", 1, n, n));
        events.push(ended("demo", n, n, *outcome, *recover, *reason));
    }
    let (root, model) = seeded("history-through", &events);
    let failures = HistoryFilter {
        project: None,
        failures_only: true,
    };
    let numbers = |filter, through: Option<String>, size| {
        let history = model
            .history(filter, None, None, through.as_deref(), size)
            .unwrap();
        let numbers: Vec<u64> = history.children.iter().map(|child| child.number).collect();
        (numbers, history.older)
    };

    assert_eq!(numbers(failures, None, 2), (vec![10, 9], Some(child_id(9))));
    assert_eq!(
        numbers(failures, Some(child_id(7)), 1),
        (vec![10, 9, 8, 7], Some(child_id(7)))
    );
    assert_eq!(
        numbers(HistoryFilter::default(), Some(child_id(8)), 1),
        (vec![10, 9, 8], Some(child_id(8)))
    );
    let _ = fs::remove_dir_all(&root);
}

fn page_ids(page: &read_model::FeedPage) -> Vec<String> {
    page.entries.iter().map(|entry| entry.id.clone()).collect()
}

#[test]
fn a_feed_through_an_event_runs_down_to_it_whatever_the_size() {
    let mut events = Vec::new();
    for _ in 0..4 {
        events.push(paused("alpha"));
        events.push(paused("beta"));
    }
    let (root, model) = seeded("feed-through", &events);
    let alpha = read_model::FeedFilter {
        project: Some("alpha"),
        ..Default::default()
    };
    let all = model.feed(alpha, None, None, 10, &[]).unwrap();
    let third = all.entries[2].id.clone();

    let page = model.feed(alpha, None, Some(&third), 1, &[]).unwrap();

    assert_eq!(page_ids(&page), page_ids(&all)[..3]);
    assert_eq!(page.older, Some(third));
    assert!(!page.capped);
    let rest = model
        .feed(alpha, page.older.as_deref(), None, 10, &[])
        .unwrap();
    assert_eq!(page_ids(&rest), page_ids(&all)[3..]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_feed_through_an_event_the_filter_drops_runs_down_to_the_next_row_it_keeps() {
    // Oldest first: a0 a1 (beta mid) a2 a3 (beta top).
    let events = [
        paused("alpha"),
        paused("alpha"),
        paused("beta"),
        paused("alpha"),
        paused("alpha"),
        paused("beta"),
    ];
    let (root, model) = seeded("feed-through-dropped", &events);
    let alpha = read_model::FeedFilter {
        project: Some("alpha"),
        ..Default::default()
    };
    let all = model.feed(alpha, None, None, 10, &[]).unwrap();
    let kept = page_ids(&all);
    let unfiltered = model
        .feed(read_model::FeedFilter::default(), None, None, 10, &[])
        .unwrap();
    let every = page_ids(&unfiltered);

    let newer_than_all = model.feed(alpha, None, Some(&every[0]), 5, &[]).unwrap();
    let between = model.feed(alpha, None, Some(&every[3]), 5, &[]).unwrap();

    assert_eq!(page_ids(&newer_than_all), kept[..1]);
    assert_eq!(newer_than_all.older.as_ref(), Some(&kept[0]));
    assert!(!newer_than_all.capped);
    assert_eq!(page_ids(&between), kept[..2]);
    assert_eq!(between.older.as_ref(), Some(&kept[1]));
    assert!(!between.capped);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_feed_through_stops_at_a_thousand_rows_and_says_it_was_capped() {
    let events: Vec<_> = (0..1005).map(|_| paused("alpha")).collect();
    let (root, model) = seeded("feed-through-cap", &events);
    let none = read_model::FeedFilter::default();
    let all = model.feed(none, None, None, 1005, &[]).unwrap();
    let ids = page_ids(&all);
    let unnamed = "01945f2c-0000-7000-8000-000000000000";

    let past_the_cap = model.feed(none, None, Some(&ids[1004]), 1, &[]).unwrap();
    let names_none = model.feed(none, None, Some(unnamed), 1, &[]).unwrap();
    let at_the_cap = model.feed(none, None, Some(&ids[999]), 1, &[]).unwrap();

    for page in [&past_the_cap, &names_none] {
        assert_eq!(page_ids(page), ids[..1000]);
        assert_eq!(page.older.as_ref(), Some(&ids[999]));
        assert!(page.capped);
    }
    assert_eq!(page_ids(&at_the_cap), ids[..1000]);
    assert_eq!(at_the_cap.older.as_ref(), Some(&ids[999]));
    assert!(!at_the_cap.capped);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_feed_through_no_older_than_the_cursor_keeps_the_size_asked() {
    let (root, model) = seeded("feed-through-newer", &accepted_requests(5));
    let none = read_model::FeedFilter::default();
    let all = model.feed(none, None, None, 5, &[]).unwrap();
    let ids = page_ids(&all);

    let at = model
        .feed(none, Some(&ids[2]), Some(&ids[2]), 1, &[])
        .unwrap();
    let newer = model
        .feed(none, Some(&ids[2]), Some(&ids[0]), 1, &[])
        .unwrap();

    for page in [at, newer] {
        assert_eq!(page_ids(&page), ids[3..4]);
        assert_eq!(page.older.as_ref(), Some(&ids[3]));
        assert!(!page.capped);
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_security_child_reads_back_with_its_source_and_note() {
    let mut start = started("demo", 1, 21, 1);
    if let Event::ChildStarted { kind, .. } = &mut start {
        *kind = "security".into();
    }
    let claim = Event::ChildClaimed {
        project: "demo".into(),
        slot: 1,
        child: 21,
        child_id: Some(child_id(1)),
        issue: None,
        source: Some("advisory".into()),
        record_id: None,
    };
    let mut end = ended("demo", 21, 1, Some("complete"), None, None);
    if let Event::ChildEnded { why, .. } = &mut end {
        *why = Some("2 filed, 1 promoted, 1 dropped".into());
    }
    let (root, model) = seeded("security-child", &[start, claim, end]);

    let read = model
        .child(&child_id(1))
        .expect("readable")
        .expect("the Child is there");

    assert_eq!(read.kind, Some(Open::Known(schedule::Kind::Security)));
    assert_eq!(read.source.as_deref(), Some("advisory"));
    assert_eq!(read.why.as_deref(), Some("2 filed, 1 promoted, 1 dropped"));
    let _ = fs::remove_dir_all(&root);
}
