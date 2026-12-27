//! Requests: small files the command writes under the State root and Katabatic takes up on its
//! next tick. The format is internal; the command is the contract.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::events::{parse_rfc3339, rfc3339};
use crate::identity::Generator;
use crate::launch::current_account;

/// The Requests directory's name, under the State root.
pub const DIRECTORY: &str = "requests";

const SCHEMA: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// Look for work in the target Project now rather than at its next probe.
    CheckNow,
    /// Start the target Project's Trial Child now rather than when its Backing-off wait ends.
    TryAgain,
    /// Abort the target Child. The target is the Child's durable identity (its `child_id` in the
    /// Events database), not a Project name.
    Abort,
}

/// Why a Request was refused. A closed list that later tickets extend; each word is written to the
/// Events database, so a reason once named keeps its word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Refusal {
    /// The target names no configured Project.
    NoSuchProject,
    /// The target Project is disabled.
    Disabled,
    /// The target Project is outside its Awake window.
    Asleep,
    /// The target Project's probe is rate limited.
    RateLimited,
    /// The Request was older than `requests.maxAge` when Katabatic read it.
    Stale,
    /// The Request could not be read, or its schema is not one this build knows.
    Unreadable,
    /// The target Project is not Backing off.
    NotBackingOff,
    /// The target names no running Child: it has ended or never ran.
    NoSuchChild,
    /// The target Project is Paused: nothing is started or probed for it until it resumes.
    Paused,
}

/// A field added here needs a default; see [`crate::events::Event`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "via", rename_all = "kebab-case")]
pub enum Origin {
    /// The command, run by this Unix user. `user` is whatever the writer put in the file, unverified:
    /// anyone who can write `requests/` can name any user, so it is not authenticated.
    Cli { user: String },
    /// The Dashboard. It names no user: the Dashboard has no sign-in, so there is none to record.
    Dashboard,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// Not the event envelope's `id`: this names the Request, not anything logged about it.
    pub id: String,
    pub kind: Kind,
    /// The Project's name; for an abort, the Child's durable identity (its `child_id`).
    pub target: String,
    pub made: SystemTime,
    pub origin: Origin,
}

pub fn path(state_root: &Path) -> PathBuf {
    state_root.join(DIRECTORY)
}

#[derive(Serialize, Deserialize)]
struct Document {
    schema: u32,
    id: String,
    kind: Kind,
    target: String,
    made: String,
    origin: Origin,
}

const EXTENSION: &str = "json";

/// Write `request` whole into the Requests directory, creating it on first need. The file is
/// written under a name the taker ignores and renamed into place, so a taker sees all of a
/// Request or none of it.
pub fn write(state_root: &Path, request: &Request) -> io::Result<PathBuf> {
    let made = rfc3339(request.made).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "request time is before the epoch",
        )
    })?;
    let document = Document {
        schema: SCHEMA,
        id: request.id.clone(),
        kind: request.kind,
        target: request.target.clone(),
        made,
        origin: request.origin.clone(),
    };
    let mut text = serde_json::to_string_pretty(&document).map_err(io::Error::other)?;
    text.push('\n');

    let directory = path(state_root);
    fs::create_dir_all(&directory)?;
    let target = directory.join(format!("{}.{EXTENSION}", request.id));
    let temporary = directory.join(format!(".{}.tmp", request.id));
    fs::write(&temporary, text)
        .and_then(|()| fs::rename(&temporary, &target))
        .inspect_err(|_| {
            let _ = fs::remove_file(&temporary);
        })?;
    Ok(target)
}

/// A Request made by the command, run by the current Unix user, as of `now`.
pub fn from_cli(
    generator: &mut Generator,
    now: SystemTime,
    kind: Kind,
    target: &str,
) -> io::Result<Request> {
    let (_, user) = current_account()?;
    Ok(Request {
        id: generator.next(now)?,
        kind,
        target: target.to_string(),
        made: now,
        origin: Origin::Cli { user },
    })
}

/// A Request made from the Dashboard, as of `now`.
pub fn from_dashboard(
    generator: &mut Generator,
    now: SystemTime,
    kind: Kind,
    target: &str,
) -> io::Result<Request> {
    Ok(Request {
        id: generator.next(now)?,
        kind,
        target: target.to_string(),
        made: now,
        origin: Origin::Dashboard,
    })
}

/// What `take_up` found.
#[derive(Debug, Default)]
pub struct TakenUp {
    pub requests: Vec<Request>,
    /// Files it could not remove. They are left in place and not taken up, so they are not answered
    /// again on each tick, and they do not hold back the files after them.
    pub stuck: Vec<(PathBuf, io::Error)>,
    /// The stem of each file removed but not readable as a Request: unreadable, not JSON, of the
    /// wrong shape, or of a schema this build does not know. `write` names a file for its Request's
    /// id, so the stem lets the waiting command recognise its own Request being refused.
    pub unreadable: Vec<String>,
}

/// Read and remove every Request file, in name order. A file that cannot be read as a Request is
/// removed and reported in `unreadable`. A missing directory holds none.
pub fn take_up(state_root: &Path) -> io::Result<TakenUp> {
    let entries = match fs::read_dir(path(state_root)) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(TakenUp::default()),
        Err(err) => return Err(err),
    };
    let mut files = Vec::new();
    for entry in entries {
        let file = entry?.path();
        if file.extension().is_some_and(|e| e == EXTENSION) {
            files.push(file);
        }
    }
    files.sort();

    let mut taken = TakenUp::default();
    for file in files {
        let text = fs::read_to_string(&file);
        match fs::remove_file(&file) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => {
                taken.stuck.push((file, err));
                continue;
            }
        }
        match text.ok().and_then(|text| parse(&text)) {
            Some(request) => taken.requests.push(request),
            None => taken.unreadable.push(
                file.file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
            ),
        }
    }
    Ok(taken)
}

/// What the running Katabatic said of a Request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Accepted,
    Refused(Refusal),
}

/// The answer to the Request `id` in the Events database, `None` until one is written. Reads
/// through the published view only and never opens the database for writing, so it is safe beside
/// the running Katabatic. An event this build cannot read is no answer.
pub fn answer(state_root: &Path, id: &str) -> rusqlite::Result<Option<Answer>> {
    #[derive(Deserialize)]
    struct Line {
        event: String,
        request: String,
        reason: Option<Refusal>,
    }

    let file = state_root.join(crate::events_database::FILE_NAME);
    let db =
        rusqlite::Connection::open_with_flags(file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    // No cut-off on the event id: it comes from Katabatic's clock and `id` from the CLI's, so the
    // two cannot be ordered.
    let mut statement = db.prepare(
        "SELECT event FROM events_v1
         WHERE kind IN ('request-accepted', 'request-refused')
           AND json_extract(event, '$.request') = ?1 ORDER BY id",
    )?;
    let lines = statement.query_map([id], |row| row.get::<_, String>(0))?;
    for line in lines {
        let Ok(line) = serde_json::from_str::<Line>(&line?) else {
            continue;
        };
        if line.request != id {
            continue;
        }
        match (line.event.as_str(), line.reason) {
            ("request-accepted", _) => return Ok(Some(Answer::Accepted)),
            ("request-refused", Some(reason)) => return Ok(Some(Answer::Refused(reason))),
            _ => {}
        }
    }
    Ok(None)
}

fn parse(text: &str) -> Option<Request> {
    let document: Document = serde_json::from_str(text).ok()?;
    if document.schema != SCHEMA {
        return None;
    }
    Some(Request {
        id: document.id,
        kind: document.kind,
        target: document.target,
        made: parse_rfc3339(&document.made)?,
        origin: document.origin,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("katabatic-requests-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample(id: &str) -> Request {
        Request {
            id: id.to_string(),
            kind: Kind::CheckNow,
            target: "alpha".to_string(),
            made: parse_rfc3339("2026-12-25T10:00:00Z").unwrap(),
            origin: Origin::Cli {
                user: "jordan".to_string(),
            },
        }
    }

    #[test]
    fn a_written_request_is_taken_up_and_its_file_removed() {
        let root = scratch("round-trip");
        let request = sample("one");
        let file = write(&root, &request).unwrap();
        assert!(file.starts_with(path(&root)));

        assert_eq!(take_up(&root).unwrap().requests, vec![request]);
        assert_eq!(fs::read_dir(path(&root)).unwrap().count(), 0);
    }

    #[test]
    fn an_abort_request_carries_a_child_id_as_its_target() {
        let root = scratch("abort-round-trip");
        let request = Request {
            kind: Kind::Abort,
            target: "01945f2c-0000-7000-8000-000000000001".to_string(),
            ..sample("one")
        };
        let file = write(&root, &request).unwrap();
        assert!(
            fs::read_to_string(file)
                .unwrap()
                .contains(r#""kind": "abort""#)
        );

        assert_eq!(take_up(&root).unwrap().requests, vec![request]);
    }

    #[test]
    fn writing_leaves_no_temporary_file() {
        let root = scratch("no-temporary");
        let file = write(&root, &sample("one")).unwrap();

        let names: Vec<_> = fs::read_dir(path(&root))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(names, vec![file]);
    }

    #[test]
    fn a_missing_directory_holds_no_requests() {
        let root = scratch("missing");
        assert_eq!(take_up(&root).unwrap().requests, Vec::new());
    }

    #[test]
    fn an_unreadable_file_is_removed_and_reported_by_its_stem() {
        let root = scratch("unreadable");
        write(&root, &sample("one")).unwrap();
        fs::write(path(&root).join("bad.json"), "not json").unwrap();

        let taken = take_up(&root).unwrap();
        assert_eq!(taken.requests, vec![sample("one")]);
        assert_eq!(taken.unreadable, vec!["bad".to_string()]);
        assert_eq!(fs::read_dir(path(&root)).unwrap().count(), 0);
    }

    #[test]
    fn a_request_of_an_unknown_schema_is_not_taken_up() {
        let root = scratch("unknown-schema");
        let file = write(&root, &sample("one")).unwrap();
        let text = fs::read_to_string(&file).unwrap();
        assert!(text.contains("\"schema\": 1"));
        fs::write(&file, text.replace("\"schema\": 1", "\"schema\": 2")).unwrap();

        let taken = take_up(&root).unwrap();
        assert_eq!(taken.requests, Vec::new());
        assert_eq!(taken.unreadable, vec!["one".to_string()]);
        assert_eq!(fs::read_dir(path(&root)).unwrap().count(), 0);
    }

    #[test]
    fn a_file_that_cannot_be_removed_does_not_block_the_rest() {
        let root = scratch("unremovable");
        fs::create_dir_all(path(&root).join("a.json")).unwrap();
        write(&root, &sample("z")).unwrap();

        assert_eq!(take_up(&root).unwrap().requests, vec![sample("z")]);
    }

    #[test]
    fn a_cli_request_carries_the_current_user_and_a_fresh_id() {
        let now = parse_rfc3339("2026-12-25T10:00:00Z").unwrap();
        let mut generator = Generator::new();
        let first = from_cli(&mut generator, now, Kind::CheckNow, "alpha").unwrap();
        let second = from_cli(&mut generator, now, Kind::CheckNow, "alpha").unwrap();

        assert_ne!(first.id, second.id);
        assert_eq!(first.made, now);
        assert_eq!(first.target, "alpha");
        let (_, user) = current_account().unwrap();
        assert_eq!(first.origin, Origin::Cli { user });
    }

    #[test]
    fn a_dashboard_request_has_no_user_and_survives_a_round_trip() {
        let root = scratch("dashboard-round-trip");
        let now = parse_rfc3339("2026-12-25T10:00:00Z").unwrap();
        let request = from_dashboard(&mut Generator::new(), now, Kind::TryAgain, "alpha").unwrap();
        let file = write(&root, &request).unwrap();

        assert!(
            fs::read_to_string(file)
                .unwrap()
                .contains(r#""via": "dashboard""#)
        );
        assert_eq!(request.origin, Origin::Dashboard);
        assert_eq!(take_up(&root).unwrap().requests, vec![request]);
    }

    #[test]
    fn an_answer_sorting_before_the_request_id_is_found() {
        let root = scratch("answer-sorts-lower");
        let id = "ffffffff-ffff-7fff-bfff-ffffffffffff";
        let mut writer = crate::events::Writer::new(&root, Vec::new()).unwrap();
        let accepted = crate::events::Event::RequestAccepted {
            request: id.to_string(),
            kind: Kind::CheckNow,
            target: "alpha".to_string(),
            origin: Origin::Cli {
                user: "jordan".to_string(),
            },
        };
        writer
            .write(parse_rfc3339("2026-12-25T10:00:00Z").unwrap(), &accepted)
            .unwrap();

        assert_eq!(answer(&root, id).unwrap(), Some(Answer::Accepted));
    }

    #[test]
    fn an_unreadable_request_is_answered_though_its_refusal_names_no_target() {
        let root = scratch("answer-unreadable");
        let id = "01945f2c-0000-7000-8000-00000000000d";
        let mut writer = crate::events::Writer::new(&root, Vec::new()).unwrap();
        let refused = crate::events::Event::RequestRefused {
            request: id.to_string(),
            kind: None,
            target: None,
            origin: None,
            reason: Refusal::Unreadable,
        };
        writer
            .write(parse_rfc3339("2026-12-25T10:00:00Z").unwrap(), &refused)
            .unwrap();

        assert_eq!(
            answer(&root, id).unwrap(),
            Some(Answer::Refused(Refusal::Unreadable))
        );
    }

    #[test]
    fn the_try_again_kind_and_not_backing_off_refusal_keep_their_words() {
        assert_eq!(
            serde_json::to_string(&Kind::TryAgain).unwrap(),
            r#""try-again""#
        );
        assert_eq!(
            serde_json::to_string(&Refusal::NotBackingOff).unwrap(),
            r#""not-backing-off""#
        );
    }
}
