//! The Dashboard's own reading of the Events files. It names only the fields it shows and
//! ignores the rest, so a writer that adds a field or an event kind does not break it.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::events::parse_rfc3339;
use serde_json::Value;

use crate::history::{self, day_number, heading};
use crate::ledger::{self, palette_slot};
use crate::pages::{compact_duration, escape};
use crate::query::{Offset, Query, local};

/// How many of the most recent lines the page shows.
const LIMIT: usize = 200;

/// `YYYY-MM-DD.jsonl`; anything else in the directory is not an Events file.
fn is_day_file(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    let Some(day) = name.strip_suffix(".jsonl") else {
        return false;
    };
    day.len() == 10
        && day.bytes().enumerate().all(|(at, byte)| match at {
            4 | 7 => byte == b'-',
            _ => byte.is_ascii_digit(),
        })
}

/// One thing to show: a line to interpret, or a row that is already known to be raw.
enum Entry {
    Line {
        day: String,
        line: String,
    },
    /// `day` is the UTC day of the file the row came from; none when no file was involved.
    Raw {
        day: Option<String>,
        shown: String,
        why: String,
    },
}

struct Recent {
    entries: Vec<Entry>,
    /// The Project of every interpreted event read, whether or not the filter keeps it.
    projects: BTreeSet<String>,
    /// The kind (`event`) of every interpreted event read, likewise.
    kinds: BTreeSet<String>,
    /// A non-blank line was read, kept or not: tells a root with no events from one whose events
    /// the filter hides.
    read_any: bool,
}

/// The Events lines `filter` keeps, newest first, at most `LIMIT`. Files are `<UTC day>.jsonl`,
/// so name order is time order; a line within a file is appended after the ones before it. Also
/// the Projects and kinds of every event read: a filter naming one that is missing from them
/// kept nothing, so it read every file and the sets are complete.
fn recent(state_root: &Path, filter: Filter<'_>) -> Recent {
    let dir = state_root.join("events");
    let mut entries = Vec::new();
    let mut projects = BTreeSet::new();
    let mut kinds = BTreeSet::new();
    let mut read_any = false;
    let unlisted = |error: std::io::Error| Entry::Raw {
        day: None,
        shown: dir.display().to_string(),
        why: format!("Shown raw, not interpreted: this directory could not be listed ({error})."),
    };
    let listing = match fs::read_dir(&dir) {
        Ok(listing) => listing,
        // Katabatic has not written an event yet.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Recent {
                entries,
                projects,
                kinds,
                read_any,
            };
        }
        Err(error) => {
            return Recent {
                entries: vec![unlisted(error)],
                projects,
                kinds,
                read_any,
            };
        }
    };
    let mut files = Vec::new();
    for entry in listing {
        match entry {
            Ok(entry) if is_day_file(&entry.path()) => files.push(entry.path()),
            Ok(_) => {}
            Err(error) => entries.push(unlisted(error)),
        }
    }
    files.sort();
    for path in files.iter().rev() {
        let day = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        // Bytes, not a string: one line torn mid-character must not hide the lines around it.
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) => {
                entries.push(Entry::Raw {
                    day: Some(day),
                    shown: path.display().to_string(),
                    why: format!(
                        "Shown raw, not interpreted: this file could not be read ({error})."
                    ),
                });
                continue;
            }
        };
        entries.extend(
            bytes
                .split(|&byte| byte == b'\n')
                .rev()
                .filter(|line| !line.iter().all(u8::is_ascii_whitespace))
                .inspect(|_| read_any = true)
                .filter_map(|line| match String::from_utf8(line.to_vec()) {
                    Ok(line) => match read_line(&line) {
                        Reading::Event(fields) => {
                            if let Some(name) = fields.get("project").filter(|v| !v.is_null()) {
                                projects.insert(plain(name));
                            }
                            kinds.extend(text(&fields, "event").map(str::to_string));
                            filter.keeps(Some(&fields))
                        }
                        Reading::Raw(_) => filter.keeps(None),
                    }
                    .then(|| Entry::Line {
                        day: day.clone(),
                        line,
                    }),
                    Err(_) => filter.keeps(None).then(|| Entry::Raw {
                        day: Some(day.clone()),
                        shown: String::from_utf8_lossy(line).into_owned(),
                        why: "Shown raw, not interpreted: it is not valid UTF-8 (a write may \
                              have been cut short)."
                            .into(),
                    }),
                }),
        );
        if entries.len() >= LIMIT {
            break;
        }
    }
    entries.truncate(LIMIT);
    Recent {
        entries,
        projects,
        kinds,
        read_any,
    }
}

/// What the query narrows the feed to. Values are compared as received.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Filter<'a> {
    project: Option<&'a str>,
    kind: Option<&'a str>,
    routine: bool,
}

impl<'a> Filter<'a> {
    /// An empty `project` or `kind` is absent, and `routine` is on only for exactly `1`.
    fn from_query(query: &Query<'a>) -> Self {
        let named = |name| query.get(name).filter(|value| !value.is_empty());
        Filter {
            project: named("project"),
            kind: named("kind"),
            routine: query.get("routine") == Some("1"),
        }
    }

    /// Whether the feed shows a row: `event` is the interpreted event, none for a line shown
    /// raw. A raw row has no project or kind to match, so it stays only while neither is asked
    /// for, and it is never routine.
    fn keeps(&self, event: Option<&Fields>) -> bool {
        let Some(fields) = event else {
            return self.project.is_none() && self.kind.is_none();
        };
        let project = fields.get("project").filter(|value| !value.is_null());
        self.project
            .is_none_or(|wanted| project.map(plain).as_deref() == Some(wanted))
            && self
                .kind
                .is_none_or(|wanted| text(fields, "event") == Some(wanted))
            && (self.routine || self.kind.is_some() || !is_routine(fields))
    }
}

/// An event that is the feed's background noise: a box that built and passed, a change of
/// demand, a box starting, a Child claimed. A box that failed or timed out is never routine.
fn is_routine(fields: &Fields) -> bool {
    match text(fields, "event") {
        Some("box-built") => text(fields, "result") == Some("passed"),
        Some("demand-changed" | "box-started" | "child-claimed") => true,
        _ => false,
    }
}

/// One interpreted event: an object that carries the marker this Dashboard was built for.
pub type Fields = serde_json::Map<String, Value>;

/// Every interpreted event, in the order written (files by name, lines as appended). Unlike
/// `recent` it is not capped, so an old Child is still found. Lines that are not interpreted
/// are skipped here; the Events page is where they are shown raw.
pub fn interpreted(state_root: &Path) -> Vec<Fields> {
    read_events(state_root).0
}

/// A path is named once however many of its reads failed.
fn note_unreadable(unreadable: &mut Vec<String>, path: String) {
    if !unreadable.contains(&path) {
        unreadable.push(path);
    }
}

/// `interpreted`, plus every path that could not be read, so a reader that must not pass over
/// an absence in silence can name it. A missing `events/` is not one: nothing was written yet.
fn read_events(state_root: &Path) -> (Vec<Fields>, Vec<String>) {
    let dir = state_root.join("events");
    let mut events = Vec::new();
    let mut unreadable = Vec::new();
    let listing = match fs::read_dir(&dir) {
        Ok(listing) => listing,
        Err(error) => {
            if error.kind() != ErrorKind::NotFound {
                note_unreadable(&mut unreadable, dir.display().to_string());
            }
            return (events, unreadable);
        }
    };
    let mut files = Vec::new();
    for entry in listing {
        match entry {
            Ok(entry) if is_day_file(&entry.path()) => files.push(entry.path()),
            Ok(_) => {}
            Err(_) => note_unreadable(&mut unreadable, dir.display().to_string()),
        }
    }
    files.sort();
    for path in files {
        let Ok(bytes) = fs::read(&path) else {
            unreadable.push(path.display().to_string());
            continue;
        };
        for line in bytes.split(|&byte| byte == b'\n') {
            if let Some(fields) = std::str::from_utf8(line).ok().and_then(interpret) {
                events.push(fields);
            }
        }
    }
    (events, unreadable)
}

fn interpret(line: &str) -> Option<Fields> {
    match serde_json::from_str::<Value>(line) {
        Ok(Value::Object(fields))
            if fields.get("schema").and_then(Value::as_u64) == Some(SCHEMA) =>
        {
            Some(fields)
        }
        _ => None,
    }
}

fn text<'a>(fields: &'a Fields, key: &str) -> Option<&'a str> {
    fields.get(key).and_then(Value::as_str)
}

/// The Pass log paths one event names: `passLog` on a started box, `passLogs` on an ended Child.
fn pass_logs(event: &Fields) -> Vec<&str> {
    let mut paths: Vec<&str> = text(event, "passLog").into_iter().collect();
    paths.extend(
        event
            .get("passLogs")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str),
    );
    paths
}

/// What the events of one Child say about it.
#[derive(Default)]
pub(crate) struct Child {
    pub(crate) project: String,
    pub(crate) child: String,
    /// The `at` of its `child-started`.
    pub(crate) started: Option<String>,
    pub(crate) kind: Option<String>,
    pub(crate) slot: Option<String>,
    pub(crate) ended: bool,
    /// The `at` of the first event that ended it. For a `leftover-child-gone` or
    /// `leftover-child-ended` that is when the next run noticed the Child had gone,
    /// not when it ended.
    pub(crate) ended_at: Option<String>,
    pub(crate) outcome: Option<String>,
    pub(crate) recover: Option<String>,
    pub(crate) reason: Option<String>,
    pub(crate) note: Option<String>,
    /// The `why` of its `child-ended`: the settled record's note text.
    pub(crate) why: Option<String>,
    /// The `settleReason` of its `child-ended`, when it carried one.
    pub(crate) settle_reason: Option<String>,
    pub(crate) issue: Option<String>,
    pub(crate) pr_url: Option<String>,
    /// A late `pr-merged` for its Project and issue came after it ended. Only `history` sets it.
    pub(crate) merged_later: bool,
    pub(crate) child_log: Option<String>,
    /// The `at` of the newest event of this Child that names the Child log.
    pub(crate) child_log_at: Option<String>,
    pub(crate) pass_logs: Vec<String>,
    /// The `phase` of its newest `box-started`; none when that event carried none.
    pub(crate) phase: Option<String>,
}

/// Every Child, in the order its `child-started` was written, from one reading of the Events.
/// Child ids restart on a fresh run, so a Child's own events end where the same id starts
/// again. The next Katabatic run writes the `leftover-child-gone` / `leftover-child-ended` of a
/// Child it finds left behind, and its `leftover-child-asked-to-stop` of one it asks to stop,
/// possibly after that run started the same id itself, so those are applied to every Child of
/// that id, and kept only when their `childLog` is that Child's.
pub(crate) fn children(state_root: &Path) -> Vec<Child> {
    children_of(interpreted(state_root))
}

fn children_of(events: Vec<Fields>) -> Vec<Child> {
    let mut all: Vec<Child> = Vec::new();
    // Indexes into `all` per (project, child id); the last is the one still receiving events.
    let mut by_key: HashMap<(String, String), Vec<usize>> = HashMap::new();
    for event in events {
        let (Some(project), Some(id)) = (text(&event, "project"), event.get("child").map(plain))
        else {
            continue;
        };
        let key = (project.to_string(), id);
        let kind = text(&event, "event").unwrap_or("");
        let at = text(&event, "at").map(str::to_string);
        if matches!(
            kind,
            "leftover-child-asked-to-stop" | "leftover-child-gone" | "leftover-child-ended"
        ) {
            for &index in by_key.get(&key).into_iter().flatten() {
                let child = &mut all[index];
                if child.child_log.is_none()
                    || text(&event, "childLog") != child.child_log.as_deref()
                {
                    continue;
                }
                // The Child may still be running after an ask to stop, so that only freshens
                // the log's time.
                if kind != "leftover-child-asked-to-stop" {
                    child.ended = true;
                    if child.ended_at.is_none() {
                        child.ended_at = at.clone();
                    }
                    if child.issue.is_none() {
                        child.issue = event.get("issue").map(plain);
                    }
                }
                child.child_log_at = at.clone();
            }
            continue;
        }
        if kind == "child-started" {
            by_key.entry(key.clone()).or_default().push(all.len());
            all.push(Child {
                project: key.0.clone(),
                child: key.1.clone(),
                started: at.clone(),
                slot: event.get("slot").map(plain),
                kind: event.get("kind").map(plain),
                ..Child::default()
            });
        }
        let Some(&index) = by_key.get(&key).and_then(|indexes| indexes.last()) else {
            continue;
        };
        let child = &mut all[index];
        if matches!(kind, "child-claimed" | "child-ended")
            && let Some(issue) = event.get("issue")
        {
            child.issue = Some(plain(issue));
        }
        if kind == "child-ended" {
            child.ended = true;
            if child.ended_at.is_none() {
                child.ended_at = at.clone();
            }
            child.outcome = event.get("outcome").map(plain);
            child.recover = event.get("recover").map(plain);
            child.reason = event.get("reason").map(plain);
            // Rows written before `nothing-claimed` existed called this ending `failed`.
            if child.reason.as_deref() == Some("failed")
                && child.issue.is_none()
                && event
                    .get("code")
                    .is_some_and(|code| code.as_u64() == Some(0))
            {
                child.reason = Some("nothing-claimed".into());
            }
            child.note = event.get("note").map(plain);
            child.why = event.get("why").map(plain);
            child.settle_reason = event.get("settleReason").map(plain);
            child.pr_url = text(&event, "prUrl").map(str::to_string);
        }
        if matches!(kind, "child-started" | "child-ended") && child.child_log.is_none() {
            child.child_log = text(&event, "childLog").map(str::to_string);
        }
        if child.child_log.is_some() && text(&event, "childLog") == child.child_log.as_deref() {
            child.child_log_at = at;
        }
        if kind == "box-started" {
            child.phase = text(&event, "phase").map(str::to_string);
        }
        if matches!(kind, "box-started" | "child-ended") {
            for path in pass_logs(&event) {
                if !child.pass_logs.iter().any(|known| known == path) {
                    child.pass_logs.push(path.to_string());
                }
            }
        }
    }
    all
}

/// How many Children History shows. Distinct from `LIMIT`, which counts Events lines.
const HISTORY_LIMIT: usize = 200;

/// The Children that have ended, newest ended first, and the Events paths that could not be
/// read, which may have held more. Children that ended at the same moment keep start order,
/// oldest start first. One whose `ended_at` is not a timestamp (a hand-edited file) comes
/// after every one that is, so it cannot split a day's group.
pub struct History {
    pub children: Vec<Child>,
    /// The Projects of every ended Child, sorted, before `keep` narrowed them: the choices a
    /// filter offers must not shrink to the one chosen.
    pub projects: Vec<String>,
    pub unreadable: Vec<String>,
}

/// Marks `merged_later` on the Child each late `pr-merged` in `merges` belongs to. Such an event
/// names no Child, so it goes to the latest Child of its Project and issue that ended at or
/// before it. Timestamps have whole-second resolution, so a merge in the second its Child ended
/// still counts. A Child whose time is not a timestamp cannot be placed before anything.
fn mark_merged_later(children: &mut [Child], merges: &[Fields]) {
    for event in merges {
        let (Some(project), Some(issue), Some(merged_at)) = (
            text(event, "project"),
            event.get("issue").map(plain),
            text(event, "at").and_then(parse_rfc3339),
        ) else {
            continue;
        };
        if event.get("late").and_then(Value::as_bool) != Some(true) {
            continue;
        }
        let target = children
            .iter_mut()
            .filter(|child| child.project == project && child.issue.as_deref() == Some(&issue))
            .filter_map(|child| {
                let ended = child.ended_at.as_deref().and_then(parse_rfc3339)?;
                (child.ended && ended <= merged_at).then_some((ended, child))
            })
            .max_by_key(|(ended, _)| *ended);
        if let Some((_, child)) = target {
            child.merged_later = true;
        }
    }
}

pub fn history(state_root: &Path, keep: impl Fn(&Child) -> bool) -> History {
    let (events, unreadable) = read_events(state_root);
    let (merges, events): (Vec<Fields>, Vec<Fields>) = events
        .into_iter()
        .partition(|event| text(event, "event") == Some("pr-merged"));
    let mut all = children_of(events);
    mark_merged_later(&mut all, &merges);
    let ended: Vec<Child> = all
        .into_iter()
        .filter(|child| child.ended && child.ended_at.is_some())
        .collect();
    let projects: BTreeSet<&str> = ended.iter().map(|child| child.project.as_str()).collect();
    let projects = projects.into_iter().map(str::to_owned).collect();
    let mut children: Vec<Child> = ended.into_iter().filter(|child| keep(child)).collect();
    // Timestamps are UTC RFC 3339, so text order is time order. The sort is stable, so ties
    // keep start order.
    fn ordered(child: &Child) -> Option<&str> {
        child
            .ended_at
            .as_deref()
            .filter(|at| parse_rfc3339(at).is_some())
    }
    children.sort_by(|a, b| ordered(b).cmp(&ordered(a)));
    children.truncate(HISTORY_LIMIT);
    History {
        children,
        projects,
        unreadable,
    }
}

/// A pull request URL, linked only when it is http or https: the value comes from an Events
/// file, and a `javascript:` URL must not become a link.
pub fn pull_request_link(url: &str) -> String {
    if is_web_url(url) {
        format!("<a href=\"{0}\">{0}</a>", escape(url))
    } else {
        escape(url)
    }
}

pub(crate) fn is_web_url(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

/// The Child that started at `started`, with every segment compared as received.
pub(crate) fn find<'a>(
    children: &'a [Child],
    project: &str,
    child: &str,
    started: &str,
) -> Option<&'a Child> {
    children
        .iter()
        .find(|c| c.project == project && c.child == child && c.started.as_deref() == Some(started))
}

/// Whether a log an event names is still on disk.
pub(crate) enum LogState {
    Present,
    Pruned,
    Missing,
}

/// A log absent from disk is `Pruned` when removal is on and `removable_at`, the time of the
/// newest event that names it, is older than the removal days; otherwise `Missing`. Only a
/// path that is not there at all counts as absent: one that cannot be read is `Present`.
pub(crate) fn log_state(
    path: &str,
    removable_at: Option<&str>,
    removal_days: Option<u64>,
) -> LogState {
    if !matches!(fs::metadata(path), Err(error) if error.kind() == ErrorKind::NotFound) {
        return LogState::Present;
    }
    let pruned = removal_days
        .zip(removable_at)
        .is_some_and(|(days, at)| older_than(at, days));
    if pruned {
        LogState::Pruned
    } else {
        LogState::Missing
    }
}

/// The drill-in for one Child, or `None` when no such Child started then.
pub fn render_child(
    state_root: &Path,
    project: &str,
    child: &str,
    started: &str,
    removal_days: Option<u64>,
    query: &Query,
    now: SystemTime,
) -> Option<String> {
    let all = children(state_root);
    let facts = find(&all, project, child, started)?;
    let offset = Offset::from_query(query);
    let outcome = if facts.ended {
        format!(
            "<dd data-outcome data-tone=\"{}\">{}</dd>",
            history::tone(facts).name(),
            escape(history::outcome_text(facts))
        )
    } else {
        "<dd data-outcome>none yet: this Child is still running</dd>".into()
    };
    let instant = |at: &Option<String>| match at.as_deref() {
        Some(at) if parse_rfc3339(at).is_some() => {
            // Slicing out date and HH:MM drops the `Z`, which shifted text would falsely carry.
            let shown = local(at, offset);
            format!(
                "<time datetime=\"{}\">{} {}</time>",
                escape(at),
                &shown[..10],
                &shown[11..16]
            )
        }
        Some(at) => escape(at),
        None => "unknown".into(),
    };
    let duration = if facts.ended {
        history::duration(facts).map_or("unknown".into(), compact_duration)
    } else {
        // A start in the future (a clock set back) is as recent as one can be.
        let since = facts
            .started
            .as_deref()
            .and_then(parse_rfc3339)
            .and_then(|start| {
                let epoch = start.duration_since(UNIX_EPOCH).ok()?.as_secs();
                let age = now.duration_since(start).unwrap_or(Duration::ZERO);
                Some(format!(
                    ", <span class=\"since\" data-since=\"{epoch}\">{}</span>",
                    compact_duration(age.as_secs())
                ))
            });
        format!("still running{}", since.unwrap_or_default())
    };
    let slot = palette_slot(project);
    let pull_request = facts
        .pr_url
        .as_deref()
        .map_or("none".into(), pull_request_link);
    let shown = |value: &Option<String>| value.as_deref().map_or("none".into(), escape);
    let logs = ledger::open_logs(
        facts,
        query,
        removal_days,
        &format!("/child/{project}/{child}/{started}"),
        false,
    );
    Some(format!(
        "<h1>Child {} of {}, started {}</h1>\n<section aria-label=\"Child\" data-colour=\"{slot}\">\n\
         <dl>\n<dt>Project</dt><dd><span data-colour=\"{slot}\"></span>{}</dd>\n\
         <dt>Kind</dt><dd>{}</dd>\n<dt>Issue</dt><dd>{}</dd>\n<dt>Slot</dt><dd>{}</dd>\n\
         <dt>Outcome</dt>{outcome}\n<dt>Note</dt><dd>{}</dd>\n<dt>Why</dt><dd>{}</dd>\n\
         <dt>Started</dt><dd>{}</dd>\n<dt>Ended</dt><dd>{}</dd>\n\
         <dt>Duration</dt><dd>{duration}</dd>\n\
         <dt>Pull request</dt><dd>{pull_request}</dd>\n</dl>\n{logs}\n</section>",
        escape(child),
        escape(project),
        escape(started),
        escape(project),
        shown(&facts.kind),
        shown(&facts.issue),
        shown(&facts.slot),
        shown(&facts.note),
        shown(&facts.why),
        instant(&facts.started),
        instant(&facts.ended_at),
    ))
}

/// A string as itself, anything else as compact JSON.
fn plain(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// The marker this Dashboard was built for, carried on every line.
const SCHEMA: u64 = 1;

/// A line that is not interpreted, shown as written with why.
fn raw_row(line: &str, why: &str) -> String {
    format!(
        "<li class=\"raw\">{why} <code>{}</code></li>\n",
        escape(line)
    )
}

/// The fields the row shows as they are written; the kind and the Child are read into the
/// sentence, so the disclosure lists them.
const COLUMNS: [&str; 3] = ["at", "project", "slot"];

/// Every `child-started` as `(project, child id, at, childLog)`, in the order written.
type Starts = Vec<(String, String, String, Option<String>)>;

fn starts(state_root: &Path) -> Starts {
    interpreted(state_root)
        .iter()
        .filter(|event| text(event, "event") == Some("child-started"))
        .filter_map(|event| {
            Some((
                text(event, "project")?.to_string(),
                event.get("child").map(plain)?,
                text(event, "at")?.to_string(),
                text(event, "childLog").map(str::to_string),
            ))
        })
        .collect()
}

/// The leftover events that repeat the `childLog` their Child's `child-started` named.
const LEFTOVER_KINDS: [&str; 3] = [
    "leftover-child-gone",
    "leftover-child-asked-to-stop",
    "leftover-child-ended",
];

/// The drill-in link for the Child an event belongs to. Ids restart on a fresh run, and a
/// Child that fails to start still uses one up, so an id alone can name a different Child:
/// - `child-not-started` is never linked, as that Child has no start.
/// - a leftover event, written by a later run, is linked to the start whose `childLog` it
///   repeats, never to a start of the same id by position.
/// - any other event is linked to its latest start at or before it.
///
/// `None` when no such start is known, or when a segment is not plain: the drill-in route
/// compares its segments as received, so a segment that would need percent-encoding could
/// not be matched.
fn child_href(starts: &Starts, fields: &Fields) -> Option<String> {
    let event = text(fields, "event")?;
    let (project, child, at) = (
        text(fields, "project")?,
        fields.get("child").map(plain)?,
        text(fields, "at")?,
    );
    let same_child =
        |(p, c, _, _): &&(String, String, String, Option<String>)| p == project && *c == child;
    let (_, _, started, _) = if event == "child-not-started" {
        return None;
    } else if LEFTOVER_KINDS.contains(&event) {
        let log = text(fields, "childLog")?;
        starts
            .iter()
            .filter(same_child)
            .find(|(_, _, _, started_log)| started_log.as_deref() == Some(log))?
    } else {
        starts
            .iter()
            .filter(same_child)
            .rfind(|(_, _, started, _)| started.as_str() <= at)?
    };
    child_key(project, &child, started).map(|key| format!("/child/{key}"))
}

/// `<project>/<child>/<started>`, when every segment is plain: the drill-in route and the
/// Ledger's `open` parameter compare it as received, so a segment that would need
/// percent-encoding could not be matched.
pub(crate) fn child_key(project: &str, child: &str, started: &str) -> Option<String> {
    [project, child, started]
        .iter()
        .all(|segment| is_plain(segment))
        .then(|| format!("{project}/{child}/{started}"))
}

/// Non-empty and made only of characters that are the same raw and percent-encoded.
pub(crate) fn is_plain(segment: &str) -> bool {
    !segment.is_empty()
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-._~:".contains(&byte))
}

/// One event as a sentence of HTML. A kind this Dashboard does not know, as from a newer
/// Katabatic, reads as its name, in an element of its own, and then its `why` when it has one;
/// an event with no kind reads as `(no kind)`.
fn sentence(fields: &Fields, child_href: Option<&str>) -> String {
    let kind = text(fields, "event").unwrap_or_default();
    known_sentence(kind, fields, child_href).unwrap_or_else(|| {
        let (child, issue) = naming(fields, child_href);
        let about = match (child, issue) {
            (Some(child), Some(issue)) => format!(" for {child} ({issue})"),
            (Some(name), None) | (None, Some(name)) => format!(" for {name}"),
            (None, None) => String::new(),
        };
        let why = fields
            .get("why")
            .filter(|why| !why.is_null())
            .map(|why| format!(": {}", escape(&plain(why))));
        format!(
            "<span>{}</span>{about}{}",
            escape(if kind.is_empty() { "(no kind)" } else { kind }),
            why.unwrap_or_default()
        )
    })
}

/// An event's value for `key` as escaped text, or `None` when it has none.
fn field(fields: &Fields, key: &str) -> Option<String> {
    fields
        .get(key)
        .filter(|value| !value.is_null())
        .map(|value| escape(&plain(value)))
}

/// How a sentence names the event's Child, linked to `child_href` when given, and its issue as
/// `#N`; each is `None` when the event has none.
fn naming(fields: &Fields, child_href: Option<&str>) -> (Option<String>, Option<String>) {
    let child = field(fields, "child").map(|number| match child_href {
        Some(href) => format!("Child <a href=\"{}\">{number}</a>", escape(href)),
        None => format!("Child {number}"),
    });
    (
        child,
        field(fields, "issue").map(|issue| format!("#{issue}")),
    )
}

/// One event as a sentence of HTML, for the kinds this Dashboard knows; `None` for any other.
/// `child_href` is where the Child's number links to, or `None` to leave it as text.
///
/// The Project and Slot are not repeated here: the row already has a column for each.
fn known_sentence(kind: &str, fields: &Fields, child_href: Option<&str>) -> Option<String> {
    // Every value that reaches a sentence goes through this, so a sentence is never unescaped.
    let field = |key: &str| field(fields, key);
    let (child, issue) = naming(fields, child_href);
    let child = child.unwrap_or_else(|| "A Child".to_string());
    let child_of_issue = match &issue {
        Some(issue) => format!("{child} ({issue})"),
        None => child.clone(),
    };
    let issue = issue.unwrap_or_else(|| "an issue".to_string());
    let or_unknown = |key: &str| field(key).unwrap_or_else(|| "unknown".to_string());
    // Not `field`: a pull request is linked only when it is a web URL, and `pull_request_link`
    // escapes it either way.
    let pull_request = |label: &str, joiner: &str| {
        fields
            .get("prUrl")
            .filter(|url| !url.is_null())
            .map(|url| format!("{joiner}{label}{}", pull_request_link(&plain(url))))
            .unwrap_or_default()
    };
    let after = |key: &str, joiner: &str| {
        field(key)
            .map(|value| format!("{joiner}{value}"))
            .unwrap_or_default()
    };
    let items = |key: &str, separator: &str, one: &dyn Fn(&Value) -> String| -> String {
        let listed: Vec<String> = fields
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(one)
            .collect();
        if listed.is_empty() {
            "none".to_string()
        } else {
            listed.join(separator)
        }
    };
    let member = |value: &Value, key: &str| {
        value
            .get(key)
            .filter(|value| !value.is_null())
            .map(|value| escape(&plain(value)))
            .unwrap_or_default()
    };
    let cause = |cause: &str, detail: String| {
        let cause = escape(cause);
        if detail.is_empty() {
            cause
        } else {
            format!("{cause}: {detail}")
        }
    };
    Some(match kind {
        "child-started" => {
            let kind = field("kind").map(|kind| format!("{kind} "));
            format!("{child} started as a {}Child", kind.unwrap_or_default())
        }
        "child-adopted" => {
            format!("{child_of_issue} was taken up across the upgrade and given an identity")
        }
        "leftover-child-gone" => {
            format!("{child_of_issue} from an earlier Katabatic had already gone")
        }
        "leftover-child-asked-to-stop" => {
            format!("{child_of_issue} from an earlier Katabatic was asked to stop")
        }
        "leftover-child-ended" => format!("{child_of_issue} from an earlier Katabatic ended"),
        "child-not-started" => format!(
            "{child} not started: {}{}",
            or_unknown("why"),
            after("error", " · ")
        ),
        "child-claimed" => format!("{child} claimed {issue}"),
        "box-started" => match field("phase") {
            Some(phase) => format!("{child_of_issue} started a {phase} Box"),
            None => format!("{child_of_issue} started a Box"),
        },
        "waiting-out-a-limit" => format!(
            "{child_of_issue} is waiting out a limit{}",
            after("reset", ", reset ")
        ),
        "waiting-out-a-limit-ended" => format!("{child_of_issue} stopped waiting out a limit"),
        "recover-outcome" => format!("A recover Child settled {issue}: {}", or_unknown("outcome")),
        "child-ended" => {
            let ended = field("outcome")
                .or_else(|| field("reason"))
                .or_else(|| field("exit"))
                .unwrap_or_else(|| "unknown".to_string());
            let code = fields
                .get("code")
                .and_then(Value::as_i64)
                .filter(|code| *code != 0)
                .map(|code| format!(" (exit {code})"));
            format!(
                "{child_of_issue} ended: {ended}{}{}{}{}{}",
                code.unwrap_or_default(),
                after("recover", " · "),
                after("note", " · "),
                after("why", " · "),
                pull_request("pull request ", " · ")
            )
        }
        "report-line-undecodable" => {
            format!("{child} wrote a report line that could not be decoded")
        }
        "turn-expired" => format!("{child}'s turn expired"),
        "held" => {
            let detail = match text(fields, "cause") {
                Some("credentials") => format!(
                    "needs {}",
                    items("need", " or ", &|alternative| {
                        let names: Vec<String> = alternative
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|name| escape(&plain(name)))
                            .collect();
                        names.join(" + ")
                    })
                ),
                Some("foreign-claim") => items("issues", ", ", &|claimed| {
                    format!(
                        "#{} ({})",
                        member(claimed, "issue"),
                        member(claimed, "kind")
                    )
                }),
                Some("runtime") => field("reason").unwrap_or_default(),
                _ => String::new(),
            };
            let name = text(fields, "cause").unwrap_or("unknown cause");
            format!("Project Held: {}", cause(name, detail))
        }
        "hold-ended" => {
            let detail = match text(fields, "cause") {
                Some("foreign-claim") => items("issues", ", ", &|claimed| {
                    format!("#{}", member(claimed, "issue"))
                }),
                Some("runtime") => field("reason").unwrap_or_default(),
                _ => String::new(),
            };
            let name = text(fields, "cause").unwrap_or("unknown cause");
            format!("Project hold ended: {}", cause(name, detail))
        }
        "box-built" => format!("Box build {}", or_unknown("result")),
        "foreign-claims-changed" => format!(
            "Foreign claims changed: {}",
            items("issues", ", ", &|claimed| format!(
                "#{}",
                member(claimed, "issue")
            ))
        ),
        "external-blockers-changed" => format!(
            "External blockers changed: {}",
            items("issues", ", ", &|blocked| format!(
                "#{} waits on {}",
                member(blocked, "issue"),
                member(blocked, "blocker")
            ))
        ),
        "pool-resized" => format!(
            "Pool resized from {} to {}",
            or_unknown("from"),
            or_unknown("to")
        ),
        "model-account-limited" => format!(
            "Model account {} limited",
            field("account").unwrap_or_else(|| "(host)".to_string())
        ),
        "model-account-released" => format!(
            "Model account {} released",
            field("account").unwrap_or_else(|| "(host)".to_string())
        ),
        "project-asleep" => "Project outside its Awake window, so it starts nothing".to_string(),
        "project-awake" => "Project inside its Awake window again".to_string(),
        "backing-off" => "Project started Backing off".to_string(),
        "backing-off-ended" => "Project stopped Backing off".to_string(),
        "demand-changed" => format!(
            "Demand changed: work {}, research {}, recover {}",
            or_unknown("work"),
            or_unknown("research"),
            or_unknown("recover")
        ),
        "probe-failed" => format!(
            "Asking for Demand failed: {}{}",
            or_unknown("cause"),
            after("message", " · ")
        ),
        "probe-rate-limited" => format!(
            "Asking for Demand was rate limited{}",
            after("reset", ", reset ")
        ),
        "probe-recovered" => "Asking for Demand worked again".to_string(),
        "sweep-failed" => "Late-merge sweep failed".to_string(),
        "sweep-recovered" => "Late-merge sweep recovered".to_string(),
        "late-merge-recorded" => format!("Late merge recorded for {issue}"),
        "pr-merged" => {
            let pull_request = pull_request("", " · ");
            if fields.contains_key("child") {
                format!("{child}'s pull request for {issue} merged{pull_request}")
            } else {
                format!("Pull request for {issue} merged late{pull_request}")
            }
        }
        "stopping" => "Katabatic is stopping".to_string(),
        "began-waiting-to-replace-itself" => format!(
            "Katabatic began waiting to be replaced by build {}",
            or_unknown("applied")
        ),
        "replacement-cancelled" => {
            format!("Replacement by build {} cancelled", or_unknown("applied"))
        }
        "replacement-failed" => format!(
            "Replacement by build {} failed: {}",
            or_unknown("applied"),
            or_unknown("why")
        ),
        "replaced" => format!(
            "Replaced build {} with {}; {} Children handed over",
            or_unknown("old"),
            or_unknown("new"),
            or_unknown("children")
        ),
        "events-lost" => format!(
            "{} events were lost from history between {} and {}",
            or_unknown("count"),
            or_unknown("from"),
            or_unknown("to")
        ),
        _ => return None,
    })
}

fn event_row(fields: &Fields, starts: &Starts, offset: Option<Offset>, query: &Query) -> String {
    let cell = |key: &str| escape(&fields.get(key).map(plain).unwrap_or_default());
    let time = match text(fields, "at") {
        Some(at) if parse_rfc3339(at).is_some() => {
            let shown = local(at, offset)[11..16].to_string();
            let at = escape(at);
            format!("<time datetime=\"{at}\" title=\"{at}\">{shown}</time>")
        }
        Some(at) => format!("<time title=\"{0}\">{0}</time>", escape(at)),
        None => "<time>unknown</time>".into(),
    };
    let (colour, project) = match fields.get("project").filter(|v| !v.is_null()).map(plain) {
        Some(name) => {
            let slot = ledger::palette_slot(&name);
            (
                format!(" data-colour=\"{slot}\""),
                format!(
                    "<span data-project><span data-colour=\"{slot}\"></span>{}</span>",
                    escape(&name)
                ),
            )
        }
        None => (String::new(), "<span>host</span>".into()),
    };
    let slot = match fields.get("slot") {
        Some(_) => format!("<span>Slot {}</span>", cell("slot")),
        None => "<span></span>".into(),
    };
    let sentence = sentence(fields, child_href(starts, fields).as_deref());
    let tone = if text(fields, "event") == Some("child-ended") {
        let word = |key: &str| fields.get(key).map(plain);
        let (outcome, recover, reason) = (word("outcome"), word("recover"), word("reason"));
        let tone = history::tone_of(outcome.as_deref(), recover.as_deref(), reason.as_deref());
        format!(" data-tone=\"{}\"", tone.name())
    } else {
        String::new()
    };
    let details: Vec<String> = fields
        .iter()
        .filter(|(key, _)| key.as_str() != "schema" && !COLUMNS.contains(&key.as_str()))
        .map(|(key, value)| {
            // The sentence took the kind's place in the row, so its filter link lives here.
            let kind = (key == "event")
                .then(|| value.as_str().filter(|kind| is_plain(kind)))
                .flatten();
            let shown = match kind {
                Some(kind) => format!(
                    "<a href=\"{}\">{}</a>",
                    escape(&format!("/events{}", query.with("kind", Some(kind)))),
                    escape(kind)
                ),
                None => escape(&plain(value)),
            };
            format!("{}: {shown}", escape(key))
        })
        .collect();
    let disclosure = if details.is_empty() {
        String::new()
    } else {
        format!(
            "<details><summary>details</summary><p>{}</p></details>",
            details.join("<br>")
        )
    };
    format!(
        "<li class=\"event\"{colour}><div>{time} {project} <span data-sentence{tone}>{sentence}</span> {slot}</div>\
         {disclosure}</li>\n"
    )
}

/// An Events line as the page reads it: an event to show, or why it is shown raw.
enum Reading {
    Event(Fields),
    Raw(&'static str),
}

fn read_line(line: &str) -> Reading {
    match serde_json::from_str::<Value>(line) {
        Ok(Value::Object(fields))
            if fields.get("schema").and_then(Value::as_u64) == Some(SCHEMA) =>
        {
            Reading::Event(fields)
        }
        Ok(_) => Reading::Raw(
            "Shown raw, not interpreted: it carries a marker this Dashboard was not built for.",
        ),
        Err(_) => Reading::Raw(
            "Shown raw, not interpreted: it is not valid JSON (a write may have been cut short).",
        ),
    }
}

/// Which heading the rows being written sit under.
#[derive(Clone, PartialEq)]
enum Group {
    /// Nothing written yet.
    Start,
    /// Rows with no day file to place them, before any heading.
    Bare,
    Day(Option<u64>),
}

/// The heading, and the day it stands for, of a day file's own date; a UTC day whatever the
/// offset, since that is what the file name says.
fn file_day(date: &str, today: u64) -> (Option<u64>, String) {
    let day = parse_rfc3339(&format!("{date}T00:00:00Z")).map(|time| day_number(time, None));
    (day, heading(day, today, Some(date)))
}

/// One Events line as a row, and for an event the day it falls on at the offset.
enum Row {
    Event {
        html: String,
        day: Option<u64>,
        heading: String,
    },
    Raw(String),
}

fn line_html(
    line: &str,
    starts: &Starts,
    offset: Option<Offset>,
    query: &Query,
    today: u64,
) -> Row {
    match read_line(line) {
        Reading::Event(fields) => {
            let at = text(&fields, "at");
            let day = at
                .and_then(parse_rfc3339)
                .map(|time| day_number(time, offset));
            Row::Event {
                html: event_row(&fields, starts, offset, query),
                day,
                heading: heading(day, today, at.map(|at| local(at, offset)).as_deref()),
            }
        }
        Reading::Raw(why) => Row::Raw(raw_row(line, why)),
    }
}

/// The filter links of the feed: All, a link per Project, the current kind with a link that
/// clears it, and the routine toggle.
fn filters(filter: &Filter<'_>, query: &Query, projects: &BTreeSet<String>) -> String {
    let link = |label: &str, name: &str, value: Option<&str>, active: bool| {
        let href = format!("/events{}", query.with(name, value));
        let current = if active { " aria-current=\"true\"" } else { "" };
        format!(
            "<a href=\"{}\"{current}>{}</a>",
            escape(&href),
            escape(label)
        )
    };
    let mut links = vec![link("All", "project", None, filter.project.is_none())];
    // A name that is not plain would have to be percent-encoded, which the query never undoes.
    links.extend(projects.iter().filter(|name| is_plain(name)).map(|name| {
        link(
            name,
            "project",
            Some(name),
            filter.project == Some(name.as_str()),
        )
    }));
    if let Some(kind) = filter.kind {
        links.push(format!(
            "<span>Kind {}</span> {}",
            escape(kind),
            link("clear kind", "kind", None, false)
        ));
    }
    links.push(if filter.routine {
        link("hide routine", "routine", None, false)
    } else {
        link("show routine", "routine", Some("1"), false)
    });
    format!(
        "<nav aria-label=\"Filter events\">{}</nav>\n",
        links.join(" ")
    )
}

/// `status_projects` are the names the status file lists; the feed adds those of its rows.
pub fn render(
    state_root: &Path,
    now: SystemTime,
    offset: Option<Offset>,
    query: &Query,
    status_projects: &[String],
) -> String {
    let asked = Filter::from_query(query);
    let mut found = recent(state_root, asked);
    // A value no Project or event has is ignored, as if absent.
    let filter = Filter {
        project: asked.project.filter(|name| {
            status_projects.iter().any(|known| known == name) || found.projects.contains(*name)
        }),
        kind: asked.kind.filter(|kind| found.kinds.contains(*kind)),
        ..asked
    };
    if filter != asked {
        found = recent(state_root, filter);
    }
    // A link must not carry a value that was ignored.
    let linked = match (filter.project != asked.project, filter.kind != asked.kind) {
        (true, true) => Some(query.without("project").without("kind")),
        (true, false) => Some(query.without("project")),
        (false, true) => Some(query.without("kind")),
        (false, false) => None,
    };
    let query = linked.as_ref().unwrap_or(query);
    let Recent {
        entries,
        projects: seen,
        read_any,
        ..
    } = found;
    let projects: BTreeSet<String> = status_projects.iter().cloned().chain(seen).collect();
    if entries.is_empty() {
        if !read_any && filter.project.is_none() && filter.kind.is_none() {
            return "<p>No events yet in this State root.</p>".into();
        }
        let clear = format!("/events{}", query.only(&["look", "theme", "tz"]));
        return format!(
            "{}<p>No events match. <a href=\"{}\">Clear the filters</a></p>",
            filters(&filter, query, &projects),
            escape(&clear)
        );
    }
    let starts = starts(state_root);
    let today = day_number(now, offset);
    // A row with no day of its own (raw, or an event whose `at` does not parse) takes its
    // neighbour's group, so placing it needs the rows after it: collect them all first.
    let rows: Vec<(Option<String>, Row)> = entries
        .into_iter()
        .map(|entry| match entry {
            Entry::Line { day, line } => {
                (Some(day), line_html(&line, &starts, offset, query, today))
            }
            Entry::Raw { day, shown, why } => (day, Row::Raw(raw_row(&shown, &why))),
        })
        .collect();
    let mut placed: Vec<(Group, String)> = Vec::with_capacity(rows.len());
    for (at, (file_date, row)) in rows.iter().enumerate() {
        if let Row::Event {
            day: Some(day),
            heading,
            ..
        } = row
        {
            placed.push((Group::Day(Some(*day)), heading.clone()));
            continue;
        }
        let Some(date) = file_date else {
            placed.push((Group::Bare, String::new()));
            continue;
        };
        // Files come one after another, so the rows of one file are contiguous.
        let same_file = |(other, _): &&(Option<String>, Row)| other == file_date;
        let next_dated =
            rows[at + 1..]
                .iter()
                .take_while(same_file)
                .find_map(|(_, row)| match row {
                    Row::Event {
                        day: Some(day),
                        heading,
                        ..
                    } => Some((Group::Day(Some(*day)), heading.clone())),
                    _ => None,
                });
        let own = match placed.last() {
            Some(previous) if at > 0 && rows[at - 1].0 == *file_date => Some(previous.clone()),
            _ => next_dated,
        };
        placed.push(own.unwrap_or_else(|| {
            let (day, heading) = file_day(date, today);
            (Group::Day(day), heading)
        }));
    }
    let mut out = filters(&filter, query, &projects);
    out.push_str("<section aria-label=\"Events\">\n");
    let mut group = Group::Start;
    for ((_, row), (wanted, heading)) in rows.into_iter().zip(placed) {
        if group != wanted {
            if group != Group::Start {
                out.push_str("</ul>\n");
            }
            if wanted != Group::Bare {
                out.push_str(&format!("<h3>{heading}</h3>\n"));
            }
            out.push_str("<ul>\n");
            group = wanted.clone();
        }
        out.push_str(match &row {
            Row::Event { html, .. } | Row::Raw(html) => html,
        });
    }
    out.push_str("</ul>\n</section>");
    out
}

/// Every log path any event names: the only files the Dashboard serves.
pub fn named_logs(state_root: &Path) -> Vec<String> {
    let mut paths = Vec::new();
    for event in interpreted(state_root) {
        paths.extend(text(&event, "childLog").map(str::to_string));
        paths.extend(pass_logs(&event).into_iter().map(str::to_string));
    }
    paths
}

/// What the Ledger's Usage is worked out from, in one reading of the Events.
pub struct Spans {
    /// Each Child's Project, start and end in Unix seconds; the end is `None` while it runs.
    pub children: Vec<(String, i64, Option<i64>)>,
    /// The earliest `at` on disk.
    pub oldest: Option<i64>,
}

pub fn spans(state_root: &Path) -> Spans {
    let events = interpreted(state_root);
    let oldest = events
        .iter()
        .filter_map(|event| text(event, "at").and_then(unix_seconds))
        .min();
    let children = children_of(events)
        .into_iter()
        .filter_map(|child| {
            let start = child.started.as_deref().and_then(unix_seconds)?;
            let end = if child.ended {
                Some(child.ended_at.as_deref().and_then(unix_seconds)?)
            } else {
                None
            };
            Some((child.project, start, end))
        })
        .collect();
    Spans { children, oldest }
}

/// Whether `at`, in the writer's `YYYY-MM-DDTHH:MM:SSZ` form, is more than `days` days before
/// now. A time that does not parse, or lies in the future, is not old.
fn older_than(at: &str, days: u64) -> bool {
    let Some(then) = unix_seconds(at) else {
        return false;
    };
    let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
        return false;
    };
    let age = i128::from(now.as_secs()) - i128::from(then);
    age > i128::from(days) * 86_400
}

fn unix_seconds(at: &str) -> Option<i64> {
    let bytes = at.as_bytes();
    let shape = b"dddd-dd-ddTdd:dd:ddZ";
    if bytes.len() != shape.len()
        || !bytes.iter().zip(shape).all(|(byte, want)| {
            if *want == b'd' {
                byte.is_ascii_digit()
            } else {
                byte == want
            }
        })
    {
        return None;
    }
    let number = |from: usize, to: usize| at[from..to].parse::<i64>().ok();
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    // Days from civil, counting March as the first month so the leap day ends the year.
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(json: &str) -> Fields {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn every_kind_the_program_writes_has_a_sentence() {
        for kind in katabatic::events::KINDS {
            let event = fields(&format!(r#"{{"event":"{kind}"}}"#));
            assert!(
                known_sentence(kind, &event, None).is_some(),
                "{kind} has no sentence"
            );
        }
    }

    #[test]
    fn an_unknown_kind_reads_as_its_name_and_why() {
        let event = fields(r#"{"event":"newer-thing","why":"it did a <b>thing</b>"}"#);
        assert_eq!(
            sentence(&event, None),
            "<span>newer-thing</span>: it did a &lt;b&gt;thing&lt;/b&gt;"
        );
        let bare = fields(r#"{"event":"newer-thing"}"#);
        assert_eq!(sentence(&bare, None), "<span>newer-thing</span>");
    }

    #[test]
    fn an_event_with_no_kind_reads_as_no_kind() {
        for event in [
            r#"{"child":7,"why":"w"}"#,
            r#"{"event":3,"child":7,"why":"w"}"#,
            r#"{"event":"","child":7,"why":"w"}"#,
        ] {
            assert_eq!(
                sentence(&fields(event), None),
                "<span>(no kind)</span> for Child 7: w",
                "{event}"
            );
        }
    }

    #[test]
    fn an_unknown_kind_names_its_child_and_issue() {
        let event = fields(r#"{"event":"newer-thing","child":7,"issue":212,"why":"w"}"#);
        assert_eq!(
            sentence(&event, Some("/child/p/7/t")),
            "<span>newer-thing</span> for Child <a href=\"/child/p/7/t\">7</a> (#212): w"
        );
        assert_eq!(
            sentence(&event, None),
            "<span>newer-thing</span> for Child 7 (#212): w"
        );
        let child = fields(r#"{"event":"newer-thing","child":7}"#);
        assert_eq!(
            sentence(&child, Some("/c")),
            "<span>newer-thing</span> for Child <a href=\"/c\">7</a>"
        );
        let issue = fields(r#"{"event":"newer-thing","issue":212,"why":"w"}"#);
        assert_eq!(
            sentence(&issue, None),
            "<span>newer-thing</span> for #212: w"
        );
    }

    #[test]
    fn values_in_sentences_are_escaped() {
        let hostile = "<i>\"&'";
        let strings = [
            "child", "issue", "slot", "kind", "why", "error", "phase", "reset", "outcome",
            "reason", "exit", "recover", "note", "cause", "result", "account", "message",
            "applied", "old", "new", "from", "to", "work", "research", "children", "count",
        ];
        for kind in katabatic::events::KINDS
            .iter()
            .copied()
            .chain(["a-kind-from-later"])
        {
            let mut event = serde_json::Map::new();
            for key in strings {
                event.insert(key.into(), hostile.into());
            }
            event.insert("event".into(), kind.into());
            event.insert("prUrl".into(), hostile.into());
            event.insert("need".into(), serde_json::json!([[hostile]]));
            event.insert(
                "issues".into(),
                serde_json::json!([{"issue": hostile, "kind": hostile, "blocker": hostile}]),
            );
            for cause in ["credentials", "foreign-claim", "runtime", "box", "later"] {
                event.insert("cause".into(), cause.into());
                let shown = sentence(&event, Some("/child/<i>"));
                assert!(!shown.contains("<i>"), "{kind} ({cause}): {shown}");
                let unlinked = shown.replace("href=\"/child/&lt;i&gt;\"", "");
                assert!(!unlinked.contains('"'), "{kind} ({cause}): {shown}");
            }
        }
        let ended = fields(
            r#"{"event":"child-ended","child":1,"issue":"<i>","outcome":"<o>","note":"<n>"}"#,
        );
        assert_eq!(
            sentence(&ended, Some("/child/a\"b")),
            "Child <a href=\"/child/a&quot;b\">1</a> (#&lt;i&gt;) ended: &lt;o&gt; · &lt;n&gt;"
        );
    }

    #[test]
    fn a_sentence_names_the_child_by_number_and_the_issue() {
        let event = |kind: &str| {
            fields(&format!(
                r#"{{"event":"{kind}","child":4,"issue":"212","slot":2,"kind":"work","outcome":"complete","exit":"exited"}}"#
            ))
        };
        for kind in [
            "child-started",
            "child-adopted",
            "leftover-child-gone",
            "leftover-child-asked-to-stop",
            "leftover-child-ended",
            "child-not-started",
            "child-claimed",
            "box-started",
            "waiting-out-a-limit",
            "waiting-out-a-limit-ended",
            "child-ended",
            "report-line-undecodable",
            "turn-expired",
            "pr-merged",
        ] {
            assert!(
                sentence(&event(kind), None).contains("Child 4"),
                "{kind} does not name its Child"
            );
            assert!(
                sentence(&event(kind), Some("/child/x"))
                    .contains("Child <a href=\"/child/x\">4</a>"),
                "{kind} does not link its Child"
            );
        }
        for kind in [
            "child-adopted",
            "leftover-child-gone",
            "leftover-child-asked-to-stop",
            "leftover-child-ended",
            "child-claimed",
            "box-started",
            "waiting-out-a-limit",
            "waiting-out-a-limit-ended",
            "recover-outcome",
            "child-ended",
            "late-merge-recorded",
            "pr-merged",
        ] {
            assert!(
                sentence(&event(kind), None).contains("#212"),
                "{kind} does not name its issue"
            );
        }
        assert_eq!(
            sentence(&event("child-ended"), None),
            "Child 4 (#212) ended: complete"
        );
        assert_eq!(
            sentence(&event("child-started"), None),
            "Child 4 started as a work Child"
        );
    }

    #[test]
    fn an_ended_child_reads_its_outcome_then_what_went_wrong() {
        let ended = fields(
            r#"{"event":"child-ended","child":4,"issue":"212","exit":"exited","code":2,"recover":"released","note":"budget","why":"no pull request"}"#,
        );
        assert_eq!(
            sentence(&ended, None),
            "Child 4 (#212) ended: exited (exit 2) · released · budget · no pull request"
        );
        let clean = fields(r#"{"event":"child-ended","child":4,"exit":"exited","code":0}"#);
        assert_eq!(sentence(&clean, None), "Child 4 ended: exited");
    }

    fn state_root_with(label: &str, days: &[(&str, &[&str])]) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "katabatic-dashboard-events-{label}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("events")).unwrap();
        for (day, lines) in days {
            let body: String = lines.iter().map(|line| format!("{line}\n")).collect();
            fs::write(root.join("events").join(format!("{day}.jsonl")), body).unwrap();
        }
        root
    }

    #[test]
    fn children_reads_every_child_of_every_project_from_one_pass() {
        let root = state_root_with(
            "children",
            &[
                (
                    "2026-06-01",
                    &[
                        r#"{"schema":1,"at":"2026-06-01T10:00:00Z","event":"child-started","project":"a","slot":"s1","child":1,"childLog":"/l/a1"}"#,
                        r#"{"schema":1,"at":"2026-06-01T10:00:01Z","event":"child-claimed","project":"a","child":1,"issue":5}"#,
                        r#"{"schema":1,"at":"2026-06-01T10:00:02Z","event":"box-started","project":"a","child":1,"passLog":"/p/a1"}"#,
                        r#"{"schema":1,"at":"2026-06-01T10:01:00Z","event":"child-started","project":"b","slot":"s2","child":1,"childLog":"/l/b1"}"#,
                        r#"{"schema":1,"at":"2026-06-01T10:02:00Z","event":"child-not-started","project":"a","child":2}"#,
                        r#"{"schema":1,"at":"2026-06-01T10:03:00Z","event":"child-ended","project":"b","child":1,"outcome":"merged","note":"ok","prUrl":"https://example/pr/1","passLogs":["/p/b1"]}"#,
                    ],
                ),
                (
                    "2026-06-02",
                    &[
                        r#"{"schema":1,"at":"2026-06-02T09:00:00Z","event":"child-started","project":"a","slot":"s3","child":1,"childLog":"/l/a1-again"}"#,
                        r#"{"schema":1,"at":"2026-06-02T09:00:01Z","event":"leftover-child-ended","project":"a","child":1,"childLog":"/l/a1","issue":9}"#,
                        r#"{"schema":1,"at":"2026-06-02T09:00:02Z","event":"leftover-child-asked-to-stop","project":"a","child":1,"childLog":"/l/a1-again"}"#,
                    ],
                ),
            ],
        );
        let children = children(&root);
        let _ = fs::remove_dir_all(&root);

        let seen: Vec<_> = children
            .iter()
            .map(|c| (c.project.as_str(), c.child.as_str(), c.started.as_deref()))
            .collect();
        assert_eq!(
            seen,
            [
                ("a", "1", Some("2026-06-01T10:00:00Z")),
                ("b", "1", Some("2026-06-01T10:01:00Z")),
                ("a", "1", Some("2026-06-02T09:00:00Z")),
            ]
        );

        let first = &children[0];
        assert_eq!(first.slot.as_deref(), Some("s1"));
        assert!(first.ended);
        assert_eq!(first.ended_at.as_deref(), Some("2026-06-02T09:00:01Z"));
        assert_eq!(first.outcome, None);
        assert_eq!(first.issue.as_deref(), Some("5"));
        assert_eq!(first.child_log.as_deref(), Some("/l/a1"));
        assert_eq!(first.child_log_at.as_deref(), Some("2026-06-02T09:00:01Z"));
        assert_eq!(first.pass_logs, ["/p/a1"]);

        let second = &children[1];
        assert_eq!(second.slot.as_deref(), Some("s2"));
        assert!(second.ended);
        assert_eq!(second.ended_at.as_deref(), Some("2026-06-01T10:03:00Z"));
        assert_eq!(second.outcome.as_deref(), Some("merged"));
        assert_eq!(second.pr_url.as_deref(), Some("https://example/pr/1"));
        assert_eq!(second.note.as_deref(), Some("ok"));
        assert_eq!(second.child_log_at.as_deref(), Some("2026-06-01T10:01:00Z"));
        assert_eq!(second.pass_logs, ["/p/b1"]);

        let third = &children[2];
        assert_eq!(third.slot.as_deref(), Some("s3"));
        assert!(!third.ended);
        assert_eq!(third.ended_at, None);
        assert_eq!(third.issue, None);
        assert_eq!(third.child_log.as_deref(), Some("/l/a1-again"));
        assert_eq!(third.child_log_at.as_deref(), Some("2026-06-02T09:00:02Z"));
        assert!(third.pass_logs.is_empty());
    }

    #[test]
    fn a_child_keeps_its_kind_recover_and_reason() {
        let root = state_root_with(
            "kind",
            &[(
                "2026-06-01",
                &[
                    r#"{"schema":1,"at":"2026-06-01T10:00:00Z","event":"child-started","project":"a","slot":"s1","child":1,"kind":"recover"}"#,
                    r#"{"schema":1,"at":"2026-06-01T10:03:00Z","event":"child-ended","project":"a","child":1,"outcome":"failed","recover":true,"reason":"out of budget"}"#,
                ],
            )],
        );
        let children = children(&root);
        let _ = fs::remove_dir_all(&root);

        assert_eq!(children[0].kind.as_deref(), Some("recover"));
        assert_eq!(children[0].recover.as_deref(), Some("true"));
        assert_eq!(children[0].reason.as_deref(), Some("out of budget"));
    }

    #[test]
    fn an_adopted_child_stays_the_child_its_start_named() {
        let root = state_root_with(
            "adopted",
            &[(
                "2026-06-01",
                &[
                    r#"{"schema":1,"at":"2026-06-01T10:00:00Z","event":"child-started","project":"a","slot":"s1","child":1,"kind":"work","childLog":"/l/a1"}"#,
                    r#"{"schema":1,"at":"2026-06-01T10:05:00Z","event":"child-adopted","project":"a","child":1,"childLog":"/l/a1","startedAt":"2026-06-01T10:00:00Z"}"#,
                    r#"{"schema":1,"at":"2026-06-01T10:08:00Z","event":"child-ended","project":"a","child":1,"outcome":"complete"}"#,
                ],
            )],
        );
        let children = children(&root);
        let _ = fs::remove_dir_all(&root);

        assert_eq!(children.len(), 1);
        assert_eq!(children[0].started.as_deref(), Some("2026-06-01T10:00:00Z"));
        assert_eq!(children[0].child_log.as_deref(), Some("/l/a1"));
        assert!(children[0].ended);
    }

    #[test]
    fn an_old_clean_exit_with_no_issue_reads_as_nothing_claimed() {
        let root = state_root_with(
            "legacy-nothing-claimed",
            &[(
                "2026-06-01",
                &[
                    r#"{"schema":1,"at":"2026-06-01T10:00:00Z","event":"child-started","project":"a","child":1}"#,
                    r#"{"schema":1,"at":"2026-06-01T10:01:00Z","event":"child-ended","project":"a","child":1,"code":0,"reason":"failed"}"#,
                    r#"{"schema":1,"at":"2026-06-01T10:02:00Z","event":"child-started","project":"a","child":2}"#,
                    r#"{"schema":1,"at":"2026-06-01T10:03:00Z","event":"child-ended","project":"a","child":2,"issue":5,"code":0,"reason":"failed"}"#,
                    r#"{"schema":1,"at":"2026-06-01T10:04:00Z","event":"child-started","project":"a","child":3}"#,
                    r#"{"schema":1,"at":"2026-06-01T10:04:30Z","event":"child-claimed","project":"a","child":3,"issue":6}"#,
                    r#"{"schema":1,"at":"2026-06-01T10:05:00Z","event":"child-ended","project":"a","child":3,"code":0,"reason":"failed"}"#,
                    r#"{"schema":1,"at":"2026-06-01T10:06:00Z","event":"child-started","project":"a","child":4}"#,
                    r#"{"schema":1,"at":"2026-06-01T10:07:00Z","event":"child-ended","project":"a","child":4,"code":1,"reason":"failed"}"#,
                ],
            )],
        );
        let children = children(&root);
        let _ = fs::remove_dir_all(&root);

        let reasons: Vec<_> = children.iter().map(|c| c.reason.as_deref()).collect();
        assert_eq!(
            reasons,
            vec![
                Some("nothing-claimed"),
                Some("failed"),
                Some("failed"),
                Some("failed")
            ]
        );
    }

    #[test]
    fn the_events_page_heads_its_days_relative_to_now() {
        let root = state_root_with(
            "events-headings",
            &[
                (
                    "2026-12-22",
                    &[r#"{"schema":1,"at":"2026-12-22T23:59:59Z","event":"a"}"#],
                ),
                (
                    "2026-12-23",
                    &[
                        r#"{"schema":1,"at":"2026-12-23T00:00:00Z","event":"b"}"#,
                        r#"{"schema":1,"at":"2026-12-23T00:00:20Z","event":"c"}"#,
                    ],
                ),
                (
                    "2026-12-21",
                    &[r#"{"schema":1,"at":"2026-12-21T09:30:00Z","event":"d"}"#],
                ),
            ],
        );
        let now = parse_rfc3339("2026-12-23T00:00:30Z").unwrap();
        let page = render(&root, now, None, &Query::parse(""), &[]);
        let _ = fs::remove_dir_all(&root);

        let headings: Vec<&str> = page
            .split("<h3>")
            .skip(1)
            .map(|part| part.split("</h3>").next().unwrap())
            .collect();
        assert_eq!(headings, ["Today", "Yesterday", "Monday 21 December"]);
        assert_eq!(page.matches("<ul>").count(), 3, "{page}");
    }

    #[test]
    fn a_torn_line_sits_with_the_newest_dated_event_of_its_file() {
        let root = state_root_with(
            "events-torn-offset",
            &[(
                "2026-01-02",
                &[
                    r#"{"schema":1,"at":"2026-01-02T10:00:00Z","event":"a"}"#,
                    r#"{"schema":1,"at":"2026-01-02T23:30:00Z","event":"b"}"#,
                    r#"{"schema":1,"at":"2026-01-0"#,
                ],
            )],
        );
        let now = parse_rfc3339("2026-12-24T00:00:00Z").unwrap();
        let page = render(
            &root,
            now,
            Some(Offset::minutes(60)),
            &Query::parse(""),
            &[],
        );
        let _ = fs::remove_dir_all(&root);

        let days: Vec<&str> = page.split("<h3>").skip(1).collect();
        let headings: Vec<&str> = days
            .iter()
            .map(|part| part.split("</h3>").next().unwrap())
            .collect();
        assert_eq!(
            headings,
            ["Saturday 3 January", "Friday 2 January"],
            "{page}"
        );
        assert!(days[0].contains("class=\"raw\""), "{page}");
        assert!(!days[1].contains("class=\"raw\""), "{page}");
    }

    #[test]
    fn an_event_whose_at_does_not_parse_stays_in_the_day_around_it() {
        let root = state_root_with(
            "events-unparseable-at",
            &[(
                "2026-01-02",
                &[
                    r#"{"schema":1,"at":"2026-01-02T10:00:00Z","event":"a"}"#,
                    r#"{"schema":1,"at":"yesterday-ish","event":"b"}"#,
                    r#"{"schema":1,"at":"2026-01-02T11:00:00Z","event":"c"}"#,
                ],
            )],
        );
        let now = parse_rfc3339("2026-01-02T12:00:00Z").unwrap();
        let page = render(&root, now, None, &Query::parse(""), &[]);
        let _ = fs::remove_dir_all(&root);

        assert_eq!(page.matches("<h3>").count(), 1, "{page}");
        assert!(page.contains("<h3>Today</h3>"), "{page}");
        assert_eq!(page.matches("<li class=\"event\"").count(), 3, "{page}");
    }

    #[test]
    fn history_is_the_ended_children_newest_ended_first() {
        let root = state_root_with(
            "history-order",
            &[
                (
                    "2026-06-01",
                    &[
                        r#"{"schema":1,"at":"2026-06-01T10:00:00Z","event":"child-started","project":"a","child":1,"childLog":"/l/a1"}"#,
                        r#"{"schema":1,"at":"2026-06-01T10:00:01Z","event":"child-started","project":"b","child":1}"#,
                        r#"{"schema":1,"at":"2026-06-01T10:00:02Z","event":"child-not-started","project":"b","child":2}"#,
                        r#"{"schema":1,"at":"2026-06-01T10:00:03Z","event":"child-started","project":"c","child":1}"#,
                        r#"{"schema":1,"at":"2026-06-01T10:05:00Z","event":"child-ended","project":"b","child":1,"outcome":"merged"}"#,
                    ],
                ),
                (
                    "2026-06-02",
                    &[
                        r#"{"schema":1,"at":"2026-06-02T09:00:00Z","event":"leftover-child-gone","project":"a","child":1,"childLog":"/l/a1"}"#,
                    ],
                ),
            ],
        );
        let history = history(&root, |_| true);
        let _ = fs::remove_dir_all(&root);

        let seen: Vec<_> = history
            .children
            .iter()
            .map(|c| (c.project.as_str(), c.ended_at.as_deref().unwrap()))
            .collect();
        assert_eq!(
            seen,
            [("a", "2026-06-02T09:00:00Z"), ("b", "2026-06-01T10:05:00Z")]
        );
        assert!(history.unreadable.is_empty());
    }

    #[test]
    fn a_pull_request_is_a_link_only_for_http_and_https() {
        assert_eq!(
            pull_request_link("https://example/pr/1?a=1&b=2"),
            "<a href=\"https://example/pr/1?a=1&amp;b=2\">https://example/pr/1?a=1&amp;b=2</a>"
        );
        assert!(pull_request_link("http://example/pr/1").starts_with("<a href="));
        assert_eq!(
            pull_request_link("javascript:alert(1)<"),
            "javascript:alert(1)&lt;"
        );
    }

    #[test]
    fn history_reads_the_settle_reason_off_child_ended() {
        let root = state_root_with(
            "history-settle-reason",
            &[(
                "2026-06-01",
                &[
                    r#"{"schema":1,"at":"2026-06-01T10:00:00Z","event":"child-started","project":"a","child":1}"#,
                    r#"{"schema":1,"at":"2026-06-01T10:05:00Z","event":"child-ended","project":"a","child":1,"outcome":"settled","settleReason":"ci red"}"#,
                    r#"{"schema":1,"at":"2026-06-01T10:06:00Z","event":"child-started","project":"a","child":2}"#,
                    r#"{"schema":1,"at":"2026-06-01T10:07:00Z","event":"child-ended","project":"a","child":2,"outcome":"merged"}"#,
                ],
            )],
        );
        let history = history(&root, |_| true);
        let _ = fs::remove_dir_all(&root);

        let reasons: Vec<_> = history
            .children
            .iter()
            .map(|c| (c.child.as_str(), c.settle_reason.as_deref()))
            .collect();
        assert_eq!(reasons, vec![("2", None), ("1", Some("ci red"))]);
    }

    /// Each Child in `history` as a sorted `(project, child, merged_later)`.
    fn merged_later_of(label: &str, lines: &[&str]) -> Vec<(String, String, bool)> {
        let root = state_root_with(label, &[("2026-06-01", lines)]);
        let history = history(&root, |_| true);
        let _ = fs::remove_dir_all(&root);
        let mut seen: Vec<_> = history
            .children
            .iter()
            .map(|c| (c.project.clone(), c.child.clone(), c.merged_later))
            .collect();
        seen.sort();
        seen
    }

    #[test]
    fn a_late_merge_marks_the_child_that_worked_the_issue() {
        let seen = merged_later_of(
            "late-merge",
            &[
                r#"{"schema":1,"at":"2026-06-01T10:00:00Z","event":"child-started","project":"a","child":1}"#,
                r#"{"schema":1,"at":"2026-06-01T10:01:00Z","event":"child-ended","project":"a","child":1,"issue":5,"outcome":"settled"}"#,
                r#"{"schema":1,"at":"2026-06-01T11:00:00Z","event":"pr-merged","project":"a","issue":"5","late":true}"#,
            ],
        );
        assert_eq!(seen, vec![("a".into(), "1".into(), true)]);
    }

    #[test]
    fn a_late_merge_in_the_second_its_child_ended_still_marks_it() {
        let seen = merged_later_of(
            "late-merge-same-second",
            &[
                r#"{"schema":1,"at":"2026-06-01T10:00:00Z","event":"child-started","project":"a","child":1}"#,
                r#"{"schema":1,"at":"2026-06-01T10:01:00Z","event":"child-ended","project":"a","child":1,"issue":5,"outcome":"settled"}"#,
                r#"{"schema":1,"at":"2026-06-01T10:01:00Z","event":"pr-merged","project":"a","issue":"5","late":true}"#,
            ],
        );
        assert_eq!(seen, vec![("a".into(), "1".into(), true)]);
    }

    #[test]
    fn a_merge_of_another_issue_or_project_or_a_non_late_one_marks_nothing() {
        let seen = merged_later_of(
            "late-merge-others",
            &[
                r#"{"schema":1,"at":"2026-06-01T10:00:00Z","event":"child-started","project":"a","child":1}"#,
                r#"{"schema":1,"at":"2026-06-01T10:01:00Z","event":"child-ended","project":"a","child":1,"issue":5,"outcome":"settled"}"#,
                r#"{"schema":1,"at":"2026-06-01T11:00:00Z","event":"pr-merged","project":"a","issue":"6","late":true}"#,
                r#"{"schema":1,"at":"2026-06-01T11:00:01Z","event":"pr-merged","project":"b","issue":"5","late":true}"#,
                r#"{"schema":1,"at":"2026-06-01T11:00:02Z","event":"pr-merged","project":"a","issue":"5","late":false}"#,
            ],
        );
        assert_eq!(seen, vec![("a".into(), "1".into(), false)]);
    }

    #[test]
    fn a_late_merge_marks_only_the_latest_child_that_ended_before_it() {
        let seen = merged_later_of(
            "late-merge-twice",
            &[
                r#"{"schema":1,"at":"2026-06-01T10:00:00Z","event":"child-started","project":"a","child":1}"#,
                r#"{"schema":1,"at":"2026-06-01T10:01:00Z","event":"child-ended","project":"a","child":1,"issue":5,"outcome":"settled"}"#,
                r#"{"schema":1,"at":"2026-06-01T10:02:00Z","event":"child-started","project":"a","child":2}"#,
                r#"{"schema":1,"at":"2026-06-01T10:03:00Z","event":"child-ended","project":"a","child":2,"issue":5,"outcome":"settled"}"#,
                r#"{"schema":1,"at":"2026-06-01T10:04:00Z","event":"child-started","project":"a","child":3}"#,
                r#"{"schema":1,"at":"2026-06-01T11:00:00Z","event":"pr-merged","project":"a","issue":"5","late":true}"#,
                r#"{"schema":1,"at":"2026-06-01T12:00:00Z","event":"child-ended","project":"a","child":3,"issue":5,"outcome":"settled"}"#,
            ],
        );
        assert_eq!(
            seen,
            vec![
                ("a".into(), "1".into(), false),
                ("a".into(), "2".into(), true),
                ("a".into(), "3".into(), false),
            ]
        );
    }

    #[test]
    fn history_keeps_only_the_newest_two_hundred() {
        let lines: Vec<String> = (0..=HISTORY_LIMIT)
            .flat_map(|n| {
                let minute = format!("2026-06-01T10:{:02}:{:02}Z", n / 60, n % 60);
                [
                    format!(
                        r#"{{"schema":1,"at":"{minute}","event":"child-started","project":"a","child":{n}}}"#
                    ),
                    format!(
                        r#"{{"schema":1,"at":"{minute}","event":"child-ended","project":"a","child":{n}}}"#
                    ),
                ]
            })
            .collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let root = state_root_with("history-cap", &[("2026-06-01", &refs)]);
        let history = history(&root, |_| true);
        let _ = fs::remove_dir_all(&root);

        assert_eq!(history.children.len(), HISTORY_LIMIT);
        assert_eq!(history.children[0].child, HISTORY_LIMIT.to_string());
        assert_eq!(history.children[HISTORY_LIMIT - 1].child, "1");
    }

    #[test]
    fn history_puts_an_ended_at_that_is_not_a_timestamp_after_every_one_that_is() {
        let root = state_root_with(
            "history-unparseable",
            &[(
                "2026-06-01",
                &[
                    r#"{"schema":1,"at":"2026-06-01T10:00:00Z","event":"child-started","project":"a","child":1}"#,
                    r#"{"schema":1,"at":"2026-06-01T10:01:00Z","event":"child-ended","project":"a","child":1}"#,
                    r#"{"schema":1,"at":"2026-06-01T10:02:00Z","event":"child-started","project":"b","child":1}"#,
                    r#"{"schema":1,"at":"2026-07-01 10:03","event":"child-ended","project":"b","child":1}"#,
                    r#"{"schema":1,"at":"2026-06-01T10:04:00Z","event":"child-started","project":"c","child":1}"#,
                    r#"{"schema":1,"at":"2026-06-01T10:05:00Z","event":"child-ended","project":"c","child":1}"#,
                ],
            )],
        );
        let history = history(&root, |_| true);
        let _ = fs::remove_dir_all(&root);

        let projects: Vec<_> = history
            .children
            .iter()
            .map(|c| c.project.as_str())
            .collect();
        assert_eq!(projects, ["c", "a", "b"]);
    }

    #[test]
    fn an_unreadable_path_is_noted_once() {
        let mut unreadable = Vec::new();
        note_unreadable(&mut unreadable, "/state/events".into());
        note_unreadable(&mut unreadable, "/state/events".into());
        note_unreadable(&mut unreadable, "/state/events/x.jsonl".into());
        assert_eq!(unreadable, ["/state/events", "/state/events/x.jsonl"]);
    }

    #[test]
    fn history_names_the_files_and_directory_it_could_not_read() {
        let root = state_root_with(
            "history-unreadable",
            &[(
                "2026-06-01",
                &[
                    r#"{"schema":1,"at":"2026-06-01T10:00:00Z","event":"child-started","project":"a","child":1}"#,
                    r#"{"schema":1,"at":"2026-06-01T10:01:00Z","event":"child-ended","project":"a","child":1}"#,
                ],
            )],
        );
        let unreadable_day = root.join("events").join("2026-06-02.jsonl");
        fs::create_dir(&unreadable_day).unwrap();
        let day = history(&root, |_| true);

        let not_a_directory = state_root_with("history-not-a-dir", &[]);
        fs::remove_dir(not_a_directory.join("events")).unwrap();
        fs::write(not_a_directory.join("events"), "").unwrap();
        let dir = history(&not_a_directory, |_| true);

        let missing = state_root_with("history-missing", &[]);
        fs::remove_dir(missing.join("events")).unwrap();
        let nothing = history(&missing, |_| true);
        for path in [&root, &not_a_directory, &missing] {
            let _ = fs::remove_dir_all(path);
        }

        assert_eq!(day.children.len(), 1);
        assert_eq!(day.unreadable, [unreadable_day.display().to_string()]);
        assert_eq!(
            dir.unreadable,
            [not_a_directory.join("events").display().to_string()]
        );
        assert!(nothing.unreadable.is_empty());
    }

    #[test]
    fn a_project_that_is_not_a_string_shows_as_written_not_as_host() {
        let root = state_root_with(
            "numeric-project",
            &[(
                "2026-01-02",
                &[r#"{"schema":1,"at":"2026-01-02T10:00:00Z","event":"a","project":5}"#],
            )],
        );
        let now = parse_rfc3339("2026-01-02T12:00:00Z").unwrap();
        let page = render(&root, now, None, &Query::parse(""), &[]);
        let _ = fs::remove_dir_all(&root);

        assert!(page.contains("</span>5</span>"), "{page}");
        assert!(!page.contains("host"), "{page}");
    }

    #[test]
    fn a_null_project_shows_as_host_like_an_absent_one() {
        let root = state_root_with(
            "null-project",
            &[(
                "2026-01-02",
                &[r#"{"schema":1,"at":"2026-01-02T10:00:00Z","event":"a","project":null}"#],
            )],
        );
        let now = parse_rfc3339("2026-01-02T12:00:00Z").unwrap();
        let page = render(&root, now, None, &Query::parse(""), &[]);
        let _ = fs::remove_dir_all(&root);

        assert!(page.contains("host"), "{page}");
        assert!(!page.contains("data-colour"), "{page}");
    }

    fn feed_of(label: &str, lines: &[&str], query: &str) -> String {
        let root = state_root_with(label, &[("2026-01-02", lines)]);
        let now = parse_rfc3339("2026-01-02T12:00:00Z").unwrap();
        let query = Query::parse(query);
        let page = render(&root, now, None, &query, &[]);
        let _ = fs::remove_dir_all(&root);
        page
    }

    fn event_line(event: &str, extra: &str) -> String {
        format!(r#"{{"schema":1,"at":"2026-01-02T10:00:00Z","event":"{event}"{extra}}}"#)
    }

    #[test]
    fn an_all_routine_root_says_no_events_match_not_none_yet() {
        let lines = [
            event_line("box-started", ""),
            event_line("demand-changed", ""),
        ];
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();

        let page = feed_of("all-routine", &refs, "");

        assert!(page.contains("No events match."), "{page}");
        assert!(page.contains("show routine"), "{page}");
        assert!(!page.contains("No events yet"), "{page}");
    }

    #[test]
    fn routine_events_are_hidden_unless_asked_for() {
        let lines = [
            event_line("box-built", r#","result":"passed""#),
            event_line("box-built", r#","result":"failed""#),
            event_line("box-built", r#","result":"timed-out""#),
            event_line("demand-changed", ""),
            event_line("box-started", ""),
            event_line("child-claimed", ""),
            event_line("child-started", ""),
        ];
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();

        let hidden = feed_of("routine-hidden", &refs, "");
        assert_eq!(hidden.matches("<li class=\"event\"").count(), 3, "{hidden}");
        assert!(hidden.contains(">child-started</a>"), "{hidden}");
        assert!(!hidden.contains(">demand-changed</a>"), "{hidden}");
        assert!(!hidden.contains(">box-started</a>"), "{hidden}");
        assert!(!hidden.contains(">child-claimed</a>"), "{hidden}");
        assert!(!hidden.contains("passed"), "{hidden}");

        let shown = feed_of("routine-shown", &refs, "routine=1");
        assert_eq!(shown.matches("<li class=\"event\"").count(), 7, "{shown}");
    }

    fn shown_events(page: &str) -> Vec<String> {
        page.split("<li class=\"event\"")
            .skip(1)
            .map(|row| {
                let link = row.split("event: <a href=\"/events").nth(1).unwrap();
                let text = link.split_once("\">").unwrap().1;
                text.split("</a>").next().unwrap().to_string()
            })
            .collect()
    }

    #[test]
    fn project_and_kind_narrow_the_feed_alone_and_together() {
        let lines = [
            event_line("child-started", r#","project":"a","kind":"work""#),
            event_line("child-ended", r#","project":"b""#),
            event_line("box-built", r#","project":"a","result":"passed""#),
            event_line("box-built", r#","project":"b","result":"failed""#),
            event_line("box-started", r#","project":"a""#),
        ];
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let events = |label, query| shown_events(&feed_of(label, &refs, query));

        // The Project's routine events stay hidden.
        assert_eq!(events("project", "project=a"), ["child-started"]);
        assert_eq!(events("kind", "kind=child-ended"), ["child-ended"]);
        // A kind shows even when it is routine, and a Child's own `kind` field is not the kind.
        assert_eq!(
            events("kind-routine", "kind=box-built"),
            ["box-built", "box-built"]
        );
        // `work` names no event, so it is ignored rather than matched against the Child's field.
        assert_eq!(events("child-kind", "kind=work"), events("unfiltered", ""));
        assert_eq!(events("both", "project=a&kind=box-built"), ["box-built"]);
        assert_eq!(
            events("both-empty", "project=b&kind=box-started"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn the_cap_counts_only_the_rows_the_filter_kept() {
        let routine: Vec<String> = (0..LIMIT + 50)
            .map(|_| {
                r#"{"schema":1,"at":"2026-01-03T10:00:00Z","event":"box-started"}"#.to_string()
            })
            .collect();
        let routine: Vec<&str> = routine.iter().map(String::as_str).collect();
        let older: Vec<String> = (0..LIMIT + 50)
            .map(|n| {
                format!(r#"{{"schema":1,"at":"2026-01-02T10:00:00Z","event":"a","project":"p","child":{n}}}"#)
            })
            .collect();
        let older: Vec<&str> = older.iter().map(String::as_str).collect();
        let root = state_root_with(
            "post-filter-cap",
            &[("2026-01-03", &routine), ("2026-01-02", &older)],
        );
        let now = parse_rfc3339("2026-01-03T12:00:00Z").unwrap();
        let page = render(&root, now, None, &Query::parse(""), &[]);
        let _ = fs::remove_dir_all(&root);

        assert_eq!(shown_events(&page).len(), LIMIT, "{page}");
        assert!(shown_events(&page).iter().all(|event| event == "a"));
        assert!(page.contains("Child 249"), "the newest kept row leads");
    }

    #[test]
    fn an_ignored_value_is_dropped_from_every_link() {
        let lines = [event_line("child-started", r#","project":"a""#)];
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        for ignored in [
            "project=nosuch",
            "kind=nosuch",
            "project=nosuch&kind=nosuch",
        ] {
            let page = feed_of("ignored-links", &refs, &format!("{ignored}&look=nord"));
            assert!(!page.contains("nosuch"), "{ignored}: {page}");
            assert!(
                page.contains("href=\"/events?look=nord&amp;kind=child-started\""),
                "{ignored}: {page}"
            );
        }
    }

    #[test]
    fn a_value_that_is_not_understood_is_ignored() {
        let lines = [
            event_line("box-started", r#","project":"a""#),
            event_line("child-started", r#","project":"a""#),
        ];
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        for query in [
            "routine=yes",
            "routine=",
            "project=",
            "kind=",
            "routine=0&project=&kind=",
            "project=nosuch",
            "kind=nosuch",
            "project=nosuch&kind=nosuch",
        ] {
            let shown = shown_events(&feed_of("ignored", &refs, query));
            assert_eq!(shown, ["child-started"], "{query}");
        }
        assert_eq!(
            Filter::from_query(&Query::parse("project=&kind=&routine=yes")),
            Filter::default()
        );
    }

    #[test]
    fn a_raw_row_stays_unless_a_project_or_kind_is_asked_for() {
        // The interpreted event makes Project `a` and kind `a` known, so they are not ignored.
        let known = event_line("a", r#","project":"a""#);
        let lines = [r#"{"schema":1,"at":"#, r#"{"schema":2}"#, known.as_str()];
        let raw = |query| {
            feed_of("raw-rows", &lines, query)
                .matches("class=\"raw\"")
                .count()
        };

        assert_eq!(raw(""), 2);
        assert_eq!(raw("routine=1"), 2);
        assert_eq!(raw("project=a"), 0);
        assert_eq!(raw("kind=a"), 0);
    }

    #[test]
    fn a_project_only_the_status_file_names_is_known() {
        let lines = [event_line("child-started", r#","project":"busy""#)];
        let root = state_root_with(
            "status-only-project",
            &[("2026-01-02", &[lines[0].as_str()])],
        );
        let now = parse_rfc3339("2026-01-02T12:00:00Z").unwrap();
        let quiet = ["quiet".to_string()];
        let page = render(&root, now, None, &Query::parse("project=quiet"), &quiet);
        let _ = fs::remove_dir_all(&root);

        assert!(page.contains("No events match."), "{page}");
        assert!(shown_events(&page).is_empty(), "{page}");
    }
}
