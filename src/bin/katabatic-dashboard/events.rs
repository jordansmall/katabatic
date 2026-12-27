//! The Dashboard's own reading of Events, from the database's `events_v1` and `children_v1`
//! views. It names only the fields it shows and ignores the rest, so a writer that adds a field
//! or an event kind does not break it.

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::events::parse_rfc3339;
use serde_json::Value;

use crate::history::{self, day_number, heading};
use crate::ledger::{self, palette_slot};
use crate::pages::{compact_duration, escape, external_link};
use crate::query::{Offset, Query, local};
use crate::read_model::{ReadModel, Unavailable};

/// One feed row: the stored `line` with its `id`, filed under its UTC `day`.
pub(crate) struct Entry {
    id: String,
    day: String,
    line: String,
}

pub(crate) struct Recent {
    entries: Vec<Entry>,
    /// The Project of every interpreted event read, whether or not the filter keeps it.
    projects: BTreeSet<String>,
    /// The kind (`event`) of every interpreted event read, likewise.
    kinds: BTreeSet<String>,
    /// A non-blank line was read, kept or not: tells a root with no events from one whose events
    /// the filter hides.
    read_any: bool,
    /// Rows to keep before the page is full.
    limit: usize,
}

impl Recent {
    pub(crate) fn new(limit: usize) -> Self {
        Recent {
            entries: Vec::new(),
            projects: BTreeSet::new(),
            kinds: BTreeSet::new(),
            read_any: false,
            limit,
        }
    }

    /// Takes the next older stored row, filed under its UTC `day`: it counts toward the
    /// Projects and kinds read, and is kept if `filter` keeps it. True once the page is full.
    pub(crate) fn take(
        &mut self,
        filter: Filter<'_>,
        id: String,
        day: String,
        line: String,
    ) -> bool {
        self.read_any = true;
        let kept = match read_line(&line) {
            Reading::Event(fields) => {
                if let Some(name) = fields.get("project").filter(|v| !v.is_null()) {
                    self.projects.insert(plain(name));
                }
                self.kinds
                    .extend(text(&fields, "event").map(str::to_string));
                filter.keeps(Some(&fields))
            }
            Reading::Raw(_) => filter.keeps(None),
        };
        if kept {
            self.entries.push(Entry { id, day, line });
        }
        self.entries.len() >= self.limit
    }
}

/// What the query narrows the feed to. Values are compared as received.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Filter<'a> {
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

    /// Whether the feed shows a row: `event` is the interpreted event, none for a row shown
    /// raw. A raw row has no project or kind to match, so it stays only while neither is asked
    /// for, and it is never routine.
    fn keeps(&self, event: Option<&Fields>) -> bool {
        let Some(fields) = event else {
            return self.project.is_none() && self.kind.is_none();
        };
        // A Request aimed at a Project names it as its target, not as its project; an abort's
        // target is a Child.
        let aimed = matches!(
            text(fields, "event"),
            Some("request-accepted" | "request-refused")
        ) && matches!(text(fields, "kind"), Some("check-now" | "try-again"));
        let project = fields
            .get("project")
            .or_else(|| fields.get("target").filter(|_| aimed))
            .filter(|value| !value.is_null());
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

fn text<'a>(fields: &'a Fields, key: &str) -> Option<&'a str> {
    fields.get(key).and_then(Value::as_str)
}

/// A Child as the read model reads it from the Events database.
#[derive(Default)]
pub(crate) struct Child {
    /// The identity the Events database keys it by.
    pub(crate) id: Option<String>,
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
    /// A late `pr-merged` for its Project and issue came after it ended. Only the read model sets it.
    pub(crate) merged_later: bool,
    pub(crate) child_log: Option<String>,
    /// The `at` of the newest event of this Child that names the Child log.
    pub(crate) child_log_at: Option<String>,
    pub(crate) pass_logs: Vec<String>,
    /// The `phase` of its newest `box-started`; none when that event carried none. The read model
    /// sets it for a Running card only.
    pub(crate) phase: Option<String>,
}

/// An event of a Project's own, as the read model reads it: its time and its line.
pub(crate) struct ProjectEvent {
    pub(crate) at: String,
    pub(crate) line: String,
}

/// The Children that have ended, newest first, with the Projects of every ended Child; the read
/// model builds it.
pub struct History {
    pub children: Vec<Child>,
    /// A Project's own Requests and pauses, newest first, within the span of the Children shown.
    /// Empty until the read model is asked for one Project's.
    pub(crate) events: Vec<ProjectEvent>,
    /// The start of the Child `before` named, when History shows it: this page ends there.
    pub(crate) cursor_started: Option<String>,
    /// The Projects of every ended Child, sorted, before the filter narrowed them: the choices a
    /// filter offers must not shrink to the one chosen.
    pub projects: Vec<String>,
    /// The identity of the last Child shown when older ones follow: where the next page starts.
    pub older: Option<String>,
    /// Whether the page follows a `before` cursor that was accepted.
    pub paged: bool,
    /// Whether reading stopped at `MAX_HISTORY_DEPTH` with Children still to read at or above
    /// the `through` Child.
    pub capped: bool,
}

/// A pull request URL, linked only when it is http or https: the value comes from an Events
/// file, and a `javascript:` URL must not become a link.
pub fn pull_request_link(url: &str) -> String {
    if is_web_url(url) {
        external_link("", url, url)
    } else {
        escape(url)
    }
}

pub(crate) fn is_web_url(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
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

/// The drill-in for one Child, from its row.
pub fn render_child(
    facts: &Child,
    removal_days: Option<u64>,
    query: &Query,
    now: SystemTime,
) -> String {
    let (project, child) = (&facts.project, &facts.child);
    // The read model returns only Children that started, so this is always the start.
    let started = facts.started.as_deref().unwrap_or_default();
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
        &format!("/child/{}", facts.id.as_deref().unwrap_or_default()),
        false,
    );
    format!(
        "<h1>Child {} of {}, started {}</h1>\n<section aria-label=\"Child\" data-part=\"child\" data-colour=\"{slot}\">\n\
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
    )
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

/// The drill-in link for the Child an event is about, from the event's own `childId`.
/// `child-not-started` is never linked, as that Child has no drill-in. `None` when the event
/// has no plain `childId`: the drill-in route compares the id as received, so one that would
/// need percent-encoding could not be matched.
fn child_href(fields: &Fields) -> Option<String> {
    if text(fields, "event")? == "child-not-started" {
        return None;
    }
    let id = text(fields, "childId").filter(|id| is_plain(id))?;
    Some(format!("/child/{id}"))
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

/// A Request's refusal `reason` in words; an unknown reason stands as it is.
pub(crate) fn refusal_in_words(reason: Option<&str>) -> String {
    match reason {
        Some("no-such-project") => "no such Project".to_string(),
        Some("disabled") => "Project is disabled".to_string(),
        Some("asleep") => "Project is outside its Awake window".to_string(),
        Some("paused") => "Project is Paused".to_string(),
        Some("rate-limited") => "Project is rate limited".to_string(),
        Some("stale") => "Request is too old".to_string(),
        Some("unreadable") => "Request file could not be read".to_string(),
        Some("not-backing-off") => "Project is not Backing off".to_string(),
        Some("no-such-child") => "no running Child".to_string(),
        Some(other) => other.to_string(),
        None => "unknown".to_string(),
    }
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
        "trial-brought-forward" => {
            "Backing-off wait ended early at a Request, so the Trial Child may start now"
                .to_string()
        }
        "paused" => {
            let by_whom = match (
                fields.get("origin").map(|origin| member(origin, "via")),
                fields.get("origin").map(|origin| member(origin, "user")),
            ) {
                (Some(via), Some(user)) if via == "cli" && !user.is_empty() => {
                    format!(", made by {user} at the command line")
                }
                (Some(via), _) if via == "cli" => ", made by the command line".to_string(),
                (Some(via), _) if via == "dashboard" => ", made on the Dashboard".to_string(),
                (Some(via), _) if !via.is_empty() => format!(", made by {via}"),
                _ => String::new(),
            };
            format!("Project paused until {}{by_whom}", or_unknown("ends"))
        }
        "resumed" => "Project resumed before its pause ended".to_string(),
        "pause-expired" => format!("Project's pause ended at {}", or_unknown("ends")),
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
        "request-accepted" | "request-refused" => {
            // An unreadable Request's file gave no target, so name it by its id.
            let request = match (field("kind").as_deref(), field("target")) {
                (Some("check-now"), target) => {
                    format!(
                        "Request to check {} now",
                        target.as_deref().unwrap_or("unknown")
                    )
                }
                (Some("try-again"), target) => {
                    format!(
                        "Request to try {} again",
                        target.as_deref().unwrap_or("unknown")
                    )
                }
                (Some("abort"), target) => {
                    format!(
                        "Request to abort Child {}",
                        target.as_deref().unwrap_or("unknown")
                    )
                }
                (Some(other), target) => {
                    format!(
                        "Request {other} for {}",
                        target.as_deref().unwrap_or("unknown")
                    )
                }
                (None, Some(target)) => format!("Request for {target}"),
                (None, None) if kind == "request-refused" => {
                    format!("Request {}", or_unknown("request"))
                }
                (None, None) => "Request for unknown".to_string(),
            };
            let origin = fields.get("origin");
            let by = |key: &str| origin.and_then(|origin| member(origin, key).into());
            let by_whom = match (by("via").as_deref(), by("user")) {
                // Only an unreadable Request has no origin to name.
                _ if origin.is_none() && kind == "request-refused" => String::new(),
                (Some("cli"), Some(user)) if !user.is_empty() => {
                    format!(", made by {user} at the command line")
                }
                (Some("cli"), _) => ", made by the command line".to_string(),
                (Some("dashboard"), _) => ", made on the Dashboard".to_string(),
                (Some(via), _) if !via.is_empty() => format!(", made by {via}"),
                _ => ", made by an unknown origin".to_string(),
            };
            if kind == "request-accepted" {
                format!("{request} accepted{by_whom}")
            } else {
                let why = refusal_in_words(field("reason").as_deref());
                format!("{request} refused{by_whom}: {why}")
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

/// A Project's own event as a row of its History: the time, the Project and the sentence the
/// Events page gives it. `None` for a line that is not an interpreted event.
pub(crate) fn project_event_row(event: &ProjectEvent, offset: Option<Offset>) -> Option<String> {
    let Reading::Event(fields) = read_line(&event.line) else {
        return None;
    };
    let at = escape(&event.at);
    let time = if parse_rfc3339(&event.at).is_some() {
        let shown = local(&event.at, offset)[11..16].to_string();
        format!("<time datetime=\"{at}\" title=\"{at}\">{shown}</time>")
    } else {
        format!("<time title=\"{at}\">{at}</time>")
    };
    let name = fields.get("project").filter(|v| !v.is_null()).map(plain);
    // A Request names its Project as its target.
    let name = name.or_else(|| text(&fields, "target").map(str::to_string))?;
    let slot = ledger::palette_slot(&name);
    Some(format!(
        "<li data-event data-colour=\"{slot}\"><div>{time} \
         <span><span data-colour=\"{slot}\"></span>{}</span> <span data-sentence>{}</span></div></li>\n",
        escape(&name),
        sentence(&fields, None)
    ))
}

fn event_row(fields: &Fields, offset: Option<Offset>, query: &Query) -> String {
    let cell = |key: &str| escape(&fields.get(key).map(plain).unwrap_or_default());
    let at = text(fields, "at").unwrap_or_default();
    let time = if parse_rfc3339(at).is_some() {
        let shown = local(at, offset)[11..16].to_string();
        let at = escape(at);
        format!("<time datetime=\"{at}\" title=\"{at}\">{shown}</time>")
    } else {
        format!("<time title=\"{0}\">{0}</time>", escape(at))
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
    let sentence = sentence(fields, child_href(fields).as_deref());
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
                    escape(&format!(
                        "/events{}",
                        query.without("before").with("kind", Some(kind))
                    )),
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
    Day(Option<u64>),
}

/// The heading, and the day it stands for, of a stored row's UTC date, whatever the offset.
fn stored_day(date: &str, today: u64) -> (Option<u64>, String) {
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

fn line_html(line: &str, offset: Option<Offset>, query: &Query, today: u64) -> Row {
    match read_line(line) {
        Reading::Event(fields) => {
            let at = text(&fields, "at");
            let day = at
                .and_then(parse_rfc3339)
                .map(|time| day_number(time, offset));
            Row::Event {
                html: event_row(&fields, offset, query),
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
        // A changed filter starts the feed over from its newest row.
        let href = format!("/events{}", query.without("before").with(name, value));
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

/// `asked` without a Project or kind no Project or event has, which is ignored as if absent. The
/// rows `found` are only a page of the table, so a value they lack is looked up in all of it.
fn known_filter<'a>(
    model: &ReadModel,
    asked: Filter<'a>,
    found: &Recent,
    status_projects: &[String],
) -> Result<Filter<'a>, Unavailable> {
    let project = match asked.project {
        Some(name)
            if status_projects.iter().any(|known| known == name)
                || found.projects.contains(name)
                || model.has_project(name)? =>
        {
            Some(name)
        }
        _ => None,
    };
    let kind = match asked.kind {
        Some(kind) if found.kinds.contains(kind) || model.has_kind(kind)? => Some(kind),
        _ => None,
    };
    Ok(Filter {
        project,
        kind,
        ..asked
    })
}

/// `status_projects` are the names the status file lists; the feed adds those of its rows.
pub fn render(
    model: &ReadModel,
    now: SystemTime,
    offset: Option<Offset>,
    query: &Query,
    status_projects: &[String],
) -> String {
    let asked = Filter::from_query(query);
    let size = query.page_size();
    let before = match query.before() {
        Some(id) => match model.has_event(id) {
            Ok(known) => known.then_some(id),
            Err(unavailable) => return unavailable.explanation(),
        },
        None => None,
    };
    let mut found = match model.recent(asked, before, size) {
        Ok(found) => found,
        Err(unavailable) => return unavailable.explanation(),
    };
    let filter = match known_filter(model, asked, &found, status_projects) {
        Ok(filter) => filter,
        Err(unavailable) => return unavailable.explanation(),
    };
    if filter != asked {
        found = match model.recent(filter, before, size) {
            Ok(found) => found,
            Err(unavailable) => return unavailable.explanation(),
        };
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
        mut entries,
        projects: seen,
        read_any,
        ..
    } = found;
    // `recent` reads one row past the page: its presence is what makes an Older link.
    let has_older = entries.len() > size;
    entries.truncate(size);
    let older = entries
        .last()
        .filter(|_| has_older)
        .map(|entry| entry.id.clone());
    let projects: BTreeSet<String> = status_projects.iter().cloned().chain(seen).collect();
    if entries.is_empty() {
        if before.is_some() {
            let newest = format!("/events{}", query.with("before", None));
            return format!(
                "{}<p>No older events. <a href=\"{}\">Newest</a></p>",
                filters(&filter, query, &projects),
                escape(&newest)
            );
        }
        if !read_any && filter.project.is_none() && filter.kind.is_none() {
            return "<p>No events yet in this State root.</p>".into();
        }
        let clear = format!("/events{}", query.settings());
        return format!(
            "{}<p>No events match. <a href=\"{}\">Clear the filters</a></p>",
            filters(&filter, query, &projects),
            escape(&clear)
        );
    }
    let today = day_number(now, offset);
    // A row with no day of its own (raw, or an event whose `at` does not parse) takes its
    // neighbour's group, so placing it needs the rows after it: collect them all first.
    let rows: Vec<(String, Row)> = entries
        .into_iter()
        .map(|Entry { day, line, .. }| (day, line_html(&line, offset, query, today)))
        .collect();
    let mut placed: Vec<(Group, String)> = Vec::with_capacity(rows.len());
    for (at, (stored_date, row)) in rows.iter().enumerate() {
        if let Row::Event {
            day: Some(day),
            heading,
            ..
        } = row
        {
            placed.push((Group::Day(Some(*day)), heading.clone()));
            continue;
        }
        // Rows are in write order, so a clock stepping back over UTC midnight can split one stored
        // date into separate runs: only the run right after this row is searched.
        let same_day = |(other, _): &&(String, Row)| other == stored_date;
        let next_dated =
            rows[at + 1..]
                .iter()
                .take_while(same_day)
                .find_map(|(_, row)| match row {
                    Row::Event {
                        day: Some(day),
                        heading,
                        ..
                    } => Some((Group::Day(Some(*day)), heading.clone())),
                    _ => None,
                });
        let own = match placed.last() {
            Some(previous) if at > 0 && rows[at - 1].0 == *stored_date => Some(previous.clone()),
            _ => next_dated,
        };
        placed.push(own.unwrap_or_else(|| {
            let (day, heading) = stored_day(stored_date, today);
            (Group::Day(day), heading)
        }));
    }
    let mut out = filters(&filter, query, &projects);
    out.push_str("<section aria-labelledby=\"events-heading\" data-part=\"events\"><h2 id=\"events-heading\">Events</h2>\n");
    let mut group = Group::Start;
    for ((_, row), (wanted, heading)) in rows.into_iter().zip(placed) {
        if group != wanted {
            if group != Group::Start {
                out.push_str("</ul>\n");
            }
            out.push_str(&format!("<h3>{heading}</h3>\n"));
            out.push_str("<ul>\n");
            group = wanted.clone();
        }
        out.push_str(match &row {
            Row::Event { html, .. } | Row::Raw(html) => html,
        });
    }
    out.push_str("</ul>\n");
    // Inside the section the refresh script swaps, so the link follows the rows it was made for.
    if let Some(id) = older {
        out.push_str(&format!(
            "<p><a href=\"/events{}\">Older</a></p>\n",
            escape(&query.with("before", Some(&id)))
        ));
    }
    out.push_str("</section>");
    out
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

pub(crate) fn unix_seconds(at: &str) -> Option<i64> {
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
    use crate::query::PAGE_SIZE;
    use std::path::Path;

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
    fn a_request_reads_as_a_sentence_with_who_made_it_and_why_it_was_refused() {
        let accepted = fields(
            r#"{"event":"request-accepted","request":"r1","kind":"check-now","target":"demo","origin":{"via":"cli","user":"alice"}}"#,
        );
        assert_eq!(
            sentence(&accepted, None),
            "Request to check demo now accepted, made by alice at the command line"
        );
        for (reason, said) in [
            ("no-such-project", "no such Project"),
            ("disabled", "Project is disabled"),
            ("asleep", "Project is outside its Awake window"),
            ("paused", "Project is Paused"),
            ("rate-limited", "Project is rate limited"),
            ("stale", "Request is too old"),
            ("unreadable", "Request file could not be read"),
            ("from-later", "from-later"),
        ] {
            let refused = fields(&format!(
                r#"{{"event":"request-refused","request":"r1","kind":"check-now","target":"demo","origin":{{"via":"cli","user":"alice"}},"reason":"{reason}"}}"#
            ));
            assert_eq!(
                sentence(&refused, None),
                format!(
                    "Request to check demo now refused, made by alice at the command line: {said}"
                )
            );
        }
        let unreadable =
            fields(r#"{"event":"request-refused","request":"r1","reason":"unreadable"}"#);
        assert_eq!(
            sentence(&unreadable, None),
            "Request r1 refused: Request file could not be read"
        );
    }

    #[test]
    fn a_request_made_from_the_dashboard_says_so() {
        let accepted = fields(
            r#"{"event":"request-accepted","request":"r1","kind":"check-now","target":"demo","origin":{"via":"dashboard"}}"#,
        );
        assert_eq!(
            sentence(&accepted, None),
            "Request to check demo now accepted, made on the Dashboard"
        );
    }

    #[test]
    fn an_accepted_request_with_no_kind_or_target_is_not_named_by_its_id() {
        let accepted = fields(r#"{"event":"request-accepted","request":"r1"}"#);
        assert_eq!(
            sentence(&accepted, None),
            "Request for unknown accepted, made by an unknown origin"
        );
    }

    #[test]
    fn a_try_again_request_and_its_outcome_read_as_sentences() {
        let accepted = fields(
            r#"{"event":"request-accepted","request":"r1","kind":"try-again","target":"demo","origin":{"via":"cli","user":"alice"}}"#,
        );
        assert_eq!(
            sentence(&accepted, None),
            "Request to try demo again accepted, made by alice at the command line"
        );
        let refused = fields(
            r#"{"event":"request-refused","request":"r1","kind":"try-again","target":"demo","origin":{"via":"cli","user":"alice"},"reason":"not-backing-off"}"#,
        );
        assert_eq!(
            sentence(&refused, None),
            "Request to try demo again refused, made by alice at the command line: Project is not Backing off"
        );
        let brought =
            fields(r#"{"event":"trial-brought-forward","project":"demo","request":"r1"}"#);
        assert_eq!(
            sentence(&brought, None),
            "Backing-off wait ended early at a Request, so the Trial Child may start now"
        );
    }

    #[test]
    fn an_abort_request_reads_as_a_sentence_naming_the_child() {
        let refused = fields(
            r#"{"event":"request-refused","request":"r1","kind":"abort","target":"c-1","origin":{"via":"cli","user":"alice"},"reason":"no-such-child"}"#,
        );
        assert_eq!(
            sentence(&refused, None),
            "Request to abort Child c-1 refused, made by alice at the command line: no running Child"
        );
    }

    #[test]
    fn a_pause_made_on_the_dashboard_says_so_as_a_request_does() {
        let paused = fields(
            r#"{"event":"paused","project":"demo","origin":{"via":"dashboard"},"ends":"2026-01-02T05:00:00Z"}"#,
        );
        assert_eq!(
            sentence(&paused, None),
            "Project paused until 2026-01-02T05:00:00Z, made on the Dashboard"
        );
    }

    #[test]
    fn a_pause_its_resume_and_its_expiry_read_as_sentences() {
        let paused = fields(
            r#"{"event":"paused","project":"demo","made":"2026-01-02T03:00:00Z","origin":{"via":"cli","user":"alice"},"ends":"2026-01-02T05:00:00Z"}"#,
        );
        assert_eq!(
            sentence(&paused, None),
            "Project paused until 2026-01-02T05:00:00Z, made by alice at the command line"
        );
        let partial =
            fields(r#"{"event":"paused","project":"demo","ends":"2026-01-02T05:00:00Z"}"#);
        assert_eq!(
            sentence(&partial, None),
            "Project paused until 2026-01-02T05:00:00Z"
        );
        let resumed = fields(r#"{"event":"resumed","project":"demo"}"#);
        assert_eq!(
            sentence(&resumed, None),
            "Project resumed before its pause ended"
        );
        let expired =
            fields(r#"{"event":"pause-expired","project":"demo","ends":"2026-01-02T05:00:00Z"}"#);
        assert_eq!(
            sentence(&expired, None),
            "Project's pause ended at 2026-01-02T05:00:00Z"
        );
    }

    #[test]
    fn values_in_sentences_are_escaped() {
        let hostile = "<i>\"&'";
        let strings = [
            "child", "issue", "slot", "kind", "why", "error", "phase", "reset", "outcome",
            "reason", "exit", "recover", "note", "cause", "result", "account", "message",
            "applied", "old", "new", "from", "to", "work", "research", "children", "count",
            "request", "target",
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
            event.insert(
                "origin".into(),
                serde_json::json!({"via": hostile, "user": hostile}),
            );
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

    /// A State root whose Events database holds `days`' lines, in day order and then line order,
    /// through the database's own `insert`, so a later line is a newer row. There is no `events/`.
    fn state_root_with(label: &str, days: &[(&str, &[&str])]) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "katabatic-dashboard-events-{label}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let mut db =
            katabatic::events_database::open(&root.join(katabatic::events_database::FILE_NAME))
                .unwrap();
        let mut days: Vec<_> = days.iter().collect();
        days.sort_by_key(|(day, _)| *day);
        let tx = db.transaction().unwrap();
        let mut id = 0;
        for (_, lines) in days {
            for line in *lines {
                id += 1;
                let id = format!("01945f2c-0000-7000-8000-{id:012x}");
                katabatic::events_database::insert(&tx, &id, line).unwrap();
            }
        }
        tx.commit().unwrap();
        root
    }

    /// `render` over the database of `root`.
    fn render_files(
        root: &Path,
        now: SystemTime,
        offset: Option<Offset>,
        query: &Query,
        status_projects: &[String],
    ) -> String {
        let model = crate::read_model::open(root).unwrap_or_else(|_| panic!("no read model"));
        render(&model, now, offset, query, status_projects)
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
        let page = render_files(&root, now, None, &Query::parse(""), &[]);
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
    fn a_pull_request_is_a_link_only_for_http_and_https() {
        assert_eq!(
            pull_request_link("https://example/pr/1?a=1&b=2"),
            "<a href=\"https://example/pr/1?a=1&amp;b=2\" target=\"_blank\" rel=\"noopener noreferrer\">https://example/pr/1?a=1&amp;b=2<span class=\"visually-hidden\"> (opens in a new tab)</span></a>"
        );
        assert!(pull_request_link("http://example/pr/1").starts_with("<a href="));
        assert_eq!(
            pull_request_link("javascript:alert(1)<"),
            "javascript:alert(1)&lt;"
        );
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
        let page = render_files(&root, now, None, &Query::parse(""), &[]);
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
        let page = render_files(&root, now, None, &Query::parse(""), &[]);
        let _ = fs::remove_dir_all(&root);

        assert!(page.contains("host"), "{page}");
        assert!(!page.contains("data-colour"), "{page}");
    }

    fn feed_of(label: &str, lines: &[&str], query: &str) -> String {
        let root = state_root_with(label, &[("2026-01-02", lines)]);
        let now = parse_rfc3339("2026-01-02T12:00:00Z").unwrap();
        let query = Query::parse(query);
        let page = render_files(&root, now, None, &query, &[]);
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
        let routine: Vec<String> = (0..PAGE_SIZE + 50)
            .map(|_| {
                r#"{"schema":1,"at":"2026-01-03T10:00:00Z","event":"box-started"}"#.to_string()
            })
            .collect();
        let routine: Vec<&str> = routine.iter().map(String::as_str).collect();
        let older: Vec<String> = (0..PAGE_SIZE + 50)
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
        let page = render_files(&root, now, None, &Query::parse(""), &[]);
        let _ = fs::remove_dir_all(&root);

        assert_eq!(shown_events(&page).len(), PAGE_SIZE, "{page}");
        assert!(shown_events(&page).iter().all(|event| event == "a"));
        assert!(
            page.contains(&format!("Child {}", PAGE_SIZE + 49)),
            "the newest kept row leads"
        );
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
        let lines = [
            r#"{"schema":3,"at":"2026-01-02T09:00:00Z","event":"x"}"#,
            r#"{"schema":2,"at":"2026-01-02T09:30:00Z","event":"x"}"#,
            known.as_str(),
        ];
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
        let page = render_files(&root, now, None, &Query::parse("project=quiet"), &quiet);
        let _ = fs::remove_dir_all(&root);

        assert!(page.contains("No events match."), "{page}");
        assert!(shown_events(&page).is_empty(), "{page}");
    }
}
