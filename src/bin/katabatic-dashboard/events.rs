//! The Dashboard's own reading of Events, from the database's `events_v1` and `children_v1`
//! views. It names only the fields it shows and ignores the rest, so a writer that adds a field
//! or an event kind does not break it.

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::events::{ClaimedIssue, Event, HeldCause, HoldEndedCause, Open, parse_rfc3339};
use katabatic::requests::{Kind, Origin, Refusal};
use serde_json::Value;

use crate::history::{self, day_number, heading};
use crate::ledger::{self, palette_slot};
use crate::pages::{compact_duration, escape, external_link};
use crate::query::{Offset, Query, local};
use crate::read_model::{Explanation, ReadModel, Reason, Unavailable, names_project};
pub(crate) use katabatic::read_model::{Child, History, ProjectEvent, Reading, unix_seconds};

/// One feed row: the stored line as read, with its `id`, filed under its UTC `day`.
pub(crate) struct Entry {
    id: String,
    day: String,
    reading: Reading,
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
        reading: Reading,
    ) -> bool {
        self.read_any = true;
        let kept = match shown_fields(&reading) {
            Some(fields) => {
                if let Some(name) = fields.get("project").filter(|v| !v.is_null()) {
                    self.projects.insert(plain(name));
                }
                self.kinds.extend(text(fields, "event").map(str::to_string));
                filter.keeps(Some(fields))
            }
            None => filter.keeps(None),
        };
        if kept {
            self.entries.push(Entry { id, day, reading });
        }
        self.entries.len() >= self.limit
    }
}

/// The feed `filter` keeps from the rows older than `before` (all of them, for none), newest
/// first, read lazily so the scan stops once `size` rows and one more are kept: the extra row
/// says an older page exists.
fn recent(
    model: &ReadModel,
    filter: Filter<'_>,
    before: Option<&str>,
    size: usize,
) -> Result<Recent, Unavailable> {
    let mut recent = Recent::new(size + 1);
    model.recent(before, |id, day, reading| {
        recent.take(filter, id, day, reading)
    })?;
    Ok(recent)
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
        // A Request aimed at a Project names it as its target, not as its project.
        let aimed = matches!(
            text(fields, "event"),
            Some("request-accepted" | "request-refused")
        ) && text(fields, "kind")
            .and_then(|word| serde_json::from_value(serde_json::Value::from(word)).ok())
            .is_some_and(names_project);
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

/// The sentence for one Events line shown as an event, `link_child` saying whether the Child's
/// number links to its drill-in: a line this build reads is told by its [`Event`], any other by
/// the fallback.
fn sentence(reading: &Reading, fields: &Fields, link_child: bool) -> String {
    match reading {
        Reading::Known { event, .. } => {
            let href = link_child.then(|| event_child_href(event)).flatten();
            known_sentence(event, href.as_deref())
        }
        _ => {
            let href = link_child.then(|| child_href(fields)).flatten();
            unknown_sentence(fields, href.as_deref())
        }
    }
}

/// One event this build does not read as an [`Event`]: a kind from a newer Katabatic, or a known
/// one whose fields do not read. It reads as its name, in an element of its own, and then its
/// `why` when it has one; an event with no kind reads as `(no kind)`.
fn unknown_sentence(fields: &Fields, child_href: Option<&str>) -> String {
    let kind = text(fields, "event").unwrap_or_default();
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
pub(crate) fn refusal_in_words(reason: &Reason) -> String {
    match reason {
        Reason::Known(Refusal::NoSuchProject) => "no such Project".to_string(),
        Reason::Known(Refusal::Disabled) => "Project is disabled".to_string(),
        Reason::Known(Refusal::Asleep) => "Project is outside its Awake window".to_string(),
        Reason::Known(Refusal::Paused) => "Project is Paused".to_string(),
        Reason::Known(Refusal::RateLimited) => "Project is rate limited".to_string(),
        Reason::Known(Refusal::Stale) => "Request is too old".to_string(),
        Reason::Known(Refusal::Unreadable) => "Request file could not be read".to_string(),
        Reason::Known(Refusal::NotBackingOff) => "Project is not Backing off".to_string(),
        Reason::Known(Refusal::NoSuchChild) => "no running Child".to_string(),
        Reason::Unknown(Some(other)) => other.clone(),
        Reason::Unknown(None) => "unknown".to_string(),
    }
}

/// A member of a value a newer build wrote, as text as written; `None` when it has none. A newer
/// build's value is read only this way, so how it reads is in one place.
fn written(value: &Value, key: &str) -> Option<String> {
    value.get(key).filter(|value| !value.is_null()).map(plain)
}

/// The name of a Hold's cause a newer build wrote, which is the whole line's `cause` member.
fn unknown_cause(value: &Value) -> String {
    value
        .get("cause")
        .and_then(Value::as_str)
        .map_or_else(|| "unknown cause".to_string(), escape)
}

const UNKNOWN_ORIGIN: &str = ", made by an unknown origin";

/// Who made a Request or a pause, as the tail of a sentence. `unnamed` is the tail for an origin a
/// newer build wrote that names no one.
fn made_by(origin: &Open<Origin>, unnamed: &str) -> String {
    match origin {
        Open::Known(Origin::Cli { user }) if !user.is_empty() => {
            format!(", made by {} at the command line", escape(user))
        }
        Open::Known(Origin::Cli { .. }) => ", made by the command line".to_string(),
        Open::Known(Origin::Dashboard) => ", made on the Dashboard".to_string(),
        Open::Unknown(value) => {
            let via = written(value, "via").unwrap_or_default();
            let user = written(value, "user").unwrap_or_default();
            match via.as_str() {
                "cli" if !user.is_empty() => {
                    format!(", made by {} at the command line", escape(&user))
                }
                "cli" => ", made by the command line".to_string(),
                "dashboard" => ", made on the Dashboard".to_string(),
                "" => unnamed.to_string(),
                via => format!(", made by {}", escape(via)),
            }
        }
    }
}

/// The drill-in link for the Child an event is about, from the event's own `childId`. A
/// `child-not-started` is never linked, as that Child has no drill-in; nor is an id that is not
/// plain (see [`child_href`]).
fn event_child_href(event: &Event) -> Option<String> {
    let id = match event {
        Event::ChildStarted { child_id, .. }
        | Event::LeftoverChildGone { child_id, .. }
        | Event::LeftoverChildAskedToStop { child_id, .. }
        | Event::LeftoverChildEnded { child_id, .. }
        | Event::ChildClaimed { child_id, .. }
        | Event::BoxStarted { child_id, .. }
        | Event::WaitingOutALimit { child_id, .. }
        | Event::WaitingOutALimitEnded { child_id, .. }
        | Event::ChildEnded { child_id, .. }
        | Event::ReportLineUndecodable { child_id, .. }
        | Event::TurnExpired { child_id, .. }
        | Event::PrMerged { child_id, .. } => child_id.as_deref(),
        Event::ChildAdopted { child_id, .. } => Some(child_id.as_str()),
        Event::ChildNotStarted { .. }
        | Event::RecoverOutcome { .. }
        | Event::Held { .. }
        | Event::HoldEnded { .. }
        | Event::BoxBuilt { .. }
        | Event::ForeignClaimsChanged { .. }
        | Event::ExternalBlockersChanged { .. }
        | Event::PoolResized { .. }
        | Event::ModelAccountLimited { .. }
        | Event::ModelAccountReleased { .. }
        | Event::ProjectAsleep { .. }
        | Event::ProjectAwake { .. }
        | Event::BackingOff { .. }
        | Event::BackingOffEnded { .. }
        | Event::DemandChanged { .. }
        | Event::ProbeFailed { .. }
        | Event::ProbeRateLimited { .. }
        | Event::ProbeRecovered { .. }
        | Event::SweepFailed { .. }
        | Event::SweepRecovered { .. }
        | Event::LateMergeRecorded { .. }
        | Event::RequestAccepted { .. }
        | Event::RequestRefused { .. }
        | Event::TrialBroughtForward { .. }
        | Event::Paused { .. }
        | Event::Resumed { .. }
        | Event::PauseExpired { .. }
        | Event::Stopping
        | Event::BeganWaitingToReplaceItself { .. }
        | Event::ReplacementCancelled { .. }
        | Event::ReplacementFailed { .. }
        | Event::Replaced { .. }
        | Event::EventsLost { .. } => None,
    };
    Some(format!("/child/{}", id.filter(|id| is_plain(id))?))
}

/// Names the first Request of a pair as a sentence's subject; an unreadable Request's file gave
/// no kind or target, so it is named by its id.
fn request_words(kind: Option<&Open<Kind>>, target: Option<&str>, request: &str) -> String {
    let target_or_unknown = target.map_or_else(|| "unknown".to_string(), escape);
    match (kind, target) {
        (Some(Open::Known(Kind::CheckNow)), _) => {
            format!("Request to check {target_or_unknown} now")
        }
        (Some(Open::Known(Kind::TryAgain)), _) => {
            format!("Request to try {target_or_unknown} again")
        }
        (Some(Open::Known(Kind::Abort)), _) => {
            format!("Request to abort Child {target_or_unknown}")
        }
        (Some(Open::Unknown(other)), _) => {
            format!("Request {} for {target_or_unknown}", escape(&plain(other)))
        }
        (None, Some(target)) => format!("Request for {}", escape(target)),
        (None, None) => format!("Request {}", escape(request)),
    }
}

/// One event as a sentence of HTML. `child_href` is where the Child's number links to, or `None`
/// to leave it as text.
///
/// The match names every [`Event`] and no `_`, so a new kind needs a sentence here to compile.
/// The Project and Slot are not repeated: the row already has a column for each.
fn known_sentence(event: &Event, child_href: Option<&str>) -> String {
    // Every value that reaches a sentence goes through `escape`, so a sentence is never unescaped.
    let named = |child: u64| match child_href {
        Some(href) => format!("Child <a href=\"{}\">{child}</a>", escape(href)),
        None => format!("Child {child}"),
    };
    let named_of_issue = |child: u64, issue: Option<&str>| match issue {
        Some(issue) => format!("{} (#{})", named(child), escape(issue)),
        None => named(child),
    };
    let after = |value: &Option<String>, joiner: &str| {
        value
            .as_deref()
            .map(|value| format!("{joiner}{}", escape(value)))
            .unwrap_or_default()
    };
    // A pull request is linked only when it is a web URL, and `pull_request_link` escapes it
    // either way.
    let pull_request = |url: &Option<String>, label: &str, joiner: &str| {
        url.as_deref()
            .map(|url| format!("{joiner}{label}{}", pull_request_link(url)))
            .unwrap_or_default()
    };
    let listed = |items: Vec<String>, separator: &str| {
        if items.is_empty() {
            "none".to_string()
        } else {
            items.join(separator)
        }
    };
    let cause = |cause: &str, detail: String| {
        if detail.is_empty() {
            cause.to_string()
        } else {
            format!("{cause}: {detail}")
        }
    };
    let claimed = |issues: &[ClaimedIssue], with_kind: bool| {
        let items = issues
            .iter()
            .map(|claimed| {
                if with_kind {
                    format!("#{} ({})", escape(&claimed.issue), escape(&claimed.kind))
                } else {
                    format!("#{}", escape(&claimed.issue))
                }
            })
            .collect();
        listed(items, ", ")
    };
    match event {
        Event::ChildStarted { child, kind, .. } => {
            format!("{} started as a {} Child", named(*child), escape(kind))
        }
        Event::ChildAdopted { child, issue, .. } => format!(
            "{} was taken up across the upgrade and given an identity",
            named_of_issue(*child, issue.as_deref())
        ),
        Event::LeftoverChildGone { child, issue, .. } => format!(
            "{} from an earlier Katabatic had already gone",
            named_of_issue(*child, issue.as_deref())
        ),
        Event::LeftoverChildAskedToStop { child, issue, .. } => format!(
            "{} from an earlier Katabatic was asked to stop",
            named_of_issue(*child, issue.as_deref())
        ),
        Event::LeftoverChildEnded { child, issue, .. } => format!(
            "{} from an earlier Katabatic ended",
            named_of_issue(*child, issue.as_deref())
        ),
        Event::ChildNotStarted {
            child, why, error, ..
        } => format!(
            "{} not started: {}{}",
            named(*child),
            escape(why),
            after(error, " · ")
        ),
        Event::ChildClaimed { child, issue, .. } => {
            format!("{} claimed #{}", named(*child), escape(issue))
        }
        Event::BoxStarted {
            child,
            issue,
            phase,
            ..
        } => {
            let child = named_of_issue(*child, Some(issue));
            match phase {
                Some(phase) => format!("{child} started a {} Box", escape(phase)),
                None => format!("{child} started a Box"),
            }
        }
        Event::WaitingOutALimit {
            child,
            issue,
            reset,
            ..
        } => format!(
            "{} is waiting out a limit{}",
            named_of_issue(*child, Some(issue)),
            after(reset, ", reset ")
        ),
        Event::WaitingOutALimitEnded { child, issue, .. } => format!(
            "{} stopped waiting out a limit",
            named_of_issue(*child, Some(issue))
        ),
        Event::RecoverOutcome { issue, outcome, .. } => format!(
            "A recover Child settled #{}: {}",
            escape(issue),
            escape(outcome)
        ),
        Event::ChildEnded {
            child,
            issue,
            exit,
            code,
            reason,
            outcome,
            recover,
            note,
            why,
            pr_url,
            ..
        } => {
            let ended = outcome.as_deref().or(reason.as_deref()).unwrap_or(exit);
            let code = code
                .filter(|code| *code != 0)
                .map(|code| format!(" (exit {code})"));
            format!(
                "{} ended: {}{}{}{}{}{}",
                named_of_issue(*child, issue.as_deref()),
                escape(ended),
                code.unwrap_or_default(),
                after(recover, " · "),
                after(note, " · "),
                after(why, " · "),
                pull_request(pr_url, "pull request ", " · ")
            )
        }
        Event::ReportLineUndecodable { child, .. } => {
            format!(
                "{} wrote a report line that could not be decoded",
                named(*child)
            )
        }
        Event::TurnExpired { child, .. } => format!("{}'s turn expired", named(*child)),
        Event::Held { cause: held, .. } => {
            let held = match held {
                Open::Known(held) => held,
                Open::Unknown(value) => {
                    return format!("Project Held: {}", unknown_cause(value));
                }
            };
            let (name, detail) = match held {
                HeldCause::Credentials { need, .. } => {
                    let alternatives = need
                        .iter()
                        .map(|names| {
                            names
                                .iter()
                                .map(|name| escape(name))
                                .collect::<Vec<_>>()
                                .join(" + ")
                        })
                        .collect();
                    (
                        "credentials",
                        format!("needs {}", listed(alternatives, " or ")),
                    )
                }
                HeldCause::ForeignClaim { issues, .. } => ("foreign-claim", claimed(issues, true)),
                HeldCause::Box => ("box", String::new()),
                HeldCause::Runtime { reason } => ("runtime", escape(reason)),
                HeldCause::ModelAccount => ("model-account", String::new()),
            };
            format!("Project Held: {}", cause(name, detail))
        }
        Event::HoldEnded { cause: ended, .. } => {
            let ended = match ended {
                Open::Known(ended) => ended,
                Open::Unknown(value) => {
                    return format!("Project hold ended: {}", unknown_cause(value));
                }
            };
            let (name, detail) = match ended {
                HoldEndedCause::Credentials => ("credentials", String::new()),
                HoldEndedCause::ForeignClaim { issues } => {
                    ("foreign-claim", claimed(issues, false))
                }
                HoldEndedCause::Runtime { reason } => ("runtime", escape(reason)),
                HoldEndedCause::Box { .. } => ("box", String::new()),
            };
            format!("Project hold ended: {}", cause(name, detail))
        }
        Event::BoxBuilt { result, .. } => format!("Box build {}", escape(result)),
        Event::ForeignClaimsChanged { issues, .. } => {
            format!("Foreign claims changed: {}", claimed(issues, false))
        }
        Event::ExternalBlockersChanged { issues, .. } => {
            let items = issues
                .iter()
                .map(|blocked| {
                    format!(
                        "#{} waits on {}",
                        escape(&blocked.issue),
                        escape(&blocked.blocker)
                    )
                })
                .collect();
            format!("External blockers changed: {}", listed(items, ", "))
        }
        Event::PoolResized { from, to } => format!("Pool resized from {from} to {to}"),
        Event::ModelAccountLimited { acct } => format!(
            "Model account {} limited",
            acct.as_deref().map_or_else(|| "(host)".to_string(), escape)
        ),
        Event::ModelAccountReleased { acct } => format!(
            "Model account {} released",
            acct.as_deref().map_or_else(|| "(host)".to_string(), escape)
        ),
        Event::ProjectAsleep { .. } => {
            "Project outside its Awake window, so it starts nothing".to_string()
        }
        Event::ProjectAwake { .. } => "Project inside its Awake window again".to_string(),
        Event::BackingOff { .. } => "Project started Backing off".to_string(),
        Event::BackingOffEnded { .. } => "Project stopped Backing off".to_string(),
        Event::TrialBroughtForward { .. } => {
            "Backing-off wait ended early at a Request, so the Trial Child may start now"
                .to_string()
        }
        Event::Paused { origin, ends, .. } => format!(
            "Project paused until {}{}",
            escape(ends),
            origin
                .as_ref()
                .map(|origin| made_by(origin, ""))
                .unwrap_or_default()
        ),
        Event::Resumed { .. } => "Project resumed before its pause ended".to_string(),
        Event::PauseExpired { ends, .. } => format!("Project's pause ended at {}", escape(ends)),
        Event::DemandChanged {
            research,
            work,
            recover,
            ..
        } => format!("Demand changed: work {work}, research {research}, recover {recover}"),
        Event::ProbeFailed { cause, message, .. } => format!(
            "Asking for Demand failed: {}{}",
            escape(cause),
            after(message, " · ")
        ),
        Event::ProbeRateLimited { reset, .. } => {
            format!(
                "Asking for Demand was rate limited{}",
                after(reset, ", reset ")
            )
        }
        Event::ProbeRecovered { .. } => "Asking for Demand worked again".to_string(),
        Event::SweepFailed { .. } => "Late-merge sweep failed".to_string(),
        Event::SweepRecovered { .. } => "Late-merge sweep recovered".to_string(),
        Event::LateMergeRecorded { issue, .. } => {
            format!("Late merge recorded for #{}", escape(issue))
        }
        Event::PrMerged {
            child,
            issue,
            pr_url,
            ..
        } => {
            let pull_request = pull_request(pr_url, "", " · ");
            match child {
                Some(child) => format!(
                    "{}'s pull request for #{} merged{pull_request}",
                    named(*child),
                    escape(issue)
                ),
                None => format!(
                    "Pull request for #{} merged late{pull_request}",
                    escape(issue)
                ),
            }
        }
        Event::RequestAccepted {
            kind,
            target,
            origin,
            ..
        } => format!(
            "{} accepted{}",
            request_words(Some(kind), Some(target), ""),
            made_by(origin, UNKNOWN_ORIGIN)
        ),
        Event::RequestRefused {
            request,
            kind,
            target,
            origin,
            reason,
        } => format!(
            "{} refused{}: {}",
            request_words(kind.as_ref(), target.as_deref(), request),
            // Only an unreadable Request has no origin to name.
            origin
                .as_ref()
                .map(|origin| made_by(origin, UNKNOWN_ORIGIN))
                .unwrap_or_default(),
            escape(&refusal_in_words(&match reason {
                Open::Known(reason) => Reason::Known(*reason),
                Open::Unknown(value) => Reason::Unknown(Some(plain(value))),
            }))
        ),
        Event::Stopping => "Katabatic is stopping".to_string(),
        Event::BeganWaitingToReplaceItself { applied, .. } => format!(
            "Katabatic began waiting to be replaced by build {}",
            escape(applied)
        ),
        Event::ReplacementCancelled { applied, .. } => {
            format!("Replacement by build {} cancelled", escape(applied))
        }
        Event::ReplacementFailed { applied, why, .. } => format!(
            "Replacement by build {} failed: {}",
            escape(applied),
            escape(why)
        ),
        Event::Replaced { old, new, children } => format!(
            "Replaced build {} with {}; {children} Children handed over",
            escape(old),
            escape(new)
        ),
        Event::EventsLost { count, from, to } => format!(
            "{count} events were lost from history between {} and {}",
            escape(from),
            escape(to)
        ),
    }
}

/// A Project's own event as a row of its History: the time, the Project and the sentence the
/// Events page gives it. `None` for a line that is not an interpreted event.
pub(crate) fn project_event_row(event: &ProjectEvent, offset: Option<Offset>) -> Option<String> {
    let fields = shown_fields(&event.reading)?;
    let at = escape(&event.at);
    let time = if parse_rfc3339(&event.at).is_some() {
        let shown = local(&event.at, offset)[11..16].to_string();
        format!("<time datetime=\"{at}\" title=\"{at}\">{shown}</time>")
    } else {
        format!("<time title=\"{at}\">{at}</time>")
    };
    let name = fields.get("project").filter(|v| !v.is_null()).map(plain);
    // A Request names its Project as its target.
    let name = name.or_else(|| text(fields, "target").map(str::to_string))?;
    let slot = ledger::palette_slot(&name);
    Some(format!(
        "<li data-event data-colour=\"{slot}\"><div>{time} \
         <span><span data-colour=\"{slot}\"></span>{}</span> <span data-sentence>{}</span></div></li>\n",
        escape(&name),
        sentence(&event.reading, fields, false)
    ))
}

fn event_row(reading: &Reading, fields: &Fields, offset: Option<Offset>, query: &Query) -> String {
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
    let sentence = sentence(reading, fields, true);
    let tone = match reading {
        Reading::Known { event, .. } => match &**event {
            Event::ChildEnded {
                outcome,
                recover,
                reason,
                ..
            } => Some(history::tone_of(
                outcome.as_deref(),
                recover.as_deref(),
                reason.as_deref(),
            )),
            _ => None,
        },
        _ if text(fields, "event") == Some("child-ended") => {
            let word = |key: &str| fields.get(key).map(plain);
            let (outcome, recover, reason) = (word("outcome"), word("recover"), word("reason"));
            Some(history::tone_of(
                outcome.as_deref(),
                recover.as_deref(),
                reason.as_deref(),
            ))
        }
        _ => None,
    }
    .map_or_else(String::new, |tone| {
        format!(" data-tone=\"{}\"", tone.name())
    });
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

/// The fields of a line this Dashboard shows as an event, or else its text and why it is shown raw.
fn shown(reading: &Reading) -> Result<&Fields, (&str, &'static str)> {
    match reading {
        Reading::Known { fields, .. } | Reading::Unknown { fields, .. } => Ok(fields),
        Reading::NotBuiltFor { line } => Err((
            line,
            "Shown raw, not interpreted: it carries a marker this Dashboard was not built for.",
        )),
        Reading::NotJson { line } => Err((
            line,
            "Shown raw, not interpreted: it is not valid JSON (a write may have been cut short).",
        )),
    }
}

pub(crate) fn shown_fields(reading: &Reading) -> Option<&Fields> {
    shown(reading).ok()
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

fn line_html(reading: &Reading, offset: Option<Offset>, query: &Query, today: u64) -> Row {
    match shown(reading) {
        Ok(fields) => {
            let at = text(fields, "at");
            let day = at
                .and_then(parse_rfc3339)
                .map(|time| day_number(time, offset));
            Row::Event {
                html: event_row(reading, fields, offset, query),
                day,
                heading: heading(day, today, at.map(|at| local(at, offset)).as_deref()),
            }
        }
        Err((line, why)) => Row::Raw(raw_row(line, why)),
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
    let mut found = match recent(model, asked, before, size) {
        Ok(found) => found,
        Err(unavailable) => return unavailable.explanation(),
    };
    let filter = match known_filter(model, asked, &found, status_projects) {
        Ok(filter) => filter,
        Err(unavailable) => return unavailable.explanation(),
    };
    if filter != asked {
        found = match recent(model, filter, before, size) {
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
        .map(|Entry { day, reading, .. }| (day, line_html(&reading, offset, query, today)))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::PAGE_SIZE;
    use std::path::Path;

    fn fields(json: &str) -> Fields {
        serde_json::from_str(json).unwrap()
    }
    /// An event as the Writer writes its JSON, read the way the Read model reads it.
    fn typed(json: &str) -> Event {
        serde_json::from_str(json).unwrap_or_else(|error| panic!("{error}: {json}"))
    }

    fn said(json: &str) -> String {
        known_sentence(&typed(json), None)
    }

    #[test]
    fn an_unknown_kind_reads_as_its_name_and_why() {
        let event = fields(r#"{"event":"newer-thing","why":"it did a <b>thing</b>"}"#);
        assert_eq!(
            unknown_sentence(&event, None),
            "<span>newer-thing</span>: it did a &lt;b&gt;thing&lt;/b&gt;"
        );
        let bare = fields(r#"{"event":"newer-thing"}"#);
        assert_eq!(unknown_sentence(&bare, None), "<span>newer-thing</span>");
    }

    #[test]
    fn an_event_with_no_kind_reads_as_no_kind() {
        for event in [
            r#"{"child":7,"why":"w"}"#,
            r#"{"event":3,"child":7,"why":"w"}"#,
            r#"{"event":"","child":7,"why":"w"}"#,
        ] {
            assert_eq!(
                unknown_sentence(&fields(event), None),
                "<span>(no kind)</span> for Child 7: w",
                "{event}"
            );
        }
    }

    #[test]
    fn an_unknown_kind_names_its_child_and_issue() {
        let event = fields(r#"{"event":"newer-thing","child":7,"issue":212,"why":"w"}"#);
        assert_eq!(
            unknown_sentence(&event, Some("/child/p/7/t")),
            "<span>newer-thing</span> for Child <a href=\"/child/p/7/t\">7</a> (#212): w"
        );
        assert_eq!(
            unknown_sentence(&event, None),
            "<span>newer-thing</span> for Child 7 (#212): w"
        );
        let child = fields(r#"{"event":"newer-thing","child":7}"#);
        assert_eq!(
            unknown_sentence(&child, Some("/c")),
            "<span>newer-thing</span> for Child <a href=\"/c\">7</a>"
        );
        let issue = fields(r#"{"event":"newer-thing","issue":212,"why":"w"}"#);
        assert_eq!(
            unknown_sentence(&issue, None),
            "<span>newer-thing</span> for #212: w"
        );
    }

    #[test]
    fn a_known_kind_whose_fields_do_not_read_gets_the_fallback_sentence() {
        let json = r#"{"event":"child-started","child":7,"kind":"work"}"#;
        assert!(serde_json::from_str::<Event>(json).is_err());
        let reading = Reading::Unknown {
            fields: fields(json),
            line: json.into(),
        };
        assert_eq!(
            sentence(&reading, shown_fields(&reading).unwrap(), false),
            "<span>child-started</span> for Child 7"
        );
    }

    #[test]
    fn a_request_reads_as_a_sentence_with_who_made_it_and_why_it_was_refused() {
        assert_eq!(
            said(
                r#"{"event":"request-accepted","request":"r1","kind":"check-now","target":"demo","origin":{"via":"cli","user":"alice"}}"#
            ),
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
            ("not-backing-off", "Project is not Backing off"),
            ("no-such-child", "no running Child"),
            ("from-later", "from-later"),
        ] {
            let refused = typed(&format!(
                r#"{{"event":"request-refused","request":"r1","kind":"check-now","target":"demo","origin":{{"via":"cli","user":"alice"}},"reason":"{reason}"}}"#
            ));
            assert_eq!(
                known_sentence(&refused, None),
                format!(
                    "Request to check demo now refused, made by alice at the command line: {said}"
                )
            );
        }
        assert_eq!(
            said(r#"{"event":"request-refused","request":"r1","reason":"unreadable"}"#),
            "Request r1 refused: Request file could not be read"
        );
    }

    #[test]
    fn a_hold_and_its_end_with_a_cause_from_a_newer_build_read_as_that_cause() {
        assert_eq!(
            said(r#"{"event":"held","project":"demo","cause":"later","detail":1}"#),
            "Project Held: later"
        );
        assert_eq!(
            said(r#"{"event":"hold-ended","project":"demo","cause":"later"}"#),
            "Project hold ended: later"
        );
        assert_eq!(
            said(r#"{"event":"held","project":"demo","cause":"<i>"}"#),
            "Project Held: &lt;i&gt;"
        );
    }

    #[test]
    fn an_origin_from_a_newer_build_reads_as_who_it_names() {
        assert_eq!(
            said(
                r#"{"event":"paused","project":"demo","made":"2026-01-02T03:00:00Z","origin":{"via":"pigeon"},"ends":"2026-01-02T05:00:00Z"}"#
            ),
            "Project paused until 2026-01-02T05:00:00Z, made by pigeon"
        );
        assert_eq!(
            said(
                r#"{"event":"request-accepted","request":"r1","kind":"check-now","target":"demo","origin":{"via":"pigeon"}}"#
            ),
            "Request to check demo now accepted, made by pigeon"
        );
        assert_eq!(
            said(
                r#"{"event":"request-accepted","request":"r1","kind":"check-now","target":"demo","origin":{"via":"smoke","user":"alice"}}"#
            ),
            "Request to check demo now accepted, made by smoke"
        );
    }

    #[test]
    fn an_origin_from_a_newer_build_that_names_no_one_reads_as_unknown_on_a_request_only() {
        assert_eq!(
            said(
                r#"{"event":"request-accepted","request":"r1","kind":"check-now","target":"demo","origin":{"by":"x"}}"#
            ),
            "Request to check demo now accepted, made by an unknown origin"
        );
        assert_eq!(
            said(
                r#"{"event":"paused","project":"demo","made":"2026-01-02T03:00:00Z","origin":{"by":"x"},"ends":"2026-01-02T05:00:00Z"}"#
            ),
            "Project paused until 2026-01-02T05:00:00Z"
        );
    }

    #[test]
    fn a_request_kind_from_a_newer_build_reads_as_its_word() {
        assert_eq!(
            said(
                r#"{"event":"request-accepted","request":"r1","kind":"a-kind-from-later","target":"demo","origin":{"via":"dashboard"}}"#
            ),
            "Request a-kind-from-later for demo accepted, made on the Dashboard"
        );
        assert_eq!(
            said(
                r#"{"event":"request-refused","request":"r1","kind":"<i>","origin":{"via":"dashboard"},"reason":"stale"}"#
            ),
            "Request &lt;i&gt; for unknown refused, made on the Dashboard: Request is too old"
        );
    }

    #[test]
    fn a_cli_request_with_no_user_says_the_command_line() {
        assert_eq!(
            said(
                r#"{"event":"request-accepted","request":"r1","kind":"check-now","target":"demo","origin":{"via":"cli","user":""}}"#
            ),
            "Request to check demo now accepted, made by the command line"
        );
    }

    #[test]
    fn a_request_made_from_the_dashboard_says_so() {
        assert_eq!(
            said(
                r#"{"event":"request-accepted","request":"r1","kind":"check-now","target":"demo","origin":{"via":"dashboard"}}"#
            ),
            "Request to check demo now accepted, made on the Dashboard"
        );
    }

    #[test]
    fn a_try_again_request_and_its_outcome_read_as_sentences() {
        assert_eq!(
            said(
                r#"{"event":"request-accepted","request":"r1","kind":"try-again","target":"demo","origin":{"via":"cli","user":"alice"}}"#
            ),
            "Request to try demo again accepted, made by alice at the command line"
        );
        assert_eq!(
            said(
                r#"{"event":"request-refused","request":"r1","kind":"try-again","target":"demo","origin":{"via":"cli","user":"alice"},"reason":"not-backing-off"}"#
            ),
            "Request to try demo again refused, made by alice at the command line: Project is not Backing off"
        );
        assert_eq!(
            said(r#"{"event":"trial-brought-forward","project":"demo","request":"r1"}"#),
            "Backing-off wait ended early at a Request, so the Trial Child may start now"
        );
    }

    #[test]
    fn an_abort_request_reads_as_a_sentence_naming_the_child() {
        assert_eq!(
            said(
                r#"{"event":"request-refused","request":"r1","kind":"abort","target":"c-1","origin":{"via":"cli","user":"alice"},"reason":"no-such-child"}"#
            ),
            "Request to abort Child c-1 refused, made by alice at the command line: no running Child"
        );
    }

    #[test]
    fn a_pause_made_on_the_dashboard_says_so_as_a_request_does() {
        assert_eq!(
            said(
                r#"{"event":"paused","project":"demo","origin":{"via":"dashboard"},"ends":"2026-01-02T05:00:00Z"}"#
            ),
            "Project paused until 2026-01-02T05:00:00Z, made on the Dashboard"
        );
    }

    #[test]
    fn a_pause_its_resume_and_its_expiry_read_as_sentences() {
        assert_eq!(
            said(
                r#"{"event":"paused","project":"demo","made":"2026-01-02T03:00:00Z","origin":{"via":"cli","user":"alice"},"ends":"2026-01-02T05:00:00Z"}"#
            ),
            "Project paused until 2026-01-02T05:00:00Z, made by alice at the command line"
        );
        assert_eq!(
            said(r#"{"event":"paused","project":"demo","ends":"2026-01-02T05:00:00Z"}"#),
            "Project paused until 2026-01-02T05:00:00Z"
        );
        assert_eq!(
            said(r#"{"event":"resumed","project":"demo"}"#),
            "Project resumed before its pause ended"
        );
        assert_eq!(
            said(r#"{"event":"pause-expired","project":"demo","ends":"2026-01-02T05:00:00Z"}"#),
            "Project's pause ended at 2026-01-02T05:00:00Z"
        );
    }

    /// One line the Writer writes for every kind of [`Event`], with `@` standing for a string
    /// that a sentence must escape.
    const EVERY_KIND: &[&str] = &[
        r#"{"event":"child-started","project":"@","slot":1,"child":1,"childId":"@","kind":"@","childLog":"@","pin":"@","spindriftVersion":"@","configurationRevision":"@","modelAccount":"@"}"#,
        r#"{"event":"child-adopted","project":"@","slot":1,"child":1,"childId":"@","kind":"@","childLog":"@","pin":"@","spindriftVersion":"@","issue":"@","startedAt":"@"}"#,
        r#"{"event":"leftover-child-gone","project":"@","slot":1,"child":1,"childId":"@","childLog":"@","issue":"@"}"#,
        r#"{"event":"leftover-child-asked-to-stop","project":"@","slot":1,"child":1,"childId":"@","childLog":"@","issue":"@"}"#,
        r#"{"event":"leftover-child-ended","project":"@","slot":1,"child":1,"childId":"@","childLog":"@","issue":"@"}"#,
        r#"{"event":"child-not-started","project":"@","slot":1,"child":1,"childId":"@","kind":"@","why":"@","error":"@"}"#,
        r#"{"event":"child-claimed","project":"@","slot":1,"child":1,"childId":"@","issue":"@","recordId":"@"}"#,
        r#"{"event":"box-started","project":"@","slot":1,"child":1,"childId":"@","issue":"@","phase":"@","passLog":"@"}"#,
        r#"{"event":"waiting-out-a-limit","project":"@","slot":1,"child":1,"childId":"@","issue":"@","reset":"@"}"#,
        r#"{"event":"waiting-out-a-limit-ended","project":"@","slot":1,"child":1,"childId":"@","issue":"@","reset":"@"}"#,
        r#"{"event":"recover-outcome","project":"@","issue":"@","outcome":"@"}"#,
        r#"{"event":"child-ended","project":"@","slot":1,"child":1,"childId":"@","issue":"@","exit":"@","code":3,"reason":"@","outcome":"@","recover":"@","note":"@","why":"@","settleReason":"@","prUrl":"@","childLog":"@","passLogs":["@"],"stoppedOnRequest":false}"#,
        r#"{"event":"child-ended","project":"@","slot":1,"child":1,"exit":"@","reason":"@","prUrl":"javascript:@","childLog":"@","passLogs":[],"stoppedOnRequest":false}"#,
        r#"{"event":"report-line-undecodable","project":"@","slot":1,"child":1,"childId":"@","line":"@"}"#,
        r#"{"event":"turn-expired","project":"@","slot":1,"child":1,"childId":"@"}"#,
        r#"{"event":"held","project":"@","cause":"credentials","need":[["@","@"],["@"]],"files":[{"path":"@","problem":"@"}]}"#,
        r#"{"event":"held","project":"@","cause":"foreign-claim","issues":[{"kind":"@","issue":"@"}],"history":"@","stampedAt":"@"}"#,
        r#"{"event":"held","project":"@","cause":"box"}"#,
        r#"{"event":"held","project":"@","cause":"runtime","reason":"@"}"#,
        r#"{"event":"held","project":"@","cause":"model-account"}"#,
        r#"{"event":"hold-ended","project":"@","cause":"credentials"}"#,
        r#"{"event":"hold-ended","project":"@","cause":"foreign-claim","issues":[{"kind":"@","issue":"@"}]}"#,
        r#"{"event":"hold-ended","project":"@","cause":"runtime","reason":"@"}"#,
        r#"{"event":"hold-ended","project":"@","cause":"box","output":"@"}"#,
        r#"{"event":"box-built","project":"@","result":"@","output":"@","seconds":1}"#,
        r#"{"event":"foreign-claims-changed","project":"@","issues":[{"kind":"@","issue":"@"}]}"#,
        r#"{"event":"external-blockers-changed","project":"@","issues":[{"issue":"@","blocker":"@","project":"@","state":"@","error":"@"}]}"#,
        r#"{"event":"pool-resized","from":1,"to":2}"#,
        r#"{"event":"model-account-limited","account":"@"}"#,
        r#"{"event":"model-account-released","account":"@"}"#,
        r#"{"event":"project-asleep","project":"@"}"#,
        r#"{"event":"project-awake","project":"@"}"#,
        r#"{"event":"backing-off","project":"@"}"#,
        r#"{"event":"backing-off-ended","project":"@"}"#,
        r#"{"event":"demand-changed","project":"@","research":1,"work":2,"recover":3}"#,
        r#"{"event":"probe-failed","project":"@","cause":"@","class":"@","message":"@","output":"@"}"#,
        r#"{"event":"probe-rate-limited","project":"@","reset":"@","output":"@"}"#,
        r#"{"event":"probe-recovered","project":"@"}"#,
        r#"{"event":"sweep-failed","project":"@","output":"@"}"#,
        r#"{"event":"sweep-recovered","project":"@"}"#,
        r#"{"event":"late-merge-recorded","project":"@","issue":"@"}"#,
        r#"{"event":"pr-merged","project":"@","slot":1,"child":1,"childId":"@","issue":"@","prUrl":"@","late":false}"#,
        r#"{"event":"pr-merged","project":"@","issue":"@","prUrl":"@","late":true}"#,
        r#"{"event":"request-accepted","request":"@","kind":"check-now","target":"@","origin":{"via":"cli","user":"@"}}"#,
        r#"{"event":"request-accepted","request":"@","kind":"abort","target":"@","origin":{"via":"dashboard"}}"#,
        r#"{"event":"request-refused","request":"@","kind":"try-again","target":"@","origin":{"via":"cli","user":"@"},"reason":"stale"}"#,
        r#"{"event":"request-refused","request":"@","reason":"unreadable"}"#,
        r#"{"event":"trial-brought-forward","project":"@","request":"@"}"#,
        r#"{"event":"paused","project":"@","made":"@","origin":{"via":"cli","user":"@"},"ends":"@"}"#,
        r#"{"event":"resumed","project":"@"}"#,
        r#"{"event":"pause-expired","project":"@","ends":"@"}"#,
        r#"{"event":"stopping"}"#,
        r#"{"event":"began-waiting-to-replace-itself","running":"@","applied":"@"}"#,
        r#"{"event":"replacement-cancelled","running":"@","applied":"@"}"#,
        r#"{"event":"replacement-failed","running":"@","applied":"@","why":"@"}"#,
        r#"{"event":"replaced","old":"@","new":"@","children":1}"#,
        r#"{"event":"events-lost","count":1,"from":"@","to":"@"}"#,
    ];

    /// Lines in the words a newer build writes where this one has a closed list, with `@` standing
    /// for a string that a sentence must escape.
    const FROM_LATER: &[&str] = &[
        r#"{"event":"held","project":"@","cause":"@"}"#,
        r#"{"event":"hold-ended","project":"@","cause":"@"}"#,
        r#"{"event":"paused","project":"@","made":"@","origin":{"via":"@","user":"@"},"ends":"@"}"#,
        r#"{"event":"request-accepted","request":"@","kind":"@","target":"@","origin":{"via":"@","user":"@"}}"#,
        r#"{"event":"request-refused","request":"@","kind":"@","target":"@","origin":{"via":"@"},"reason":"@"}"#,
    ];

    #[test]
    fn every_event_written_above_reads_as_its_own_kind_and_every_kind_is_covered() {
        let mut covered = BTreeSet::new();
        for json in EVERY_KIND {
            let line = json.replace('@', "x");
            covered.insert(fields(&line)["event"].as_str().unwrap().to_string());
            typed(&line);
        }
        let all: BTreeSet<String> = katabatic::events::kinds()
            .iter()
            .map(|kind| kind.to_string())
            .collect();
        assert_eq!(covered, all);
    }

    #[test]
    fn values_in_sentences_are_escaped() {
        let hostile = r#"<i>\"&'"#;
        for json in EVERY_KIND.iter().chain(FROM_LATER) {
            let event = typed(&json.replace('@', hostile));
            let shown = known_sentence(&event, Some("/child/<i>"));
            assert!(!shown.contains("<i>"), "{json}: {shown}");
            let unlinked = shown.replace("href=\"/child/&lt;i&gt;\"", "");
            assert!(!unlinked.contains('"'), "{json}: {shown}");
            // A link built from the event's own `childId` is escaped as well.
            let linked = sentence(
                &Reading::Known {
                    event: Box::new(event),
                    fields: fields(&json.replace('@', hostile)),
                },
                &fields("{}"),
                true,
            );
            assert!(!linked.contains("<i>"), "{json}: {linked}");
        }
        assert_eq!(
            known_sentence(
                &typed(
                    r#"{"event":"child-ended","project":"p","slot":1,"child":1,"issue":"<i>","exit":"exited","outcome":"<o>","note":"<n>","childLog":"l","passLogs":[],"stoppedOnRequest":false}"#
                ),
                Some("/child/a\"b")
            ),
            "Child <a href=\"/child/a&quot;b\">1</a> (#&lt;i&gt;) ended: &lt;o&gt; · &lt;n&gt;"
        );
    }

    #[test]
    fn values_in_an_unknown_kinds_sentence_are_escaped() {
        let hostile = r#"<i>\"&'"#;
        let json = serde_json::json!({
            "schema": 1,
            "event": hostile,
            "child": hostile,
            "issue": hostile,
            "childId": hostile,
            "why": hostile,
        })
        .to_string();
        let linked = sentence(
            &Reading::Unknown {
                fields: fields(&json),
                line: json.clone(),
            },
            &fields("{}"),
            true,
        );
        assert!(!linked.contains("<i>"), "{linked}");
        let shown = unknown_sentence(&fields(&json), Some("/child/<i>"));
        assert!(!shown.contains("<i>"), "{shown}");
        let unlinked = shown.replace("href=\"/child/&lt;i&gt;\"", "");
        assert!(!unlinked.contains('"'), "{shown}");
    }

    #[test]
    fn a_sentence_names_the_child_by_number_and_the_issue() {
        let event = |kind: &str| {
            typed(&match kind {
                "child-started" => r#"{"event":"child-started","project":"p","slot":2,"child":4,"kind":"work","childLog":"l","pin":"p","spindriftVersion":"v"}"#.to_string(),
                "child-adopted" => r#"{"event":"child-adopted","project":"p","slot":2,"child":4,"childId":"c","kind":"work","childLog":"l","pin":"p","spindriftVersion":"v","issue":"212"}"#.to_string(),
                "child-not-started" => r#"{"event":"child-not-started","project":"p","slot":2,"child":4,"kind":"work","why":"held"}"#.to_string(),
                "child-claimed" | "box-started" | "waiting-out-a-limit" | "waiting-out-a-limit-ended" => {
                    format!(r#"{{"event":"{kind}","project":"p","slot":2,"child":4,"issue":"212"}}"#)
                }
                "child-ended" => r#"{"event":"child-ended","project":"p","slot":2,"child":4,"issue":"212","exit":"exited","outcome":"complete","childLog":"l","passLogs":[],"stoppedOnRequest":false}"#.to_string(),
                "report-line-undecodable" => r#"{"event":"report-line-undecodable","project":"p","slot":2,"child":4,"line":"x"}"#.to_string(),
                "turn-expired" => r#"{"event":"turn-expired","project":"p","slot":2,"child":4}"#.to_string(),
                "recover-outcome" => r#"{"event":"recover-outcome","project":"p","issue":"212","outcome":"released"}"#.to_string(),
                "pr-merged" => r#"{"event":"pr-merged","project":"p","slot":2,"child":4,"issue":"212","late":false}"#.to_string(),
                leftover => format!(r#"{{"event":"{leftover}","project":"p","slot":2,"child":4,"issue":"212"}}"#),
            })
        };
        let named = [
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
        ];
        for kind in named {
            assert!(
                known_sentence(&event(kind), None).contains("Child 4"),
                "{kind} does not name its Child"
            );
            assert!(
                known_sentence(&event(kind), Some("/child/x"))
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
                known_sentence(&event(kind), None).contains("#212"),
                "{kind} does not name its issue"
            );
        }
        assert_eq!(
            known_sentence(&event("child-ended"), None),
            "Child 4 (#212) ended: complete"
        );
        assert_eq!(
            known_sentence(&event("child-started"), None),
            "Child 4 started as a work Child"
        );
    }

    #[test]
    fn a_child_is_linked_from_its_own_child_id_when_that_is_plain() {
        let started = |child_id: &str| {
            typed(&format!(
                r#"{{"event":"child-started","project":"p","slot":1,"child":4,"childId":"{child_id}","kind":"work","childLog":"l","pin":"p","spindriftVersion":"v"}}"#
            ))
        };
        assert_eq!(
            event_child_href(&started("c-1")).as_deref(),
            Some("/child/c-1")
        );
        assert_eq!(event_child_href(&started("a b")), None);
        assert_eq!(event_child_href(&started("")), None);
        let not_started = typed(
            r#"{"event":"child-not-started","project":"p","slot":1,"child":4,"childId":"c-1","kind":"work","why":"held"}"#,
        );
        assert_eq!(event_child_href(&not_started), None);
    }

    #[test]
    fn an_ended_child_reads_its_outcome_then_what_went_wrong() {
        let ended = |extra: &str| {
            said(&format!(
                r#"{{"event":"child-ended","project":"p","slot":1,"child":4,"exit":"exited","childLog":"l","passLogs":[],"stoppedOnRequest":false{extra}}}"#
            ))
        };
        assert_eq!(
            ended(
                r#","issue":"212","code":2,"recover":"released","note":"budget","why":"no pull request""#
            ),
            "Child 4 (#212) ended: exited (exit 2) · released · budget · no pull request"
        );
        assert_eq!(ended(r#","code":0"#), "Child 4 ended: exited");
        assert_eq!(
            ended(r#","reason":"nothing-to-do""#),
            "Child 4 ended: nothing-to-do"
        );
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
