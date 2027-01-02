//! The version of a private API resource, from what it is read from and never from its body: the
//! body of the Live view moves with the clock, and building it is what a version lets a request
//! skip. It is the entity tag of the answer.

use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use katabatic::events_database::FILE_NAME;
use katabatic::status_reader;
use katabatic::{pauses, status};

use crate::logs;
use crate::read_model;
use crate::slots;
use crate::usage;

/// A version, as the text of a strong entity tag.
pub struct Version(u64);

impl Version {
    /// `"<hex>"`, the tag as it goes in an `ETag` header.
    pub fn tag(&self) -> String {
        format!("\"{:016x}\"", self.0)
    }

    /// Whether an `If-None-Match` value names this version: `*`, or a comma-separated list with
    /// this tag in it, compared weakly (RFC 9110 section 13.1.2) so a `W/` prefix is ignored, as
    /// a cache that recompressed the body may add one.
    pub fn is_named_by(&self, if_none_match: &str) -> bool {
        let ours = self.tag();
        if_none_match.split(',').any(|candidate| {
            let candidate = candidate.trim();
            candidate == "*" || candidate.strip_prefix("W/").unwrap_or(candidate) == ours
        })
    }
}

/// What every version rests on: the build, so a new build never matches a tag an old one gave.
fn of_build() -> DefaultHasher {
    let mut hasher = DefaultHasher::new();
    env!("KATABATIC_BUILD").hash(&mut hasher);
    hasher
}

/// What the file at `path` is, without reading it: its length, change time and inode, so a file
/// replaced by a rename (as the status writer does) moves it even when the clock did not. A
/// missing file is a value too, so one that appears moves it.
fn stat_of(path: &Path, hasher: &mut DefaultHasher) {
    let stat = fs::metadata(path).ok().map(|meta| {
        let mtime = meta
            .modified()
            .ok()
            .and_then(|at| at.duration_since(UNIX_EPOCH).ok());
        (meta.len(), mtime, meta.ino())
    });
    stat.hash(hasher);
}

/// The version of the events list. It is the same whatever the query, which the URL tells apart.
///
/// Reading it never writes under the State root: it only looks at what is there.
pub fn events(state_root: &Path) -> Version {
    let mut hasher = of_build();
    let _ = events_inputs(state_root, &mut hasher);
    Version(hasher.finish())
}

/// What the events list is read from, which every resource that reads the Events database rests on.
///
/// Returns the Read model it opened, so a caller that reads more of it need not open it again.
fn events_inputs(state_root: &Path, hasher: &mut DefaultHasher) -> Option<read_model::ReadModel> {
    stat_of(&state_root.join(status::FILE), hasher);
    // The files first: the writer's last commit may still be in the `-wal`, and a database
    // replaced or pruned moves them though the newest event does not.
    let database = state_root.join(FILE_NAME);
    stat_of(&database, hasher);
    let mut wal = database.into_os_string();
    wal.push("-wal");
    stat_of(Path::new(&wal), hasher);
    // A database that does not answer is a value, not a failure: it moves when it starts to.
    let model = read_model::open(state_root).ok();
    model
        .as_ref()
        .and_then(|model| model.newest_event().ok())
        .hash(hasher);
    model
}

/// The version of the History resource: the events list's inputs, which hold the Children and the
/// Projects' own events it is read from and the status file's Trackers. It is the same whatever
/// the query, which the URL tells apart. No log is read, so none moves it.
pub fn history(state_root: &Path) -> Version {
    let mut hasher = of_build();
    // Told apart from the other versions, which hash some of the same inputs.
    "history".hash(&mut hasher);
    let _ = events_inputs(state_root, &mut hasher);
    Version(hasher.finish())
}

/// The version of a Child resource: the events list's inputs, which hold the Child's rows and its
/// image builds and the status file's removal days, and each of its logs. A log moves it by what
/// is on disk (it is read for whether it reads as rows) and by the state it is in, which turns
/// from missing to pruned with the clock alone.
pub fn child(state_root: &Path, id: &str, now: SystemTime) -> Version {
    let mut hasher = of_build();
    "child".hash(&mut hasher);
    id.hash(&mut hasher);
    let model = events_inputs(state_root, &mut hasher);
    let found = model.and_then(|model| model.child(id).ok().flatten());
    if let Some(child) = found {
        let removal_days = logs::removal_days(state_root);
        let named = child
            .child_log
            .as_deref()
            .map(|path| (path, child.child_log_at.as_deref()))
            .into_iter()
            .chain(child.pass_logs.iter().map(|path| (path.as_str(), None)));
        for (path, removable_at) in named {
            stat_of(Path::new(path), &mut hasher);
            (logs::log_state(path, removable_at, removal_days, now) as u8).hash(&mut hasher);
        }
    }
    Version(hasher.finish())
}

/// Whether `name` is one directory's name, so a path built from it stays under the State root's
/// projects. The status file is read as it stands, so its names are not trusted.
pub(crate) fn names_one_directory(name: &str) -> bool {
    !(name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']))
}

/// What the pause file of each Project the status names is, in the status's order. A name that is
/// not one directory's name is skipped, as it names nothing under the State root's projects.
fn pause_files(state_root: &Path, hasher: &mut DefaultHasher) {
    let Ok(status) = status_reader::read_tolerant_or_why(state_root) else {
        return;
    };
    for project in &status.projects {
        let name = project.name.as_str();
        if !names_one_directory(name) {
            continue;
        }
        name.hash(hasher);
        stat_of(&pauses::path(state_root, name), hasher);
    }
}

/// What each log a Live Child's peek is read from is, in the status's order of Slots. A log is
/// appended to without the status or the events moving, so the peek would go stale without it.
/// The cost is that every Live poll opens the read model and reads the status file a second time,
/// and the version moves on every write to a running Child's log, so `304`s mostly stop then.
fn peeked_logs(state_root: &Path, hasher: &mut DefaultHasher) {
    let Ok(status) = status_reader::read_tolerant_or_why(state_root) else {
        return;
    };
    let Ok(model) = read_model::open(state_root) else {
        return;
    };
    let held = model.children_of_slots(&slots::holders(&status));
    for slot in status.pool.slots.iter().filter(|slot| slot.state == "busy") {
        if let Some(path) =
            slots::matched(&held.children, slot).and_then(|child| child.child_log.as_deref())
        {
            stat_of(Path::new(path), hasher);
        }
    }
}

/// The version of the Projects resource: the build and the status file, which is all its body
/// reads. An event or a pause file moves the Live view's version but not this one. The clock plays
/// no part: the body holds no time.
pub fn projects(state_root: &Path) -> Version {
    let mut hasher = of_build();
    // Told apart from the other versions, which hash some of the same inputs.
    "projects".hash(&mut hasher);
    stat_of(&state_root.join(status::FILE), &mut hasher);
    Version(hasher.finish())
}

/// The version of the Live view: the events list's inputs, whether actions are on (the body says
/// so, and a restart can switch it on the same build), the pause file of each Project the
/// status names, the log each running Child's peek is read from, and the clock's part in the usage.
///
/// The usage's window moves with each half hour, and its current bucket is averaged over the
/// part of it that has passed, so while any Child's span reaches that bucket the figures move
/// every second. With none, they hold for the half hour. The ages the body also carries are left
/// out: the app counts them itself. A pause file written or removed moves it though the status
/// has not yet been rewritten to say so.
pub fn live(state_root: &Path, now: SystemTime, actions: bool) -> Version {
    let mut hasher = DefaultHasher::new();
    events(state_root).0.hash(&mut hasher);
    pause_files(state_root, &mut hasher);
    peeked_logs(state_root, &mut hasher);
    actions.hash(&mut hasher);
    let now = now
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since| i64::try_from(since.as_secs()).ok())
        .unwrap_or_default();
    let bucket = now.div_euclid(usage::BUCKET_SECS) * usage::BUCKET_SECS;
    bucket.hash(&mut hasher);
    // An unreadable database makes no usage, so only an answer of yes or an unknown one moves it.
    let moving = read_model::open(state_root)
        .and_then(|model| model.has_span_since(bucket))
        .unwrap_or(false);
    moving.then_some(now).hash(&mut hasher);
    Version(hasher.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use katabatic::events::{Event, Writer, parse_rfc3339};

    /// A half hour's start, so a few seconds after it are in the same half hour.
    const HALF_HOUR: u64 = 1_800_000_000;

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + std::time::Duration::from_secs(seconds)
    }

    /// A State root whose Events database holds a Child that started at `started` and, when
    /// `ended` says, ended; its `child-ended` event is `ended`.
    fn root_with(label: &str, started: &str, ended: Option<&str>) -> std::path::PathBuf {
        root_with_log(label, started, ended, "/l/child-7.log")
    }

    /// `root_with`, the Child's log at `log`.
    fn root_with_log(
        label: &str,
        started: &str,
        ended: Option<&str>,
        log: &str,
    ) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "katabatic-dashboard-version-{label}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let mut writer = Writer::new(&root, Vec::new()).unwrap();
        let id = Some("01945f2c-0000-7000-8000-000000000007".to_string());
        let begun = Event::ChildStarted {
            project: "demo".into(),
            slot: 1,
            child: 7,
            child_id: id.clone(),
            kind: "work".into(),
            child_log: log.into(),
            pin: "0123456789abcdef".into(),
            spindrift_version: "1.0.0".into(),
            configuration_revision: None,
            model_account: None,
        };
        writer
            .write(parse_rfc3339(started).unwrap(), &begun)
            .unwrap();
        if let Some(ended) = ended {
            let done = Event::ChildEnded {
                project: "demo".into(),
                slot: 1,
                child: 7,
                child_id: id,
                source: None,
                issue: None,
                exit: "exited".into(),
                code: Some(0),
                signal: None,
                reason: None,
                time_limit_seconds: None,
                outcome: None,
                recover: None,
                settle_reason: None,
                child_log: log.into(),
                pass_logs: Vec::new(),
                stopped_on_request: false,
                note: None,
                why: None,
                pr_url: None,
            };
            writer.write(parse_rfc3339(ended).unwrap(), &done).unwrap();
        }
        root
    }

    #[test]
    fn the_live_version_moves_each_second_while_a_child_runs() {
        let root = root_with("running", "2027-01-15T07:59:00Z", None);
        let (now, later) = (
            live(&root, at(HALF_HOUR + 10), false),
            live(&root, at(HALF_HOUR + 11), false),
        );
        assert_ne!(now.tag(), later.tag());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_live_version_holds_through_a_half_hour_when_no_child_reaches_it() {
        // Ended before the half hour began, so no bucket of it is partly spent.
        let root = root_with("idle", "2027-01-15T07:00:00Z", Some("2027-01-15T07:10:00Z"));
        let first = live(&root, at(HALF_HOUR + 10), false).tag();
        assert_eq!(first, live(&root, at(HALF_HOUR + 11), false).tag());
        assert_eq!(first, live(&root, at(HALF_HOUR + 1799), false).tag());
        // The window slides by a bucket.
        assert_ne!(first, live(&root, at(HALF_HOUR + 1800), false).tag());
        fs::remove_dir_all(&root).unwrap();
    }

    /// A status naming slot 1 as held by `demo`'s running Child 7, as the writer wrote it.
    fn write_running_status(root: &Path) {
        use katabatic::status::{
            Applied, ChildStatus, Katabatic, Pool, Slot, SlotState, Status, write,
        };
        let status = Status {
            katabatic: Katabatic {
                spindrift_version: "1.0.0".into(),
                configuration_revision: None,
                build: "/nix/store/x-katabatic".into(),
                applied: Applied {
                    build: "/nix/store/x-katabatic".into(),
                    at: "2027-01-15T07:00:00Z".into(),
                },
                replacement: None,
                log_removal: None,
            },
            pool: Pool {
                size: 2,
                slots: vec![Slot {
                    slot: 1,
                    state: SlotState::Busy,
                    project: Some("demo".into()),
                    child: Some(7),
                }],
                starting_turn: None,
            },
            children: vec![ChildStatus {
                child: 7,
                project: "demo".into(),
                slot: 1,
                kind: "work".into(),
                issue: Some("10".into()),
                source: None,
                started: "2027-01-15T07:00:00Z".into(),
                claimed: None,
                pin: "0123456789abcdef".into(),
                spindrift_version: "1.0.0".into(),
                configuration_revision: None,
                waiting: None,
            }],
            leftovers: Vec::new(),
            projects: Vec::new(),
        };
        write(root, at(HALF_HOUR), &status).unwrap();
    }

    #[test]
    fn the_live_version_moves_when_a_running_childs_log_grows() {
        let log =
            std::env::temp_dir().join(format!("katabatic-version-log-{}", std::process::id()));
        fs::write(&log, "one\n").unwrap();
        let root = root_with_log(
            "log-grows",
            "2027-01-15T07:00:00Z",
            None,
            log.to_str().unwrap(),
        );
        write_running_status(&root);
        let before = live(&root, at(HALF_HOUR + 10), false);
        assert_eq!(before.tag(), live(&root, at(HALF_HOUR + 10), false).tag());
        fs::write(&log, "one\ntwo\n").unwrap();
        assert_ne!(before.tag(), live(&root, at(HALF_HOUR + 10), false).tag());
        fs::remove_dir_all(&root).unwrap();
        fs::remove_file(&log).unwrap();
    }

    #[test]
    fn the_live_version_moves_with_whether_actions_are_on() {
        let root = root_with(
            "actions",
            "2027-01-15T07:00:00Z",
            Some("2027-01-15T07:10:00Z"),
        );
        let now = at(HALF_HOUR + 10);
        assert_ne!(live(&root, now, true).tag(), live(&root, now, false).tag());
        fs::remove_dir_all(&root).unwrap();
    }

    type Leftover<'a> = (&'a str, fn() -> Event);

    /// `root_with`'s running Child, then each of `leftovers` written at its time: the way a later
    /// Katabatic closes a row it finds left running.
    fn root_with_leftovers(label: &str, leftovers: &[Leftover]) -> std::path::PathBuf {
        let root = root_with(label, "2027-01-15T07:00:00Z", None);
        let mut writer = Writer::new(&root, Vec::new()).unwrap();
        for (time, event) in leftovers {
            writer
                .write(parse_rfc3339(time).unwrap(), &event())
                .unwrap();
        }
        root
    }

    fn gone() -> Event {
        Event::LeftoverChildGone {
            project: "demo".into(),
            slot: 1,
            child: 7,
            child_id: Some("01945f2c-0000-7000-8000-000000000007".into()),
            child_log: "/l/child-7.log".into(),
            issue: None,
            source: None,
        }
    }

    fn asked_to_stop() -> Event {
        Event::LeftoverChildAskedToStop {
            project: "demo".into(),
            slot: 1,
            child: 7,
            child_id: Some("01945f2c-0000-7000-8000-000000000007".into()),
            child_log: "/l/child-7.log".into(),
            issue: None,
            source: None,
        }
    }

    #[test]
    fn the_live_version_holds_when_a_leftover_child_went_before_the_half_hour() {
        let root = root_with_leftovers("leftover-gone", &[("2027-01-15T07:10:00Z", gone)]);
        assert_eq!(
            live(&root, at(HALF_HOUR + 10), false).tag(),
            live(&root, at(HALF_HOUR + 11), false).tag()
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_live_version_moves_while_a_leftover_child_is_only_asked_to_stop() {
        let root =
            root_with_leftovers("leftover-asked", &[("2027-01-15T07:10:00Z", asked_to_stop)]);
        assert_ne!(
            live(&root, at(HALF_HOUR + 10), false).tag(),
            live(&root, at(HALF_HOUR + 11), false).tag()
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_live_version_moves_when_a_leftover_child_went_in_the_half_hour() {
        // The ask closed the row before the half hour; the child's `leftover-child-gone` is in it.
        let root = root_with_leftovers(
            "leftover-late",
            &[
                ("2027-01-15T07:10:00Z", asked_to_stop),
                ("2027-01-15T08:00:05Z", gone),
            ],
        );
        assert_ne!(
            live(&root, at(HALF_HOUR + 10), false).tag(),
            live(&root, at(HALF_HOUR + 11), false).tag()
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_live_version_moves_each_second_through_the_half_hour_a_child_ended_in() {
        let root = root_with(
            "ended",
            "2027-01-15T07:00:00Z",
            Some("2027-01-15T08:00:05Z"),
        );
        assert_ne!(
            live(&root, at(HALF_HOUR + 10), false).tag(),
            live(&root, at(HALF_HOUR + 11), false).tag()
        );
        fs::remove_dir_all(&root).unwrap();
    }
}
