//! The read model: the one place Katabatic's readers, such as the Dashboard, open the Events
//! database. It reads only `events_v1` and `children_v2`, and writes nothing under the State root.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;
use std::sync::LazyLock;
use std::time::{Duration, UNIX_EPOCH};

use crate::child;
use crate::events::{Event, Open, SCHEMA, kind, parse_rfc3339, rfc3339};
use crate::events_database::FILE_NAME;
use crate::requests::{Kind, Refusal};
use crate::schedule;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::Deserialize as _;
use serde_json::Value;

/// The most Children History reads in one render, whatever `through` names: `size` caps a page,
/// not the depth a reader has scrolled to.
pub const MAX_HISTORY_DEPTH: usize = 1000;

/// The most rows the Events feed reads in one render, whatever `through` names.
pub const MAX_FEED_DEPTH: usize = 1000;

/// Why there is no read model to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unavailable {
    /// No Events database in the State root.
    Missing,
    /// There is a file that could not be opened.
    Unopenable(String),
    /// Opened, but a read failed.
    Unreadable(String),
    /// Opened, but without the published `_v1` views: not set up yet, or from a build without them.
    NoViews,
}

/// A busy Slot and the Child the status file says it holds, as plain values.
#[derive(Debug, Clone, Copy)]
pub struct Holder<'a> {
    pub slot: u64,
    pub project: &'a str,
    pub child: u64,
    /// The Child is one an earlier Katabatic left, not one this run started.
    pub leftover: bool,
}

/// What `ReadModel::children_of_slots` found.
#[derive(Default)]
pub struct SlotChildren {
    /// Each Slot's Child, those started by this run first and then the leftovers.
    pub children: Vec<(u64, Child)>,
    /// Why the first lookup that failed could not be answered, if any did.
    pub unavailable: Option<Unavailable>,
}

/// What Katabatic has answered a Request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestAnswer {
    /// No answer has been written.
    Pending,
    Answered {
        /// The time of the answering event, as the Events database holds it.
        at: String,
        /// The Request's kind and target as the answer names them. A refusal of an unreadable
        /// Request names neither.
        kind: Option<Kind>,
        target: Option<String>,
        outcome: Outcome,
    },
}

/// Every Request kind: what `project_kinds_sql` chooses the Project-naming ones from.
const KINDS: [Kind; 3] = [Kind::CheckNow, Kind::TryAgain, Kind::Abort];

/// Whether a Request of `kind` names a Project as its target: a check-now or try-again does, and
/// an abort's target is a Child. The one place this rule is written; the `match` is exhaustive so
/// a new kind must decide.
pub fn names_project(kind: Kind) -> bool {
    match kind {
        Kind::CheckNow | Kind::TryAgain => true,
        Kind::Abort => false,
    }
}

/// The Project a Request of `kind` aimed at `target` belongs to, if any.
pub fn request_project(kind: Kind, target: &str) -> Option<&str> {
    names_project(kind).then_some(target)
}

/// The words of the kinds that belong to a Project, as an SQL list, so a query keeps the rows the
/// rule keeps.
fn project_kinds_sql() -> String {
    KINDS
        .into_iter()
        .filter(|kind| names_project(*kind))
        .filter_map(|kind| serde_json::to_value(kind).ok())
        .filter_map(|word| word.as_str().map(|word| format!("'{word}'")))
        .collect::<Vec<_>>()
        .join(", ")
}

impl RequestAnswer {
    /// The Project the answered Request belongs to; none when pending, when the answer names no
    /// kind or target, or for a kind that names no Project.
    pub fn project(&self) -> Option<&str> {
        match self {
            RequestAnswer::Answered {
                kind: Some(kind),
                target: Some(target),
                ..
            } => request_project(*kind, target),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Accepted,
    Refused(Reason),
}

/// Why a Request was refused, as the event gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    Known(Refusal),
    /// A reason this build does not know, as written; none when the event gives none.
    Unknown(Option<String>),
}

impl Reason {
    /// The reason an event's `reason` field gives, as written.
    pub fn of(text: Option<&str>) -> Self {
        let Some(text) = text else {
            return Reason::Unknown(None);
        };
        serde_json::from_value(serde_json::Value::String(text.to_string()))
            .map_or_else(|_| Reason::Unknown(Some(text.to_string())), Reason::Known)
    }
}

/// The answer an event line carries. A line that is not an object is read as a refusal without a
/// reason, so an answer is never lost to a line this build cannot read. A field it cannot read,
/// such as a `kind` it has no word for, is lost alone.
fn answered(at: String, line: &str) -> RequestAnswer {
    let fields: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(line).unwrap_or_default();
    let text = |name: &str| fields.get(name).and_then(|value| value.as_str());
    let outcome = if text("event") == Some("request-accepted") {
        Outcome::Accepted
    } else {
        Outcome::Refused(Reason::of(text("reason")))
    };
    RequestAnswer::Answered {
        at,
        kind: fields
            .get("kind")
            .and_then(|kind| serde_json::from_value(kind.clone()).ok()),
        target: text("target").map(str::to_string),
        outcome,
    }
}

/// A Child as the read model reads it from the Events database.
#[derive(Default)]
pub struct Child {
    /// The identity the Events database keys it by.
    pub id: Option<String>,
    pub project: String,
    pub number: u64,
    /// The `at` of its `child-started`.
    pub started: Option<String>,
    pub kind: Option<Open<schedule::Kind>>,
    /// The Security source of a security Child; none for every other kind.
    pub source: Option<String>,
    pub slot: Option<String>,
    pub ended: bool,
    /// The `at` of the first event that ended it. For a `leftover-child-gone` or
    /// `leftover-child-ended` that is when the next run noticed the Child had gone,
    /// not when it ended.
    pub ended_at: Option<String>,
    pub outcome: Option<Open<child::Outcome>>,
    pub recover: Option<Open<child::RecoverOutcome>>,
    pub reason: Option<Open<child::Reason>>,
    pub note: Option<String>,
    /// The `why` of its `child-ended`: the settled record's note text.
    pub why: Option<String>,
    /// The `settleReason` of its `child-ended`, when it carried one.
    pub settle_reason: Option<String>,
    pub issue: Option<String>,
    pub pr_url: Option<String>,
    /// A late `pr-merged` for its Project and issue came after it ended. Only the read model sets it.
    pub merged_later: bool,
    pub child_log: Option<String>,
    /// The `at` of the newest event of this Child that names the Child log.
    pub child_log_at: Option<String>,
    pub pass_logs: Vec<String>,
    /// The `phase` of its newest `box-started`; none when that event carried none. The read model
    /// sets it only for the Child a Running or Slot card shows.
    pub phase: Option<String>,
    /// Its newest of `image-build-started`, `image-build-finished` and `box-started` is the start,
    /// so a build after the Child claimed counts. Set like `phase`.
    pub building: bool,
    /// Set while the Child is waiting on CI. Set like `phase`, and by `child` for a Child that has
    /// not ended.
    pub ci_wait: Option<CiWait>,
}

/// What a Child waiting on CI is waiting for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiWait {
    pub pr_url: String,
    /// The CI run, once the forge has registered one; none when its newest report named none.
    pub run_url: Option<String>,
}

/// How an ended Child went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildResult {
    Succeeded,
    FoundNothing,
    Failed,
}

impl ChildResult {
    /// Success is a completed Child or a landed recovery. The reasons the program gives when it
    /// found nothing to run mean it found nothing; anything else, including no word at all and a
    /// word this build has no case for, is a failure.
    pub fn of(
        outcome: Option<&Open<child::Outcome>>,
        recover: Option<&Open<child::RecoverOutcome>>,
        reason: Option<&Open<child::Reason>>,
    ) -> Self {
        if outcome == Some(&Open::Known(child::Outcome::Complete))
            || recover == Some(&Open::Known(child::RecoverOutcome::Landed))
        {
            ChildResult::Succeeded
        } else if matches!(
            reason,
            Some(Open::Known(
                child::Reason::NothingToDo
                    | child::Reason::NoneDispatchable
                    | child::Reason::NothingClaimed
            ))
        ) {
            ChildResult::FoundNothing
        } else {
            ChildResult::Failed
        }
    }

    /// The same rule over the three words of one `child-ended` as written, for a row that is
    /// not a whole Child.
    pub fn of_words(outcome: Option<&str>, recover: Option<&str>, reason: Option<&str>) -> Self {
        let word = |word: Option<&str>| word.map(str::to_string);
        Self::of(
            open_word(word(outcome)).as_ref(),
            open_word(word(recover)).as_ref(),
            open_word(word(reason)).as_ref(),
        )
    }
}

impl Child {
    pub fn result(&self) -> ChildResult {
        ChildResult::of(
            self.outcome.as_ref(),
            self.recover.as_ref(),
            self.reason.as_ref(),
        )
    }
}

/// What History is narrowed to: one Project, failed Children only, or both.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HistoryFilter<'a> {
    pub project: Option<&'a str>,
    pub failures_only: bool,
}

impl HistoryFilter<'_> {
    pub fn keeps(&self, child: &Child) -> bool {
        self.project.is_none_or(|project| child.project == project)
            && (!self.failures_only || child.result() == ChildResult::Failed)
    }
}

/// One Events line as the read model read it, once.
pub enum Reading {
    /// This build's own event. `fields` are every field the line carries, as written, including
    /// ones this build does not name.
    Known {
        event: Box<Event>,
        fields: serde_json::Map<String, Value>,
    },
    /// This build's schema marker, but a kind this build does not know, or fields or an `at` that
    /// do not read; the line as written.
    Unknown {
        fields: serde_json::Map<String, Value>,
        line: String,
    },
    /// A schema marker other than this build's, or JSON that is not an object.
    NotBuiltFor { line: String },
    /// Not JSON; a write may have been cut short.
    NotJson { line: String },
}

impl Reading {
    /// Reads `line`, parsing it once.
    fn of(line: String) -> Reading {
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            return Reading::NotJson { line };
        };
        let Value::Object(fields) = value else {
            return Reading::NotBuiltFor { line };
        };
        if fields.get("schema").and_then(Value::as_u64) != Some(SCHEMA) {
            return Reading::NotBuiltFor { line };
        }
        // The line's own `id` and `at` are not read here: the database row gives the id, and a
        // row shows `at` as written, so a line is Known by its event alone.
        match Event::deserialize(&fields) {
            Ok(event) => Reading::Known {
                event: Box::new(event),
                fields,
            },
            Err(_) => Reading::Unknown { fields, line },
        }
    }
}

/// A Project's own event for its History, or a Child's own for its page, as the read model reads
/// it: its time and its reading.
pub struct ProjectEvent {
    /// The identity the Events database keys the line by.
    pub id: String,
    pub at: String,
    pub reading: Reading,
}

/// The Children that have ended, newest first, with the Projects of every ended Child; the read
/// model builds it.
pub struct History {
    pub children: Vec<Child>,
    /// A Project's own Requests and pauses, newest first, within the span of the Children shown.
    /// Empty unless History is narrowed to one Project and not to failures only.
    pub events: Vec<ProjectEvent>,
    /// The end of the Child `before` named, when History shows it: this page ends there.
    pub cursor_ended: Option<String>,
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

/// An `at` as Unix seconds; none unless it is exactly `YYYY-MM-DDTHH:MM:SSZ`.
pub fn unix_seconds(at: &str) -> Option<i64> {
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

/// What the Ledger's Usage is worked out from.
pub struct Spans {
    /// Each Child's Project, start and end in Unix seconds; the end is `None` while it runs.
    pub children: Vec<(String, i64, Option<i64>)>,
    /// The earliest `at` of any event.
    pub oldest: Option<i64>,
}

pub struct ReadModel {
    db: Connection,
}

/// Opens the Events database of `state_root` for reading.
///
/// Opening a WAL database read-only creates `-wal` and `-shm` when no writer holds them, which
/// would write under the State root. So with no `-wal` there is no live writer, and the file is
/// opened `immutable`, which touches nothing. With one, the open is `readonly_shm`: it reads the
/// writer's committed rows, WAL included, through the writer's `-shm` without writing it (a plain
/// read-only open updates the read marks in it). A `-wal` with no `-shm` (a crash) fails to open
/// and is reported unavailable rather than creating one.
///
/// A writer starting between the `-wal` check and the read can still change an `immutable` file
/// under it; that window is not closed.
pub fn open(state_root: &Path) -> Result<ReadModel, Unavailable> {
    let path = state_root.join(FILE_NAME);
    if !path.exists() {
        return Err(Unavailable::Missing);
    }
    let mut wal = path.clone().into_os_string();
    wal.push("-wal");
    let flags = if Path::new(&wal).exists() {
        "&readonly_shm=1"
    } else {
        "&immutable=1"
    };
    let uri = format!(
        "file:{}?mode=ro{flags}",
        percent_encode(path.as_os_str().as_bytes())
    );
    let db = Connection::open_with_flags(
        &uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    // rusqlite appends the opened URI to a CannotOpen error; name the file instead.
    .map_err(|e| {
        Unavailable::Unopenable(e.to_string().replace(&uri, &path.display().to_string()))
    })?;
    let views: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master
             WHERE type = 'view' AND name IN ('events_v1', 'children_v2')",
            [],
            |row| row.get(0),
        )
        .map_err(|e| Unavailable::Unopenable(e.to_string()))?;
    if views == 2 {
        Ok(ReadModel { db })
    } else {
        Err(Unavailable::NoViews)
    }
}

/// `bytes` as a URI path: everything but unreserved characters and `/` as `%XX`.
fn percent_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &byte in bytes {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// A piece of SQL that names kinds, built once from the `Event` type so it cannot drift from it.
struct Sql(LazyLock<String>);

impl std::fmt::Display for Sql {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// `e.kind` is one of the two leftover events that end a Child.
static GONE: Sql = Sql(LazyLock::new(|| {
    format!(
        "e.kind IN ('{}', '{}')",
        kind!(LeftoverChildGone),
        kind!(LeftoverChildEnded)
    )
}));

/// The first `leftover-child-gone` or `leftover-child-ended` of the Child `c`, if any.
static GONE_AT: Sql = Sql(LazyLock::new(|| {
    format!(
        "(SELECT min(e.at) FROM events_v1 e WHERE e.child_id = c.id
                         AND {GONE})"
    )
}));

/// Whether the Child `c` was asked to stop by a leftover event.
static ASKED: Sql = Sql(LazyLock::new(|| {
    format!(
        "EXISTS (SELECT 1 FROM events_v1 e WHERE e.child_id = c.id
                              AND e.kind = '{}')",
        kind!(LeftoverChildAskedToStop)
    )
}));

/// `kind IN` the two events that answer a Request.
static ANSWERED: Sql = Sql(LazyLock::new(|| {
    format!(
        "kind IN ('{}', '{}')",
        kind!(RequestAccepted),
        kind!(RequestRefused)
    )
}));

/// The state of a Child `c`, reconciled as `reconciled_columns` says.
fn reconciled_state() -> String {
    format!(
        "CASE WHEN c.ended_by = 'leftover' AND {GONE_AT} IS NULL AND {ASKED}
              THEN 'running' ELSE c.state END"
    )
}

/// The end of a Child `c`, reconciled as `reconciled_columns` says.
fn reconciled_end() -> String {
    format!(
        "CASE WHEN coalesce(c.ended_by, '') <> 'leftover' THEN c.ended_at
              ELSE coalesce({GONE_AT}, CASE WHEN {ASKED} THEN NULL ELSE c.ended_at END)
         END"
    )
}

/// Every column `child_of` reads, in its order, of a Child `c` of `children_v2` as `reconciled`,
/// with what `children_v2` alone cannot say:
///
/// - The writer closes a row on any leftover event, an ask to stop included; but the Child may
///   still be running after that ask, so only `leftover-child-gone` and `leftover-child-ended`
///   end it, at the first of them. With neither the row reads as running again. Old events are
///   removed apart from the row, so with no leftover event left the row stands.
/// - `settle_reason` is the `settleReason` of the newest `child-ended`; no column holds it.
///
/// Each of these is read per row by `events_child_id`, and only for a row that needs it, so the
/// work follows the rows a query returns and not the events there are.
fn reconciled_columns() -> String {
    let (state, ended_at) = (reconciled_state(), reconciled_end());
    let child_ended = kind!(ChildEnded);
    format!(
        "c.id, c.number, c.project, c.kind, c.slot, {state}, c.started_at, {ended_at},
         c.outcome, c.reason, c.note, c.why, c.recover,
         -- The record can be written before `child-claimed` is, or without it ever being.
         CASE WHEN c.ended_by = 'leftover' AND c.issue IS NULL AND {GONE_AT} IS NOT NULL
              THEN (SELECT CAST(json_extract(e.event, '$.issue') AS TEXT) FROM events_v1 e
                    WHERE e.child_id = c.id
                      AND {GONE}
                      AND json_extract(e.event, '$.issue') IS NOT NULL
                    ORDER BY e.at LIMIT 1)
              ELSE c.issue END,
         c.pr_url, c.child_log, c.pass_logs, c.pr_merged_at,
         (SELECT json_extract(e.event, '$.settleReason') FROM events_v1 e
          WHERE e.child_id = c.id AND e.kind = '{child_ended}' ORDER BY e.at DESC LIMIT 1),
         c.source"
    )
}

/// What makes a Child `c` an ended one for History, as `reconciled_columns` reads it: it started,
/// it ended at some time, it has a number and a Project, and a leftover ask to stop alone has not
/// closed it.
fn ended_child() -> String {
    format!(
        "c.state = 'ended' AND c.started_at IS NOT NULL AND c.ended_at IS NOT NULL
         AND c.number IS NOT NULL AND c.project IS NOT NULL
         AND (coalesce(c.ended_by, '') <> 'leftover' OR {GONE_AT} IS NOT NULL OR NOT {ASKED})"
    )
}

/// A column's word as the case this build has for it, or as written when it has none.
fn open_word<T: serde::de::DeserializeOwned>(word: Option<String>) -> Option<Open<T>> {
    word.and_then(|word| serde_json::from_value(Value::String(word)).ok())
}

/// A row of `reconciled_columns` as a Child.
fn child_of(row: &rusqlite::Row) -> rusqlite::Result<Child> {
    let text = |column: usize| row.get::<_, Option<String>>(column);
    let pass_logs: Vec<String> = text(16)?
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default();
    let ended = row.get::<_, String>(5)? == "ended";
    let ended_at = text(7)?;
    // A late `pr-merged` names no Child, so the writer files it on a row; it is late for this
    // Child when it came at or after the end. Whole-second times: a merge in the second its
    // Child ended still counts. A Child whose time is not a timestamp cannot be placed before it.
    let merged_later = ended
        && text(17)?
            .as_deref()
            .and_then(parse_rfc3339)
            .zip(ended_at.as_deref().and_then(parse_rfc3339))
            .is_some_and(|(merged, ended)| ended <= merged);
    Ok(Child {
        id: text(0)?,
        number: row.get::<_, i64>(1)?.try_into().unwrap_or_default(),
        project: text(2)?.unwrap_or_default(),
        kind: open_word(text(3)?),
        slot: row.get::<_, Option<i64>>(4)?.map(|slot| slot.to_string()),
        ended,
        started: text(6)?,
        ended_at,
        outcome: open_word(text(8)?),
        reason: open_word(text(9)?),
        note: text(10)?,
        why: text(11)?,
        recover: open_word(text(12)?),
        issue: text(13)?,
        pr_url: text(14)?,
        child_log: text(15)?,
        pass_logs,
        settle_reason: text(18)?,
        source: text(19)?,
        merged_later,
        ..Child::default()
    })
}

fn child_sql() -> String {
    let columns = reconciled_columns();
    format!(
        "SELECT {columns} FROM children_v2 c
         WHERE c.id = ?1 AND c.started_at IS NOT NULL AND c.state <> 'not-started'
           AND c.number IS NOT NULL AND c.project IS NOT NULL"
    )
}

/// The ended Children no leftover event closed, newest ended first, ties by identity: the writer
/// files UTC RFC 3339 times, which sort as text. Their end is the row's own `ended_at`, so
/// `children_ended` is in this order, no sort is needed and a reader that stops early reads no
/// further.
///
/// With `after`, only those that come after the Child `?2` ended at `?1` in that order: the key
/// condition lets the index be entered at that key and not read from the top.
fn history_sql(after: bool) -> String {
    let (columns, ended) = (reconciled_columns(), ended_child());
    let seek = if after {
        "AND (c.ended_at < ?1 OR (c.ended_at = ?1 AND c.id > ?2))"
    } else {
        ""
    };
    format!(
        "SELECT {columns} FROM children_v2 c
         WHERE {ended} AND coalesce(c.ended_by, '') <> 'leftover' {seek}
         ORDER BY c.ended_at DESC, c.id ASC"
    )
}

/// The Child `?1` if History shows it: a row of `history_sql` or `history_leftovers_sql`.
fn history_cursor_sql() -> String {
    let (columns, ended) = (reconciled_columns(), ended_child());
    format!("SELECT {columns} FROM children_v2 c WHERE c.id = ?1 AND {ended}")
}

/// The ended Children a leftover event closed, in the order of `history_sql` by their reconciled
/// end, which can come well after the row's `ended_at` (a first ask to stop closes the row).
/// Read whole, by `children_leftover` (`state || ''` keeps the planner off `children_ended`,
/// whose rows are every ended Child); `history` merges the two. The set is read on every page and
/// refresh, with `GONE_AT` and `ASKED` run per row, so a page's cost holds at any depth only
/// while these stay few: they are Children left running across a driver restart, and the prune
/// removes them as it does any ended Child.
fn history_leftovers_sql() -> String {
    let (columns, end) = (reconciled_columns(), reconciled_end());
    format!(
        "SELECT {columns} FROM children_v2 c
         WHERE c.ended_by = 'leftover' AND c.state || '' = 'ended'
           AND c.started_at IS NOT NULL AND c.ended_at IS NOT NULL
           AND c.number IS NOT NULL AND c.project IS NOT NULL
           AND ({GONE_AT} IS NOT NULL OR NOT {ASKED})
         ORDER BY {end} DESC, c.id ASC"
    )
}

/// Whether `a` comes before `b` in History: ended later, or at the same time with the lesser id.
/// Both rows have an `ended_at` (both queries require it), so `None` never sorts a row away.
/// It is compared as text, which orders as time as in `history_sql`: a row's `ended_at` and a
/// leftover's reconciled end are both UTC RFC 3339.
fn precedes(a: &Child, b: &Child) -> bool {
    (&b.ended_at, &a.id) < (&a.ended_at, &b.id)
}

/// The Project of every ended Child, found by stepping from one Project to the next in
/// `children_project_number`, not by reading every Child.
fn projects_sql() -> String {
    let ended = ended_child();
    format!(
        "WITH RECURSIVE p(project) AS (
             SELECT (SELECT c.project FROM children_v2 c
                     WHERE c.project IS NOT NULL AND {ended} ORDER BY c.project LIMIT 1)
             UNION ALL
             SELECT (SELECT c.project FROM children_v2 c
                     WHERE c.project > p.project AND {ended} ORDER BY c.project LIMIT 1)
             FROM p WHERE p.project IS NOT NULL
         )
         SELECT project FROM p WHERE project IS NOT NULL"
    )
}

/// Running Children of a Project and number in a Slot, newest first.
fn running_sql() -> String {
    let columns = reconciled_columns();
    format!(
        "SELECT {columns} FROM children_v2 c
         WHERE c.project = ?1 AND c.number = ?2 AND c.slot = ?3 AND c.state = 'running'
         ORDER BY c.id DESC"
    )
}

/// The Children of a Project and number that read as running, newest first: a running row, or
/// one closed only by a leftover ask to stop, which `reconciled_columns` reads as running again.
///
/// The running rows are found by state and Project, whose rows are the few running ones, with
/// the number tested after (`+ 0` keeps the planner off `children_project_number`, whose rows
/// are every run's Child of that number). A closed one is found among the rows a leftover event
/// closed, by `children_leftover`, and read per row of it: cheap columns first, the events only
/// for a row `ended_by` leaves.
fn leftovers_sql() -> String {
    let columns = reconciled_columns();
    format!(
        "SELECT * FROM (
             SELECT {columns} FROM children_v2 c
             WHERE c.state = 'running' AND c.project = ?1 AND c.number + 0 = ?2
             UNION ALL
             SELECT {columns} FROM children_v2 c
             WHERE c.project = ?1 AND c.number = ?2 AND c.state = 'ended' AND c.ended_by = 'leftover'
               AND {GONE_AT} IS NULL AND {ASKED}
         ) ORDER BY 1 DESC"
    )
}

/// The Project, start, reconciled state and reconciled end of each Child that can touch the
/// window that begins at `?1`: one that reads as running, or one that reads as ended at or after
/// `?1`. Three ways to those, none of them a walk of every Child:
///
/// - the running rows, by `children_state_project`;
/// - the rows whose own `ended_at` is in the window, by `children_ended`;
/// - the rows a leftover event closed before the window, by `children_leftover`: the Child may
///   still read as running (only asked to stop), or its `leftover-child-gone` may fall in the
///   window though the row was closed earlier.
fn spans_sql() -> String {
    let (state, ended_at) = (reconciled_state(), reconciled_end());
    let select = format!(
        "SELECT c.project, c.started_at, {state}, {ended_at} FROM children_v2 c
         WHERE c.started_at IS NOT NULL AND c.project IS NOT NULL AND"
    );
    format!(
        "{select} c.state = 'running'
         UNION ALL
         {select} c.state = 'ended' AND c.ended_at >= ?1
         UNION ALL
         {select} c.ended_by = 'leftover' AND c.ended_at < ?1"
    )
}

const OLDEST_SQL: &str = "SELECT min(at) FROM events_v1";

/// The `phase` of a Child's newest `box-started`, if it carried one.
static PHASE_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT json_extract(event, '$.phase') FROM events_v1
         WHERE child_id = ?1 AND kind = '{}'
         ORDER BY at DESC, id DESC LIMIT 1",
        kind!(BoxStarted)
    )
});

/// Whether a Child's newest of `image-build-started`, `image-build-finished` and `box-started` is
/// the start: a Box that starts after the build ends it even when no finish came.
static BUILDING_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT kind = '{}' FROM events_v1
         WHERE child_id = ?1 AND kind IN ('{}', '{}', '{}')
         ORDER BY at DESC, id DESC LIMIT 1",
        kind!(ImageBuildStarted),
        kind!(ImageBuildStarted),
        kind!(ImageBuildFinished),
        kind!(BoxStarted)
    )
});

/// How many image build events a Child's page lists: more would only crowd the page.
const IMAGE_BUILDS_SHOWN: usize = 50;

/// A Child's own image build events, newest first and capped at `IMAGE_BUILDS_SHOWN`, so the cap
/// drops the oldest; `ReadModel::image_builds` turns them oldest first.
static IMAGE_BUILDS_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT at, event, id FROM events_v1
         WHERE child_id = ?1 AND kind IN ('{}', '{}')
         ORDER BY at DESC, id DESC LIMIT {IMAGE_BUILDS_SHOWN}",
        kind!(ImageBuildStarted),
        kind!(ImageBuildFinished)
    )
});

/// The newest `box-started` or `waiting-on-ci` of a Child, with that report's PR and run. The
/// Child is waiting on CI only when it is a `waiting-on-ci`: the next Box starting ends the wait.
static CI_WAIT_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT kind, json_extract(event, '$.prUrl'), json_extract(event, '$.runUrl')
         FROM events_v1
         WHERE child_id = ?1 AND kind IN ('{}', '{}')
         ORDER BY at DESC, id DESC LIMIT 1",
        kind!(BoxStarted),
        kind!(WaitingOnCi)
    )
});

const CHILD_LOG_SQL: &str = "SELECT max(at) FROM events_v1
                             WHERE child_id = ?1 AND json_extract(event, '$.childLog') = ?2";

/// The first `request-accepted` or `request-refused` of the Request `?1`.
static REQUEST_ANSWER_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT at, event FROM events_v1
         WHERE {ANSWERED}
           AND json_extract(event, '$.request') = ?1 ORDER BY id LIMIT 1"
    )
});

/// The pause events of a Project and the Requests to it that a Child's history shows.
static PROJECT_EVENTS_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT at, event, id FROM (
             SELECT at, event, id FROM events_v1
             WHERE kind IN ('{}', '{}', '{}') AND project = ?1
             UNION ALL
             SELECT at, event, id FROM events_v1
             WHERE {ANSWERED}
               AND json_extract(event, '$.target') = ?1
               AND json_extract(event, '$.kind') IN ({})
         )
         WHERE (?2 IS NULL OR at >= ?2) AND (?3 IS NULL OR at < ?3)
         ORDER BY at DESC, id DESC LIMIT ?4",
        kind!(Paused),
        kind!(Resumed),
        kind!(PauseExpired),
        project_kinds_sql()
    )
});

/// What the Events feed is narrowed to. Values are compared as received.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FeedFilter<'a> {
    pub project: Option<&'a str>,
    pub kind: Option<&'a str>,
    pub routine: bool,
}

type Fields = serde_json::Map<String, Value>;

impl FeedFilter<'_> {
    /// Whether the feed shows a row: `fields` are those of the interpreted event, none for a row
    /// shown raw. A raw row has no project or kind to match, so it stays only while neither is
    /// asked for, and it is never routine.
    fn keeps(&self, fields: Option<&Fields>) -> bool {
        let Some(fields) = fields else {
            return self.project.is_none() && self.kind.is_none();
        };
        // A Request aimed at a Project names it as its target, not as its project.
        let aimed = matches!(
            text(fields, "event"),
            Some("request-accepted" | "request-refused")
        ) && text(fields, "kind")
            .and_then(|word| serde_json::from_value(Value::from(word)).ok())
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

fn text<'a>(fields: &'a Fields, key: &str) -> Option<&'a str> {
    fields.get(key).and_then(Value::as_str)
}

/// A string as itself, anything else as compact JSON.
fn plain(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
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

/// What one pass over the feed read.
#[derive(Default)]
struct Scan {
    /// The rows the filter kept, newest first, at most one past the page.
    entries: Vec<FeedEntry>,
    /// The Project of every interpreted event read, whether or not the filter kept it.
    projects: BTreeSet<String>,
    /// The kind (`event`) of every interpreted event read, likewise.
    kinds: BTreeSet<String>,
    /// A row was read, kept or not: tells a root with no events from one whose events the
    /// filter hides.
    read_any: bool,
    /// The row the scan was to stop at has been read.
    stopped_at: bool,
    /// A row the filter kept came after that row, on a page already holding one: the extra row
    /// that says older ones exist.
    past_stop: bool,
}

/// One feed row: the stored line as read, with its `id`, filed under its UTC `day`.
pub struct FeedEntry {
    pub id: String,
    pub day: String,
    pub reading: Reading,
}

/// The answer to one feed question.
pub struct FeedPage<'a> {
    /// Newest first, at most the size asked.
    pub entries: Vec<FeedEntry>,
    /// The id to page from for the next older page; set only when an older row exists.
    pub older: Option<String>,
    /// The filter answered: the one asked, less a Project or kind nothing names.
    pub filter: FeedFilter<'a>,
    /// The cursor answered: the one asked when it names an event, else none.
    pub before: Option<&'a str>,
    /// The Projects the caller knew, and those of every row read, kept or not.
    pub projects: BTreeSet<String>,
    /// Whether any row was read, kept or not.
    pub read_any: bool,
    /// Whether reading stopped at `MAX_FEED_DEPTH` with rows still to read at or above the
    /// `through` event.
    pub capped: bool,
}

fn unreadable(error: rusqlite::Error) -> Unavailable {
    Unavailable::Unreadable(error.to_string())
}

impl ReadModel {
    /// The rows older than `before` (all of them, for none) as id, day and reading, newest first, read
    /// lazily: each goes to `take`, and the scan stops once it returns true.
    fn recent(
        &self,
        before: Option<&str>,
        mut take: impl FnMut(String, String, Reading) -> bool,
    ) -> Result<(), Unavailable> {
        let unreadable = |e: rusqlite::Error| Unavailable::Unreadable(e.to_string());
        // A separate statement, not `?1 IS NULL OR id < ?1`: that form does not seek the key.
        let mut statement = self
            .db
            .prepare(if before.is_some() {
                "SELECT id, substr(at, 1, 10), event FROM events_v1
                 WHERE id < ?1 ORDER BY id DESC"
            } else {
                "SELECT id, substr(at, 1, 10), event FROM events_v1 ORDER BY id DESC"
            })
            .map_err(unreadable)?;
        let mut rows = statement
            .query(rusqlite::params_from_iter(before))
            .map_err(unreadable)?;
        while let Some(row) = rows.next().map_err(unreadable)? {
            let id = row.get(0).map_err(unreadable)?;
            let day = row.get(1).map_err(unreadable)?;
            let line: String = row.get(2).map_err(unreadable)?;
            if take(id, day, Reading::of(line)) {
                break;
            }
        }
        Ok(())
    }

    /// One page of the Events feed: up to `size` rows `asked` keeps, older than `before`, newest
    /// first, and whether an older page exists. `size` must be at least one: a page of no rows has
    /// no last row to page on from, so it never names an older page.
    ///
    /// With `through`, the page instead runs down to and including that event whatever `size` is,
    /// held to `MAX_FEED_DEPTH` rows kept (`capped` says it was). One that names no event runs the
    /// page to that depth; one not older than `before` is no `through`. Its shape is the caller's
    /// to check.
    pub fn feed<'a>(
        &self,
        asked: FeedFilter<'a>,
        before: Option<&'a str>,
        through: Option<&str>,
        size: usize,
        known_projects: &[String],
    ) -> Result<FeedPage<'a>, Unavailable> {
        // A cursor naming no event is no cursor: the newest page, not an empty one.
        let before = match before {
            Some(id) => self.has_event(id)?.then_some(id),
            None => None,
        };
        // A `through` that names no event still reads deep: the rows past a pruned one are gone as
        // well. One not older than the cursor has nothing to run down to, so the page keeps its size.
        let mut stop = None;
        let mut limit = size;
        let mut deep = false;
        if let Some(id) = through {
            let named = self.has_event(id)?;
            if !named || before.is_none_or(|before| id < before) {
                limit = MAX_FEED_DEPTH;
                deep = true;
                stop = named.then_some(id);
            }
        }
        let mut scan = self.scan(asked, before, stop, limit)?;
        let filter = self.known_filter(asked, &scan, known_projects)?;
        if filter != asked {
            scan = self.scan(filter, before, stop, limit)?;
        }
        let Scan {
            mut entries,
            projects,
            read_any,
            past_stop,
            ..
        } = scan;
        // One row past the page: its presence is what says an older page exists. Past the `through`
        // row that is the row after it, whatever the page's length.
        let capped = deep && !past_stop && entries.len() > limit;
        let has_older = past_stop || entries.len() > limit;
        entries.truncate(entries.len() - usize::from(has_older));
        let older = entries
            .last()
            .filter(|_| has_older)
            .map(|entry| entry.id.clone());
        Ok(FeedPage {
            entries,
            older,
            filter,
            before,
            projects: known_projects.iter().cloned().chain(projects).collect(),
            read_any,
            capped,
        })
    }

    /// One pass over the rows older than `before`, newest first, keeping those `filter` keeps. It
    /// stops once it holds `limit` rows and one more, or, if `stop` names a row, at the first row
    /// kept after it once the page holds one (see `Scan::past_stop`). Either extra row says an
    /// older page exists.
    fn scan(
        &self,
        filter: FeedFilter<'_>,
        before: Option<&str>,
        stop: Option<&str>,
        limit: usize,
    ) -> Result<Scan, Unavailable> {
        let mut scan = Scan::default();
        self.recent(before, |id, day, reading| {
            scan.read_any = true;
            let after_stop = scan.stopped_at;
            scan.stopped_at |= stop == Some(id.as_str());
            let fields = match &reading {
                Reading::Known { fields, .. } | Reading::Unknown { fields, .. } => Some(fields),
                Reading::NotBuiltFor { .. } | Reading::NotJson { .. } => None,
            };
            if let Some(fields) = fields {
                if let Some(name) = fields.get("project").filter(|v| !v.is_null()) {
                    scan.projects.insert(plain(name));
                }
                scan.kinds.extend(text(fields, "event").map(str::to_string));
            }
            let kept = filter.keeps(fields);
            let page_started = !scan.entries.is_empty();
            if kept {
                scan.entries.push(FeedEntry { id, day, reading });
            }
            scan.past_stop |= after_stop && kept && page_started;
            scan.past_stop || scan.entries.len() > limit
        })?;
        Ok(scan)
    }

    /// `asked` without a Project or kind no Project or event has, which is ignored as if absent.
    /// The rows `scan` read are only a page of the table, so a value they lack is looked up in
    /// all of it; a Project the status file names is known too.
    fn known_filter<'a>(
        &self,
        asked: FeedFilter<'a>,
        scan: &Scan,
        known_projects: &[String],
    ) -> Result<FeedFilter<'a>, Unavailable> {
        let project = match asked.project {
            Some(name)
                if known_projects.iter().any(|known| known == name)
                    || scan.projects.contains(name)
                    || self.has_project(name)? =>
            {
                Some(name)
            }
            _ => None,
        };
        let kind = match asked.kind {
            Some(kind) if scan.kinds.contains(kind) || self.has_kind(kind)? => Some(kind),
            _ => None,
        };
        Ok(FeedFilter {
            project,
            kind,
            ..asked
        })
    }

    /// The first event answering the Request `id`, `request-accepted` or `request-refused`, as
    /// typed; pending until Katabatic writes one.
    pub fn request_answer(&self, id: &str) -> Result<RequestAnswer, Unavailable> {
        let row: Option<(String, String)> = self
            .db
            .query_row(&REQUEST_ANSWER_SQL, [id], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()
            .map_err(unreadable)?;
        Ok(row.map_or(RequestAnswer::Pending, |(at, line)| answered(at, &line)))
    }

    /// Whether an event row has the identity `id`.
    pub fn has_event(&self, id: &str) -> Result<bool, Unavailable> {
        self.any_event("SELECT 1 FROM events_v1 WHERE id = ?1", id)
    }

    /// The greatest event identity, the newest because ids are issued increasing (UUIDv7); `None`
    /// for an empty database. It is a seek, not a scan, so it is cheap to ask on every request.
    pub fn newest_event(&self) -> Result<Option<String>, Unavailable> {
        self.db
            .query_row("SELECT max(id) FROM events_v1", [], |row| row.get(0))
            .map_err(unreadable)
    }

    /// Whether any Child's span reaches `from` (Unix seconds) or later, so that a usage read with
    /// a window ending after `from` has a bucket whose figures move with the clock. The same three
    /// arms as `spans_sql`, each a seek, and a superset of what it counts: a leftover-closed row
    /// closed before `from` is taken only while it reads as running or its reconciled end reaches
    /// `from`.
    pub fn has_span_since(&self, from: i64) -> Result<bool, Unavailable> {
        let from = rfc3339(UNIX_EPOCH + Duration::from_secs(u64::try_from(from).unwrap_or(0)))
            .unwrap_or_default();
        let live = "started_at IS NOT NULL AND project IS NOT NULL";
        let (state, ended_at) = (reconciled_state(), reconciled_end());
        self.db
            .query_row(
                &format!(
                    "SELECT EXISTS (SELECT 1 FROM children_v2 WHERE {live} AND state = 'running')
                         OR EXISTS (SELECT 1 FROM children_v2
                                    WHERE {live} AND state = 'ended' AND ended_at >= ?1)
                         OR EXISTS (SELECT 1 FROM children_v2 c
                                    WHERE c.started_at IS NOT NULL AND c.project IS NOT NULL
                                      AND c.ended_by = 'leftover' AND c.ended_at < ?1
                                      AND ({state} = 'running' OR {ended_at} >= ?1))"
                ),
                [from],
                |row| row.get(0),
            )
            .map_err(unreadable)
    }

    /// Whether any event row names the Project `name`: the whole table, not just a page of it.
    fn has_project(&self, name: &str) -> Result<bool, Unavailable> {
        self.any_event("SELECT 1 FROM events_v1 WHERE project = ?1 LIMIT 1", name)
    }

    /// Whether any event row has the kind `kind`: the whole table, not just a page of it.
    fn has_kind(&self, kind: &str) -> Result<bool, Unavailable> {
        self.any_event("SELECT 1 FROM events_v1 WHERE kind = ?1 LIMIT 1", kind)
    }

    fn any_event(&self, sql: &str, value: &str) -> Result<bool, Unavailable> {
        self.db
            .query_row(sql, [value], |_| Ok(()))
            .optional()
            .map(|row| row.is_some())
            .map_err(unreadable)
    }

    /// The Child whose identity is `id`; none when `id` names no row, or a row that never started.
    pub fn child(&self, id: &str) -> Result<Option<Child>, Unavailable> {
        let child = self
            .db
            .query_row(&child_sql(), [id], child_of)
            .optional()
            .map_err(unreadable)?;
        let Some(mut child) = child else {
            return Ok(None);
        };
        child.child_log_at = self.child_log_at(&child)?;
        if !child.ended {
            child.ci_wait = self.ci_wait_of(&child)?;
        }
        Ok(Some(child))
    }

    /// The image build events of the Child `id`, oldest first: the Child's own, not a Box build
    /// Errand's.
    pub fn image_builds(&self, id: &str) -> Result<Vec<ProjectEvent>, Unavailable> {
        let mut statement = self.db.prepare(&IMAGE_BUILDS_SQL).map_err(unreadable)?;
        let mut builds: Vec<ProjectEvent> = statement
            .query_map([id], |row| {
                Ok(ProjectEvent {
                    id: row.get(2)?,
                    at: row.get(0)?,
                    reading: Reading::of(row.get(1)?),
                })
            })
            .map_err(unreadable)?
            .collect::<Result<_, _>>()
            .map_err(unreadable)?;
        builds.reverse();
        Ok(builds)
    }

    /// The newest event naming the Child log; the row's own times stand in when the events are
    /// gone.
    fn child_log_at(&self, child: &Child) -> Result<Option<String>, Unavailable> {
        let named = match (&child.id, &child.child_log) {
            (Some(id), Some(log)) => self
                .db
                .query_row(CHILD_LOG_SQL, [id, log], |row| row.get(0))
                .map_err(unreadable)?,
            _ => None,
        };
        Ok(named
            .or_else(|| child.ended_at.clone())
            .or_else(|| child.started.clone()))
    }

    /// The Children that have ended and `filter` keeps, newest ended first, `size` of them from
    /// just past the Child `before` (from the newest, for none or one History does not show); and
    /// the Projects of every ended Child, sorted, before the filter narrowed them. Children that
    /// ended at the same moment keep start order (the identity is a UUIDv7, so it sorts by start).
    /// When more follow the page, `older` is the identity of its last Child.
    ///
    /// With `through`, the page instead runs down to and including that Child whatever `size` is,
    /// held to `MAX_HISTORY_DEPTH` Children. One that names no Child History shows (no row, or a
    /// running Child) runs the page to that depth with no Child to stop at. One that ended later
    /// than every Child the page would show is dropped, for a page of `size`.
    ///
    /// `filter` runs here rather than in the query because a Child's result is read from its
    /// typed facts, and the page counts the Children kept. Rows are read only as far as that
    /// takes, one more than the page to learn whether an older one exists. Only the Child `open`
    /// names has its Child log's time looked up; it is the one whose log shows.
    ///
    /// For one Project, unless failures only, `events` holds its Requests and pauses within the
    /// span of the page: up to `size` of them, or `MAX_HISTORY_DEPTH` with a `through`.
    pub fn history(
        &self,
        filter: HistoryFilter<'_>,
        open: Option<&str>,
        before: Option<&str>,
        through: Option<&str>,
        size: usize,
    ) -> Result<History, Unavailable> {
        let cursor = match before {
            Some(id) => self
                .db
                .query_row(&history_cursor_sql(), [id], child_of)
                .optional()
                .map_err(unreadable)?,
            None => None,
        };
        // Set by a `through` that names no row too: its Children past a pruned one are gone as
        // well, so the page runs to the depth cap rather than shrink to `size`.
        let through_named = through.is_some();
        let mut deep = through_named;
        let mut through = match through {
            Some(id) => self
                .db
                .query_row(&history_cursor_sql(), [id], child_of)
                .optional()
                .map_err(unreadable)?,
            None => None,
        };
        let mut leftovers = {
            let mut statement = self
                .db
                .prepare(&history_leftovers_sql())
                .map_err(unreadable)?;
            let mut leftovers = statement
                .query_map([], child_of)
                .map_err(unreadable)?
                .collect::<Result<std::collections::VecDeque<_>, _>>()
                .map_err(unreadable)?;
            if let Some(cursor) = &cursor {
                leftovers.retain(|child| precedes(cursor, child));
            }
            leftovers
        };
        let mut statement = self
            .db
            .prepare(&history_sql(cursor.is_some()))
            .map_err(unreadable)?;
        let mut rows = match &cursor {
            Some(cursor) => statement.query(rusqlite::params![cursor.ended_at, cursor.id]),
            None => statement.query([]),
        }
        .map_err(unreadable)?;
        let mut ahead = None;
        let mut children = Vec::new();
        let mut limit = if deep { MAX_HISTORY_DEPTH } else { size };
        let mut past_through = false;
        while children.len() <= limit {
            if ahead.is_none() {
                ahead = match rows.next().map_err(unreadable)? {
                    Some(row) => Some(child_of(row).map_err(unreadable)?),
                    None => None,
                };
            }
            let from_leftovers = match (&ahead, leftovers.front()) {
                (None, None) => break,
                (Some(_), None) => false,
                (None, Some(_)) => true,
                (Some(plain), Some(left)) => precedes(left, plain),
            };
            let picked = if from_leftovers {
                leftovers.pop_front()
            } else {
                ahead.take()
            };
            let Some(mut child) = picked else { break };
            if !filter.keeps(&child) {
                continue;
            }
            if through
                .as_ref()
                .is_some_and(|through| precedes(through, &child))
            {
                if !children.is_empty() {
                    past_through = true;
                    break;
                }
                through = None;
                deep = false;
                limit = size;
            }
            child.child_log_at = if open.is_some() && child.id.as_deref() == open {
                self.child_log_at(&child)?
            } else {
                child.ended_at.clone().or_else(|| child.started.clone())
            };
            children.push(child);
        }
        let more = past_through || children.len() > limit;
        let capped = deep && children.len() > limit;
        children.truncate(limit);
        let older = children
            .last()
            .filter(|_| more)
            .and_then(|child| child.id.clone());
        let mut statement = self.db.prepare(&projects_sql()).map_err(unreadable)?;
        let projects = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(unreadable)?
            .collect::<Result<std::collections::BTreeSet<String>, _>>()
            .map_err(unreadable)?;
        let cursor_ended = cursor.as_ref().and_then(|cursor| cursor.ended_at.clone());
        let events = match filter.project {
            Some(project) if !filter.failures_only => {
                let from = older
                    .as_ref()
                    .and_then(|_| children.last())
                    .and_then(|child| child.ended_at.as_deref());
                let events_cap = if through_named {
                    MAX_HISTORY_DEPTH
                } else {
                    size
                };
                self.project_events(project, from, cursor_ended.as_deref(), events_cap)?
            }
            _ => Vec::new(),
        };
        Ok(History {
            children,
            events,
            cursor_ended,
            older,
            paged: cursor.is_some(),
            capped,
            projects: projects.into_iter().collect(),
        })
    }

    /// The Requests and pauses of `project`, newest first, from the finish of the page's oldest
    /// Child (`from`, given when older ones follow) to the finish of the Child the page follows
    /// (`until`, given when it follows one). At most `cap` of them (`history` passes the depth
    /// cap for a `through` page), so a Project with many Requests does not read them all.
    ///
    /// A Request names its Project by the rule of `request_project`.
    ///
    /// At a page break, an event at exactly the finish of the page's oldest Child shows here
    /// (`at >= from`), while other Children that finished at that moment may follow on the next
    /// page (`at < until`): the event is not repeated there, but sits above them.
    fn project_events(
        &self,
        project: &str,
        from: Option<&str>,
        until: Option<&str>,
        cap: usize,
    ) -> Result<Vec<ProjectEvent>, Unavailable> {
        let cap = i64::try_from(cap).unwrap_or(i64::MAX);
        let mut statement = self.db.prepare(&PROJECT_EVENTS_SQL).map_err(unreadable)?;
        statement
            .query_map(rusqlite::params![project, from, until, cap], |row| {
                Ok(ProjectEvent {
                    id: row.get(2)?,
                    at: row.get(0)?,
                    reading: Reading::of(row.get(1)?),
                })
            })
            .map_err(unreadable)?
            .collect::<Result<_, _>>()
            .map_err(unreadable)
    }

    /// The running Child of `project` that is `number`, in `slot`: the newest such row. The start
    /// is not matched, since the status file's can differ from the row's.
    fn running(&self, project: &str, number: u64, slot: u64) -> Result<Option<Child>, Unavailable> {
        let (Ok(number), Ok(slot)) = (i64::try_from(number), i64::try_from(slot)) else {
            return Ok(None);
        };
        let child = self
            .db
            .query_row(
                &format!("{} LIMIT 1", running_sql()),
                rusqlite::params![project, number, slot],
                child_of,
            )
            .optional()
            .map_err(unreadable)?;
        child.map(|child| self.for_card(child)).transpose()
    }

    /// The newest Child of `project` that is `number` and reads as running but is none of `taken`
    /// (the identities of the live ones): what a status leftover is. Not matched by Slot, which a
    /// restart may have moved it from. Rows are read only as far as the first one not taken.
    fn leftover(
        &self,
        project: &str,
        number: u64,
        taken: &[&str],
    ) -> Result<Option<Child>, Unavailable> {
        let Ok(number) = i64::try_from(number) else {
            return Ok(None);
        };
        let mut statement = self.db.prepare(&leftovers_sql()).map_err(unreadable)?;
        let mut rows = statement
            .query(rusqlite::params![project, number])
            .map_err(unreadable)?;
        while let Some(row) = rows.next().map_err(unreadable)? {
            let child = child_of(row).map_err(unreadable)?;
            if !child.id.as_deref().is_some_and(|id| taken.contains(&id)) {
                return self.for_card(child).map(Some);
            }
        }
        Ok(None)
    }

    /// The Child each Slot in `holders` holds: a live Holder's is the running row of its Project,
    /// number and Slot (the status file carries no identity); a leftover's is the newest running
    /// one of its Project and number that no live Holder's is. Looked up per Holder, so the work
    /// follows the Pool and not the history. A lookup that fails is noted and the rest go on, so
    /// the Children found still show beside the first reason.
    pub fn children_of_slots(&self, holders: &[Holder]) -> SlotChildren {
        let mut found = SlotChildren::default();
        let mut ask = |lookup: Result<Option<Child>, Unavailable>| {
            lookup.unwrap_or_else(|why| {
                found.unavailable.get_or_insert(why);
                None
            })
        };
        let mut lives = Vec::new();
        for holder in holders.iter().filter(|holder| !holder.leftover) {
            if let Some(child) = ask(self.running(holder.project, holder.child, holder.slot)) {
                lives.push((holder.slot, child));
            }
        }
        let taken: Vec<String> = lives
            .iter()
            .filter_map(|(_, child)| child.id.clone())
            .collect();
        let taken: Vec<&str> = taken.iter().map(String::as_str).collect();
        let mut leftovers = Vec::new();
        for holder in holders.iter().filter(|holder| holder.leftover) {
            if let Some(child) = ask(self.leftover(holder.project, holder.child, &taken)) {
                leftovers.push((holder.slot, child));
            }
        }
        lives.extend(leftovers);
        found.children = lives;
        found
    }

    /// The Children Usage counts over the 24 hours that begin at `window_start` (Unix seconds),
    /// and the earliest event time. A Child whose times are not timestamps cannot be placed, so
    /// it is left out. Only Children that can touch the window are read.
    pub fn spans(&self, window_start: i64) -> Result<Spans, Unavailable> {
        let from =
            rfc3339(UNIX_EPOCH + Duration::from_secs(u64::try_from(window_start).unwrap_or(0)))
                .unwrap_or_default();
        let mut statement = self.db.prepare(&spans_sql()).map_err(unreadable)?;
        let rows = statement
            .query_map([from], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            })
            .map_err(unreadable)?;
        let mut children = Vec::new();
        for row in rows {
            let (project, started, state, ended_at) = row.map_err(unreadable)?;
            let Some(start) = started.as_deref().and_then(unix_seconds) else {
                continue;
            };
            let end = if state == "running" {
                None
            } else {
                match ended_at.as_deref().and_then(unix_seconds) {
                    Some(end) if end > window_start => Some(end),
                    _ => continue,
                }
            };
            children.push((project, start, end));
        }
        let oldest = self
            .db
            .query_row(OLDEST_SQL, [], |row| row.get::<_, Option<String>>(0))
            .map_err(unreadable)?
            .as_deref()
            .and_then(unix_seconds);
        Ok(Spans { children, oldest })
    }

    /// `child` with what only a card shows: its phase, whether it is building its Box image, its CI
    /// wait, and the time of its Child log.
    fn for_card(&self, mut child: Child) -> Result<Child, Unavailable> {
        child.child_log_at = self.child_log_at(&child)?;
        child.phase = match &child.id {
            Some(id) => self
                .db
                .query_row(PHASE_SQL.as_str(), [id], |row| {
                    row.get::<_, Option<String>>(0)
                })
                .optional()
                .map_err(unreadable)?
                .flatten(),
            None => None,
        };
        child.building = match &child.id {
            Some(id) => self
                .db
                .query_row(BUILDING_SQL.as_str(), [id], |row| row.get::<_, bool>(0))
                .optional()
                .map_err(unreadable)?
                .unwrap_or(false),
            None => false,
        };
        child.ci_wait = self.ci_wait_of(&child)?;
        Ok(child)
    }

    /// What the Child is waiting on CI for: its newest wait report, unless a Box started after.
    fn ci_wait_of(&self, child: &Child) -> Result<Option<CiWait>, Unavailable> {
        let Some(id) = &child.id else {
            return Ok(None);
        };
        Ok(self
            .db
            .query_row(CI_WAIT_SQL.as_str(), [id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })
            .optional()
            .map_err(unreadable)?
            .and_then(|(kind, pr_url, run_url)| {
                (kind == kind!(WaitingOnCi)).then(|| CiWait {
                    pr_url: pr_url.unwrap_or_default(),
                    run_url,
                })
            }))
    }

    /// Every log path the database names: each Child's Child log and Pass logs, and the log
    /// fields of each event (a Child log, Pass logs, or an `output` such as a Box build's).
    /// Only text is taken; the paths are as stored, never normalised.
    pub fn named_logs(&self) -> Result<Vec<String>, Unavailable> {
        let unreadable = |e: rusqlite::Error| Unavailable::Unreadable(e.to_string());
        let mut statement = self
            .db
            .prepare(
                "SELECT child_log FROM children_v2 WHERE typeof(child_log) = 'text'
                 UNION SELECT value FROM children_v2, json_each(children_v2.pass_logs)
                       WHERE json_valid(children_v2.pass_logs) AND type = 'text'
                 UNION SELECT json_extract(event, '$.childLog') FROM events_v1 WHERE json_valid(event)
                 UNION SELECT json_extract(event, '$.passLog') FROM events_v1 WHERE json_valid(event)
                 UNION SELECT json_extract(event, '$.output') FROM events_v1 WHERE json_valid(event)
                 UNION SELECT value FROM events_v1, json_each(events_v1.event, '$.passLogs')
                       WHERE json_valid(events_v1.event) AND type = 'text'",
            )
            .map_err(unreadable)?;
        statement
            .query_map([], |row| row.get::<_, rusqlite::types::Value>(0))
            .map_err(unreadable)?
            .filter_map(|value| match value {
                Ok(rusqlite::types::Value::Text(text)) => Some(Ok(text)),
                Ok(_) => None,
                Err(e) => Some(Err(unreadable(e))),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE_SIZE: usize = 100;

    /// A model over a database that took `lines`, event lines as the writer files them, in order.
    fn model_of(label: &str, lines: &[String]) -> ReadModel {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!(
            "katabatic-dashboard-read-model-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut db = crate::events_database::open(&root.join(FILE_NAME)).unwrap();
        let tx = db.transaction().unwrap();
        for (n, line) in lines.iter().enumerate() {
            crate::events_database::insert(&tx, &format!("{n:08}"), line).unwrap();
        }
        tx.commit().unwrap();
        drop(db);
        let model = open(&root).ok().unwrap();
        let _ = std::fs::remove_dir_all(&root);
        model
    }

    /// A model over a database the real Writer filled with `events`, in order.
    fn model_written(label: &str, events: &[(&str, crate::events::Event)]) -> ReadModel {
        let root = std::env::temp_dir().join(format!(
            "katabatic-read-model-written-{label}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut writer = crate::events::Writer::new(&root, Vec::new()).unwrap();
        for (at, event) in events {
            writer.write(parse_rfc3339(at).unwrap(), event).unwrap();
        }
        drop(writer);
        let model = open(&root).ok().unwrap();
        let _ = std::fs::remove_dir_all(&root);
        model
    }

    /// Every row `recent` hands over, newest first.
    fn recent_all(model: &ReadModel) -> Vec<(String, Reading)> {
        let mut rows = Vec::new();
        model
            .recent(None, |id, _day, reading| {
                rows.push((id, reading));
                false
            })
            .unwrap();
        rows
    }

    #[test]
    fn recent_reads_what_the_writer_wrote_as_the_same_events() {
        use crate::events::Event;
        let paused = Event::Paused {
            project: "alpha".into(),
            made: None,
            origin: None,
            ends: "2026-01-01T12:00:00Z".into(),
        };
        let resumed = Event::Resumed {
            project: "alpha".into(),
        };
        let model = model_written(
            "known",
            &[
                ("2026-01-01T10:00:00Z", paused.clone()),
                ("2026-01-01T11:00:00Z", resumed.clone()),
            ],
        );
        let events: Vec<Event> = recent_all(&model)
            .into_iter()
            .map(|(_, reading)| match reading {
                Reading::Known { event, .. } => *event,
                _ => panic!("a line the Writer made did not read as known"),
            })
            .collect();
        assert_eq!(events, [resumed, paused]);
    }

    fn only_event(label: &str, line: &str) -> crate::events::Event {
        let model = model_of(label, &[line.to_string()]);
        let mut rows = recent_all(&model);
        match rows.pop() {
            Some((_, Reading::Known { event, .. })) if rows.is_empty() => *event,
            _ => panic!("the line did not read as one known event"),
        }
    }

    #[test]
    fn a_refusal_reason_from_a_later_build_is_kept_as_written() {
        use crate::events::{Event, Open};
        let event = only_event(
            "reason-later",
            r#"{"schema":1,"id":"x","at":"2026-01-01T10:00:00Z","event":"request-refused","request":"r1","reason":"from-later"}"#,
        );
        let Event::RequestRefused { reason, .. } = event else {
            panic!("not a request-refused");
        };
        assert_eq!(reason, Open::Unknown(serde_json::json!("from-later")));
    }

    #[test]
    fn a_hold_cause_from_a_later_build_is_kept_as_written() {
        use crate::events::{Event, Open};
        let held = only_event(
            "held-later",
            r#"{"schema":1,"id":"x","at":"2026-01-01T10:00:00Z","event":"held","project":"alpha","cause":"later","detail":3}"#,
        );
        let Event::Held { project, cause } = held else {
            panic!("not a held");
        };
        assert_eq!(project, "alpha");
        // The unread rest of the line comes with it; the cause's own keys are among them.
        let Open::Unknown(kept) = cause else {
            panic!("the cause was taken for a known one");
        };
        assert_eq!(
            (&kept["cause"], &kept["detail"]),
            (&"later".into(), &3.into())
        );
        let ended = only_event(
            "hold-ended-later",
            r#"{"schema":1,"id":"x","at":"2026-01-01T10:00:00Z","event":"hold-ended","project":"alpha","cause":"later"}"#,
        );
        let Event::HoldEnded { cause, .. } = ended else {
            panic!("not a hold-ended");
        };
        let Open::Unknown(kept) = cause else {
            panic!("the cause was taken for a known one");
        };
        assert_eq!(kept["cause"], "later");
    }

    #[test]
    fn a_hold_cause_this_build_knows_still_reads_as_its_own_case() {
        use crate::events::{Event, HeldCause, Open};
        let held = only_event(
            "held-known",
            r#"{"schema":1,"id":"x","at":"2026-01-01T10:00:00Z","event":"held","project":"alpha","cause":"runtime","reason":"no docker"}"#,
        );
        let Event::Held { cause, .. } = held else {
            panic!("not a held");
        };
        assert_eq!(
            cause,
            Open::Known(HeldCause::Runtime {
                reason: "no docker".into()
            })
        );
    }

    #[test]
    fn a_pause_origin_from_a_later_build_is_kept_as_written() {
        use crate::events::{Event, Open};
        let event = only_event(
            "origin-later",
            r#"{"schema":1,"id":"x","at":"2026-01-01T10:00:00Z","event":"paused","project":"alpha","made":"2026-01-01T09:00:00Z","origin":{"via":"pigeon","bird":"grey"},"ends":"2026-01-01T12:00:00Z"}"#,
        );
        let Event::Paused { origin, .. } = event else {
            panic!("not a paused");
        };
        assert_eq!(
            origin,
            Some(Open::Unknown(
                serde_json::json!({"via": "pigeon", "bird": "grey"})
            ))
        );
    }

    #[test]
    fn a_request_kind_from_a_later_build_is_kept_as_written() {
        use crate::events::{Event, Open};
        let event = only_event(
            "kind-later",
            r#"{"schema":1,"id":"x","at":"2026-01-01T10:00:00Z","event":"request-accepted","request":"r1","kind":"a-kind-from-later","target":"alpha","origin":{"via":"cli","user":"alice"}}"#,
        );
        let Event::RequestAccepted { kind, origin, .. } = event else {
            panic!("not a request-accepted");
        };
        assert_eq!(kind, Open::Unknown(serde_json::json!("a-kind-from-later")));
        assert!(matches!(origin, Open::Known(_)));
    }

    #[test]
    fn lines_that_leave_out_fields_the_sentence_never_reads_are_still_known() {
        use crate::events::Event;
        let started = only_event(
            "child-started-bare",
            r#"{"schema":1,"id":"x","at":"2026-01-01T10:00:00Z","event":"child-started","project":"alpha","slot":0,"child":7,"kind":"work","childLog":"/l"}"#,
        );
        assert!(matches!(started, Event::ChildStarted { .. }));
        let gone = only_event(
            "leftover-gone-bare",
            r#"{"schema":1,"id":"x","at":"2026-01-01T10:00:00Z","event":"leftover-child-gone","project":"alpha","child":7}"#,
        );
        assert!(matches!(gone, Event::LeftoverChildGone { .. }));
    }

    #[test]
    fn recent_keeps_the_line_of_a_kind_this_build_does_not_know() {
        let line = r#"{"schema":1,"id":"x","at":"2026-01-01T10:00:00Z","event":"from-the-future","extra":1}"#;
        let model = model_of("unknown-kind", &[line.to_string()]);
        let rows = recent_all(&model);
        let [(_, Reading::Unknown { fields, line: kept })] = &rows[..] else {
            panic!("expected one unknown row");
        };
        assert_eq!(kept, line);
        assert_eq!(fields["extra"], 1);
    }

    #[test]
    fn a_known_kind_reads_as_known_whatever_its_own_id_and_at() {
        let line = r#"{"schema":1,"at":"not a time","event":"resumed","project":"demo"}"#;
        let model = model_of("known-without-id", &[line.to_string()]);
        let rows = recent_all(&model);
        let [(_, Reading::Known { event, .. })] = &rows[..] else {
            panic!("expected one known row");
        };
        assert_eq!(
            **event,
            Event::Resumed {
                project: "demo".into()
            }
        );
    }

    fn started(at: &str, project: &str, n: u64) -> String {
        format!(
            r#"{{"schema":1,"id":"x","at":"{at}","event":"child-started","project":"{project}","child":{n},"childId":"id-{project}-{n}","slot":1,"kind":"work","childLog":"/l/{n}","pin":"p","spindriftVersion":"v"}}"#
        )
    }

    fn ended(at: &str, project: &str, n: u64, extra: &str) -> String {
        format!(
            r#"{{"schema":1,"id":"x","at":"{at}","event":"child-ended","project":"{project}","child":{n},"childId":"id-{project}-{n}","issue":"5","outcome":"complete","exit":"exited","childLog":"/l/{n}","passLogs":[],"stoppedOnRequest":false,"slot":1{extra}}}"#
        )
    }

    fn leftover(at: &str, event: &str, project: &str, n: u64) -> String {
        format!(
            r#"{{"schema":1,"id":"x","at":"{at}","event":"{event}","project":"{project}","child":{n},"childId":"id-{project}-{n}","slot":1}}"#
        )
    }

    /// The plan lines of `sql`, run with `parameters` bound.
    fn plan(model: &ReadModel, sql: &str, parameters: usize) -> Vec<String> {
        let mut statement = model
            .db
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let bound = vec![String::new(); parameters];
        statement
            .query_map(rusqlite::params_from_iter(bound), |row| row.get(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    #[test]
    fn a_request_reads_by_index_whatever_the_length_of_the_history() {
        let model = model_of("plan", &[]);
        // A running row is found among the running ones, not among every run's Child of its number.
        for sql in [running_sql(), leftovers_sql()] {
            let lines = plan(&model, &sql, if sql == running_sql() { 3 } else { 2 });
            assert!(
                lines
                    .iter()
                    .any(|line| line.contains("children_state_project")),
                "{lines:#?}"
            );
        }
        for (sql, parameters) in [
            (child_sql(), 1),
            (history_sql(false), 0),
            (history_sql(true), 2),
            (history_leftovers_sql(), 0),
            (projects_sql(), 0),
            (CHILD_LOG_SQL.to_string(), 2),
            (running_sql(), 3),
            (leftovers_sql(), 2),
            (PHASE_SQL.to_string(), 1),
            (BUILDING_SQL.to_string(), 1),
            (IMAGE_BUILDS_SQL.to_string(), 1),
            (CI_WAIT_SQL.to_string(), 1),
        ] {
            let lines = plan(&model, &sql, parameters);
            // The one scan is the walk of the few rows a leftover event closed, by
            // `children_leftover`; `p` is the Projects query's own stepping.
            for line in &lines {
                let scan = line.starts_with("SCAN ")
                    && !(sql == history_leftovers_sql() && line.contains("children_leftover"))
                    && !line.starts_with("SCAN p")
                    && !line.starts_with("SCAN CONSTANT ROW");
                assert!(
                    !scan && !line.starts_with("MATERIALIZE"),
                    "{line}\n{lines:#?}"
                );
            }
        }
        // The rows come off `children_ended` already in order, to be read only as far as the page
        // needs; a sort beneath a subquery is of one Child's events.
        let history = plan(&model, &history_sql(false), 0);
        let rows = history
            .iter()
            .take_while(|line| !line.starts_with("CORRELATED"));
        let rows: Vec<_> = rows.collect();
        assert_eq!(rows.len(), 1, "{history:#?}");
        assert!(rows[0].contains("children_ended"), "{history:#?}");
        // A page past a cursor enters the same index at the cursor's key: no sort, no scan.
        let seek = plan(&model, &history_sql(true), 2);
        let rows: Vec<_> = seek
            .iter()
            .take_while(|line| !line.starts_with("CORRELATED"))
            .collect();
        assert_eq!(rows.len(), 1, "{seek:#?}");
        assert!(
            rows[0].contains("children_ended (state=? AND ended_at>? AND ended_at<?)"),
            "{seek:#?}"
        );
        // The leftover rows are read by their own index and sorted, however the end reconciles.
        let leftovers = plan(&model, &history_leftovers_sql(), 0);
        assert!(leftovers[0].contains("children_leftover"), "{leftovers:#?}");
        assert!(
            leftovers
                .iter()
                .all(|line| !line.contains("children_ended")),
            "{leftovers:#?}"
        );
    }
    #[test]
    fn usage_and_the_leftover_lookup_read_by_index_too() {
        let model = model_of("plan-usage", &[]);
        let lines = plan(&model, &spans_sql(), 1);
        for index in [
            "children_state_project",
            "children_ended",
            "children_leftover",
        ] {
            assert!(
                lines.iter().any(|line| line.contains(index)),
                "{index}\n{lines:#?}"
            );
        }
        assert!(
            lines
                .iter()
                .all(|line| !line.starts_with("SCAN ") || line.contains("children_leftover")),
            "{lines:#?}"
        );
        let oldest = plan(&model, OLDEST_SQL, 0);
        assert!(
            oldest.iter().any(|line| line.contains("events_at")),
            "{oldest:#?}"
        );
        let lookup = plan(&model, &leftovers_sql(), 2);
        assert!(
            lookup.iter().any(|line| line.contains("children_leftover")),
            "{lookup:#?}"
        );
    }

    fn unix(at: &str) -> i64 {
        unix_seconds(at).unwrap()
    }

    #[test]
    fn spans_are_the_running_children_and_those_that_ended_in_the_window() {
        let model = model_of(
            "spans",
            &[
                started("2026-06-01T09:00:00Z", "old", 1),
                ended("2026-06-01T09:30:00Z", "old", 1, ""),
                started("2026-06-01T09:00:00Z", "through", 1),
                ended("2026-06-02T10:30:00Z", "through", 1, ""),
                started("2026-06-02T10:00:00Z", "in", 1),
                ended("2026-06-02T10:20:00Z", "in", 1, ""),
                started("2026-06-01T08:00:00Z", "running", 1),
            ],
        );
        let spans = model.spans(unix("2026-06-02T10:00:00Z")).ok().unwrap();
        let mut children = spans.children;
        children.sort();
        let span =
            |project: &str, from, to: Option<&str>| (project.to_string(), unix(from), to.map(unix));
        assert_eq!(
            children,
            [
                span("in", "2026-06-02T10:00:00Z", Some("2026-06-02T10:20:00Z")),
                span("running", "2026-06-01T08:00:00Z", None),
                span(
                    "through",
                    "2026-06-01T09:00:00Z",
                    Some("2026-06-02T10:30:00Z")
                ),
            ]
        );
        assert_eq!(spans.oldest, Some(unix("2026-06-01T08:00:00Z")));
    }

    #[test]
    fn spans_reconcile_what_a_leftover_event_closed() {
        let ask = "leftover-child-asked-to-stop";
        let model = model_of(
            "spans-leftover",
            &[
                started("2026-06-01T08:00:00Z", "asked", 1),
                started("2026-06-01T08:00:00Z", "later", 1),
                started("2026-06-01T08:00:00Z", "earlier", 1),
                started("2026-06-02T09:00:00Z", "fresh", 1),
                leftover("2026-06-01T09:00:00Z", ask, "asked", 1),
                leftover("2026-06-01T09:00:00Z", ask, "later", 1),
                leftover("2026-06-02T10:30:00Z", "leftover-child-gone", "later", 1),
                leftover("2026-06-01T09:00:00Z", ask, "earlier", 1),
                leftover("2026-06-01T09:30:00Z", "leftover-child-ended", "earlier", 1),
                leftover("2026-06-02T10:30:00Z", "leftover-child-gone", "fresh", 1),
            ],
        );
        let mut children = model
            .spans(unix("2026-06-02T10:00:00Z"))
            .ok()
            .unwrap()
            .children;
        children.sort();
        let span =
            |project: &str, from, to: Option<&str>| (project.to_string(), unix(from), to.map(unix));
        assert_eq!(
            children,
            [
                span("asked", "2026-06-01T08:00:00Z", None),
                span(
                    "fresh",
                    "2026-06-02T09:00:00Z",
                    Some("2026-06-02T10:30:00Z")
                ),
                span(
                    "later",
                    "2026-06-01T08:00:00Z",
                    Some("2026-06-02T10:30:00Z")
                ),
            ]
        );
    }

    fn ids(history: &History) -> Vec<&str> {
        history
            .children
            .iter()
            .filter_map(|child| child.id.as_deref())
            .collect()
    }

    #[test]
    fn history_is_the_ended_children_newest_first_with_ties_in_start_order() {
        let model = model_of(
            "order",
            &[
                started("2026-06-01T10:00:00Z", "a", 1),
                started("2026-06-01T10:00:01Z", "b", 1),
                started("2026-06-01T10:00:02Z", "c", 1),
                started("2026-06-01T10:00:03Z", "d", 1),
                ended("2026-06-01T10:05:00Z", "b", 1, ""),
                ended("2026-06-01T10:05:00Z", "a", 1, ""),
                ended("2026-06-01T10:06:00Z", "c", 1, ""),
            ],
        );
        let history = model
            .history(HistoryFilter::default(), None, None, None, PAGE_SIZE)
            .ok()
            .unwrap();
        assert_eq!(ids(&history), ["id-c-1", "id-a-1", "id-b-1"]);
        assert_eq!(history.projects, ["a", "b", "c"]);
    }

    #[test]
    fn history_runs_through_a_child_by_finish_order_not_start_order() {
        let model = model_of(
            "through-order",
            &[
                started("2026-06-01T10:00:00Z", "a", 1),
                started("2026-06-01T10:00:01Z", "b", 1),
                started("2026-06-01T10:00:02Z", "c", 1),
                started("2026-06-01T10:00:03Z", "d", 1),
                ended("2026-06-01T10:30:00Z", "a", 1, ""),
                ended("2026-06-01T10:10:00Z", "b", 1, ""),
                ended("2026-06-01T10:20:00Z", "c", 1, ""),
            ],
        );
        let through = |id| {
            let history = model
                .history(HistoryFilter::default(), None, None, Some(id), 1)
                .ok()
                .unwrap();
            (
                ids(&history)
                    .iter()
                    .map(|id| id.to_string())
                    .collect::<Vec<_>>(),
                history.older,
            )
        };
        // Finish order is a, c, b: `c` started after `b` but ended before `a`.
        assert_eq!(through("id-c-1").0, ["id-a-1", "id-c-1"]);
        assert_eq!(through("id-c-1").1.as_deref(), Some("id-c-1"));
        assert_eq!(through("id-b-1").0, ["id-a-1", "id-c-1", "id-b-1"]);
        assert_eq!(through("id-b-1").1, None);
        // One that names no row, or one History does not show (`d` is running), runs the page at
        // the depth cap: here the whole History, with nothing older.
        for unknown in ["id-d-1", "id-nope"] {
            assert_eq!(
                through(unknown).0,
                ["id-a-1", "id-c-1", "id-b-1"],
                "{unknown}"
            );
            assert_eq!(through(unknown).1, None, "{unknown}");
        }
        // One that finished later than every Child the page would show is dropped, for a page of
        // `size`. Here `a` is the one the filter does not keep.
        let failed =
            |line: String| line.replace(r#""outcome":"complete""#, r#""outcome":"failed""#);
        let model = model_of(
            "through-dropped",
            &[
                started("2026-06-01T10:00:00Z", "a", 1),
                started("2026-06-01T10:00:01Z", "b", 1),
                started("2026-06-01T10:00:02Z", "c", 1),
                ended("2026-06-01T10:30:00Z", "a", 1, ""),
                failed(ended("2026-06-01T10:10:00Z", "b", 1, "")),
                failed(ended("2026-06-01T10:20:00Z", "c", 1, "")),
            ],
        );
        let history = model
            .history(
                HistoryFilter {
                    project: None,
                    failures_only: true,
                },
                None,
                None,
                Some("id-a-1"),
                1,
            )
            .ok()
            .unwrap();
        assert_eq!(ids(&history), ["id-c-1"]);
        assert_eq!(history.older.as_deref(), Some("id-c-1"));
        assert!(!history.capped);
    }

    #[test]
    fn history_orders_a_leftover_child_by_its_reconciled_end() {
        let model = model_of(
            "order-leftover",
            &[
                started("2026-06-01T10:00:00Z", "a", 1),
                started("2026-06-01T10:00:01Z", "b", 1),
                leftover(
                    "2026-06-01T11:00:00Z",
                    "leftover-child-asked-to-stop",
                    "a",
                    1,
                ),
                ended("2026-06-01T11:30:00Z", "b", 1, ""),
                leftover("2026-06-01T12:00:00Z", "leftover-child-gone", "a", 1),
            ],
        );
        let history = model
            .history(HistoryFilter::default(), None, None, None, PAGE_SIZE)
            .ok()
            .unwrap();
        assert_eq!(ids(&history), ["id-a-1", "id-b-1"]);
    }

    #[test]
    fn history_orders_leftover_children_among_themselves_by_their_reconciled_end() {
        let model = model_of(
            "order-leftovers",
            &[
                started("2026-06-01T09:00:00Z", "a", 1),
                started("2026-06-01T09:00:01Z", "b", 1),
                started("2026-06-01T09:00:02Z", "c", 1),
                leftover(
                    "2026-06-01T10:00:00Z",
                    "leftover-child-asked-to-stop",
                    "a",
                    1,
                ),
                leftover(
                    "2026-06-01T11:00:00Z",
                    "leftover-child-asked-to-stop",
                    "b",
                    1,
                ),
                leftover("2026-06-01T12:00:00Z", "leftover-child-gone", "b", 1),
                ended("2026-06-01T12:30:00Z", "c", 1, ""),
                leftover("2026-06-01T13:00:00Z", "leftover-child-gone", "a", 1),
            ],
        );
        let history = model
            .history(HistoryFilter::default(), None, None, None, PAGE_SIZE)
            .ok()
            .unwrap();
        // By the rows' own `ended_at` it would be b, then a, and c would lead both.
        assert_eq!(ids(&history), ["id-a-1", "id-c-1", "id-b-1"]);
    }

    #[test]
    fn history_pages_a_leftover_child_by_its_reconciled_end_not_its_rows() {
        let model = model_of(
            "page-leftover",
            &[
                started("2026-06-01T09:00:00Z", "q", 1),
                started("2026-06-01T09:00:01Z", "p", 1),
                started("2026-06-01T09:00:02Z", "l", 1),
                ended("2026-06-01T09:30:00Z", "q", 1, ""),
                leftover(
                    "2026-06-01T10:00:00Z",
                    "leftover-child-asked-to-stop",
                    "l",
                    1,
                ),
                ended("2026-06-01T11:00:00Z", "p", 1, ""),
                leftover("2026-06-01T12:00:00Z", "leftover-child-gone", "l", 1),
            ],
        );
        let page = |before: Option<&str>| {
            model
                .history(HistoryFilter::default(), None, before, None, 1)
                .ok()
                .unwrap()
        };

        // The row ends before P, the reconciled end after it: L leads, and P follows it.
        let first = page(None);
        assert_eq!(ids(&first), ["id-l-1"]);
        assert_eq!(first.older.as_deref(), Some("id-l-1"));
        let after_leftover = page(first.older.as_deref());
        assert_eq!(ids(&after_leftover), ["id-p-1"]);
        assert_eq!(after_leftover.older.as_deref(), Some("id-p-1"));

        // Past P, L is not shown again, though its row's own end is before P's.
        let after_plain = page(after_leftover.older.as_deref());
        assert_eq!(ids(&after_plain), ["id-q-1"]);
    }

    #[test]
    fn history_skips_an_ended_child_with_no_number_or_no_project() {
        let model = model_of(
            "skip-unnamed",
            &[
                started("2026-06-01T10:00:00Z", "a", 1),
                ended("2026-06-01T10:01:00Z", "a", 1, ""),
                r#"{"at":"2026-06-01T10:02:00Z","event":"child-started","project":"a","childId":"no-number","kind":"work"}"#.to_string(),
                r#"{"at":"2026-06-01T10:03:00Z","event":"child-ended","project":"a","childId":"no-number","outcome":"complete"}"#.to_string(),
                r#"{"at":"2026-06-01T10:04:00Z","event":"child-started","child":2,"childId":"no-project","kind":"work"}"#.to_string(),
                r#"{"at":"2026-06-01T10:05:00Z","event":"child-ended","child":2,"childId":"no-project","outcome":"complete"}"#.to_string(),
            ],
        );
        let history = model
            .history(HistoryFilter::default(), None, None, None, PAGE_SIZE)
            .ok()
            .unwrap();
        assert_eq!(ids(&history), ["id-a-1"]);
        assert_eq!(history.projects, ["a"]);
    }

    #[test]
    fn history_keeps_to_what_is_kept_and_caps_the_kept() {
        let mut lines = Vec::new();
        let total = 2 * PAGE_SIZE as u64 + 1;
        for n in 0..=total {
            let at = format!("2026-06-01T10:{:02}:{:02}Z", n / 60, n % 60);
            lines.push(started(&at, "a", n));
            let line = ended(&at, "a", n, "");
            // Odd Children fail, so the failures filter keeps them and not the even ones.
            lines.push(if n % 2 == 1 {
                line.replace(r#""outcome":"complete""#, r#""outcome":"failed""#)
            } else {
                line
            });
        }
        let model = model_of("cap", &lines);
        let history = model
            .history(HistoryFilter::default(), None, None, None, PAGE_SIZE)
            .ok()
            .unwrap();
        let size = PAGE_SIZE;
        assert_eq!(history.children.len(), size);
        assert_eq!(history.children[0].number.to_string(), total.to_string());
        assert_eq!(
            history.older.as_deref(),
            history.children[size - 1].id.as_deref()
        );
        let odd = model
            .history(
                HistoryFilter {
                    project: None,
                    failures_only: true,
                },
                None,
                None,
                None,
                size,
            )
            .ok()
            .unwrap();
        // The cap counts the kept: 101 odd Children, over twice as many read.
        assert_eq!(odd.children.len(), size);
        assert!(odd.older.is_some());
        assert_eq!(history.projects, odd.projects);
    }

    #[test]
    fn history_reads_the_settle_reason_off_the_childs_child_ended() {
        let model = model_of(
            "settle",
            &[
                started("2026-06-01T10:00:00Z", "a", 1),
                ended(
                    "2026-06-01T10:05:00Z",
                    "a",
                    1,
                    r#","settleReason":"manual""#,
                ),
                started("2026-06-01T10:06:00Z", "a", 2),
                ended("2026-06-01T10:07:00Z", "a", 2, ""),
            ],
        );
        let history = model
            .history(HistoryFilter::default(), None, None, None, PAGE_SIZE)
            .ok()
            .unwrap();
        let reasons: Vec<_> = history
            .children
            .iter()
            .map(|c| c.settle_reason.as_deref())
            .collect();
        assert_eq!(reasons, [None, Some("manual")]);
    }

    fn merged_later_of(merge: &str) -> bool {
        let model = model_of(
            "merged",
            &[
                started("2026-06-01T10:00:00Z", "a", 1),
                ended(
                    "2026-06-01T10:01:00Z",
                    "a",
                    1,
                    r#","prUrl":"https://x/pull/5""#,
                ),
                merge.to_string(),
            ],
        );
        model
            .history(HistoryFilter::default(), None, None, None, PAGE_SIZE)
            .ok()
            .unwrap()
            .children[0]
            .merged_later
    }

    fn late_merge(at: &str) -> String {
        format!(
            r#"{{"schema":1,"id":"x","at":"{at}","event":"pr-merged","project":"a","issue":"5","late":true}}"#
        )
    }

    #[test]
    fn a_late_merge_marks_the_child_even_in_the_second_it_ended() {
        assert!(merged_later_of(&late_merge("2026-06-01T11:00:00Z")));
        assert!(merged_later_of(&late_merge("2026-06-01T10:01:00Z")));
    }

    #[test]
    fn a_merge_of_another_issue_or_one_before_the_end_marks_nothing() {
        assert!(!merged_later_of(
            &late_merge("2026-06-01T11:00:00Z").replace("\"5\"", "\"6\"")
        ));
        assert!(!merged_later_of(
            r#"{"schema":1,"id":"x","at":"2026-06-01T10:00:30Z","event":"pr-merged","project":"a","issue":"5","child":1,"childId":"id-a-1","prUrl":"https://x/pull/5"}"#
        ));
    }

    #[test]
    fn a_leftover_ask_to_stop_does_not_end_the_child_but_the_ones_that_follow_do() {
        let model = model_of(
            "leftover",
            &[
                started("2026-06-01T10:00:00Z", "a", 1),
                started("2026-06-01T10:00:01Z", "b", 1),
                leftover(
                    "2026-06-02T09:00:00Z",
                    "leftover-child-asked-to-stop",
                    "a",
                    1,
                ),
                leftover(
                    "2026-06-02T09:00:00Z",
                    "leftover-child-asked-to-stop",
                    "b",
                    1,
                ),
                leftover("2026-06-02T09:30:00Z", "leftover-child-gone", "b", 1),
            ],
        );
        let history = model
            .history(HistoryFilter::default(), None, None, None, PAGE_SIZE)
            .ok()
            .unwrap();
        assert_eq!(ids(&history), ["id-b-1"]);
        assert_eq!(
            history.children[0].ended_at.as_deref(),
            Some("2026-06-02T09:30:00Z")
        );
        let asked = model.child("id-a-1").ok().unwrap().unwrap();
        assert!(!asked.ended && asked.ended_at.is_none());
    }

    fn box_started(at: &str, project: &str, n: u64, phase: &str) -> String {
        format!(
            r#"{{"schema":1,"id":"x","at":"{at}","event":"box-started","project":"{project}","child":{n},"childId":"id-{project}-{n}","slot":1,"issue":"5"{phase}}}"#
        )
    }

    #[test]
    fn a_running_child_carries_its_newest_box_phase_and_none_when_that_carries_none() {
        let model = model_of(
            "phase",
            &[
                started("2026-06-01T10:00:00Z", "a", 1),
                box_started("2026-06-01T10:01:00Z", "a", 1, r#","phase":"initial""#),
                box_started("2026-06-01T10:02:00Z", "a", 1, r#","phase":"review""#),
                started("2026-06-01T10:00:00Z", "b", 1),
                box_started("2026-06-01T10:01:00Z", "b", 1, r#","phase":"initial""#),
                box_started("2026-06-01T10:02:00Z", "b", 1, ""),
                started("2026-06-01T10:00:00Z", "c", 1),
            ],
        );
        let phase = |project| model.running(project, 1, 1).ok().unwrap().unwrap().phase;
        assert_eq!(phase("a").as_deref(), Some("review"));
        assert_eq!(phase("b"), None);
        assert_eq!(phase("c"), None);
        assert!(model.running("a", 1, 2).ok().unwrap().is_none());
    }

    fn image_build(at: &str, project: &str, n: u64, event: &str) -> String {
        format!(
            r#"{{"schema":1,"id":"x","at":"{at}","event":"{event}","project":"{project}","child":{n},"childId":"id-{project}-{n}","slot":1}}"#
        )
    }

    #[test]
    fn a_running_child_is_building_its_image_from_the_start_until_the_finish() {
        let model = model_of(
            "building",
            &[
                started("2026-06-01T10:00:00Z", "a", 1),
                image_build("2026-06-01T10:01:00Z", "a", 1, "image-build-started"),
                started("2026-06-01T10:00:00Z", "b", 1),
                started("2026-06-01T10:00:00Z", "c", 1),
                image_build("2026-06-01T10:01:00Z", "c", 1, "image-build-started"),
                image_build("2026-06-01T10:02:00Z", "c", 1, "image-build-finished"),
            ],
        );
        let building = |project| model.running(project, 1, 1).ok().unwrap().unwrap().building;
        assert!(building("a"));
        assert!(!building("b"));
        assert!(!building("c"));
    }

    #[test]
    fn a_childs_first_box_ends_its_image_build_with_no_finish() {
        let model = model_of(
            "building-box",
            &[
                started("2026-06-01T10:00:00Z", "a", 1),
                image_build("2026-06-01T10:01:00Z", "a", 1, "image-build-started"),
                box_started("2026-06-01T10:02:00Z", "a", 1, ""),
                started("2026-06-01T10:00:00Z", "b", 1),
                image_build("2026-06-01T10:01:00Z", "b", 1, "image-build-started"),
            ],
        );
        let building = |project| model.running(project, 1, 1).ok().unwrap().unwrap().building;
        assert!(!building("a"));
        assert!(building("b"));
    }

    #[test]
    fn a_child_that_builds_its_image_after_claiming_is_building_until_the_finish() {
        let model = model_of(
            "building-after-claim",
            &[
                started("2026-06-01T10:00:00Z", "a", 1),
                box_started("2026-06-01T10:01:00Z", "a", 1, r#","phase":"fix""#),
                image_build("2026-06-01T10:02:00Z", "a", 1, "image-build-started"),
                started("2026-06-01T10:00:00Z", "b", 1),
                box_started("2026-06-01T10:01:00Z", "b", 1, r#","phase":"fix""#),
                image_build("2026-06-01T10:02:00Z", "b", 1, "image-build-started"),
                image_build("2026-06-01T10:03:00Z", "b", 1, "image-build-finished"),
            ],
        );
        let building = |project| model.running(project, 1, 1).ok().unwrap().unwrap().building;
        assert!(building("a"));
        assert!(!building("b"));
    }

    #[test]
    fn a_childs_image_builds_keep_the_newest_when_there_are_too_many_and_list_oldest_first() {
        let mut lines = vec![started("2026-06-01T10:00:00Z", "a", 1)];
        for minute in 0..60 {
            let event = if minute % 2 == 0 {
                "image-build-started"
            } else {
                "image-build-finished"
            };
            lines.push(image_build(
                &format!("2026-06-01T11:{minute:02}:00Z"),
                "a",
                1,
                event,
            ));
        }
        let model = model_of("build-cap", &lines);
        let builds = model.image_builds("id-a-1").ok().unwrap();
        let times: Vec<_> = builds.iter().map(|build| build.at.as_str()).collect();
        assert_eq!(times.len(), 50);
        assert_eq!(times[0], "2026-06-01T11:10:00Z");
        assert_eq!(times[49], "2026-06-01T11:59:00Z");
    }

    #[test]
    fn a_leftover_whose_newest_event_is_an_image_build_start_is_building_while_its_row_runs() {
        let model = model_of(
            "building-leftover",
            &[
                started("2026-06-01T10:00:00Z", "a", 1),
                image_build("2026-06-01T10:01:00Z", "a", 1, "image-build-started"),
                leftover(
                    "2026-06-02T09:00:00Z",
                    "leftover-child-asked-to-stop",
                    "a",
                    1,
                ),
                started("2026-06-01T10:00:00Z", "b", 1),
                image_build("2026-06-01T10:01:00Z", "b", 1, "image-build-started"),
                leftover("2026-06-02T09:00:00Z", "leftover-child-gone", "b", 1),
            ],
        );
        let building = |project| {
            model
                .leftover(project, 1, &[])
                .ok()
                .unwrap()
                .map(|c| c.building)
        };
        assert_eq!(building("a"), Some(true));
        assert_eq!(building("b"), None);
    }

    fn waiting_on_ci(at: &str, project: &str, n: u64, run: &str) -> String {
        format!(
            r#"{{"schema":1,"id":"x","at":"{at}","event":"waiting-on-ci","project":"{project}","slot":1,"child":{n},"childId":"id-{project}-{n}","issue":"5","prUrl":"https://forge/{project}/pr/5"{run}}}"#
        )
    }

    fn ci_wait(model: &ReadModel, project: &str) -> Option<CiWait> {
        model.running(project, 1, 1).ok().unwrap().unwrap().ci_wait
    }

    #[test]
    fn a_running_child_waiting_on_ci_carries_its_pr_url() {
        let model = model_of(
            "ci-wait-pr",
            &[
                started("2026-06-01T10:00:00Z", "a", 1),
                waiting_on_ci("2026-06-01T10:01:00Z", "a", 1, ""),
            ],
        );
        assert_eq!(
            ci_wait(&model, "a"),
            Some(CiWait {
                pr_url: "https://forge/a/pr/5".into(),
                run_url: None
            })
        );
    }

    #[test]
    fn a_recover_child_keeps_the_pr_it_waited_on_ci_for_after_it_ends_with_none() {
        let recover = |at| started(at, "a", 1).replace(r#""kind":"work""#, r#""kind":"recover""#);
        let pr_of_child = |model: &ReadModel| model.child("id-a-1").ok().unwrap().unwrap().pr_url;
        let running = model_of(
            "ci-wait-pr-kept",
            &[
                recover("2026-06-01T10:00:00Z"),
                waiting_on_ci("2026-06-01T10:01:00Z", "a", 1, ""),
            ],
        );
        assert_eq!(pr_of_child(&running), Some("https://forge/a/pr/5".into()));

        let ended = model_of(
            "ci-wait-pr-kept-ended",
            &[
                recover("2026-06-01T10:00:00Z"),
                waiting_on_ci("2026-06-01T10:01:00Z", "a", 1, ""),
                ended("2026-06-01T10:05:00Z", "a", 1, ""),
            ],
        );
        assert_eq!(pr_of_child(&ended), Some("https://forge/a/pr/5".into()));
        let history = ended
            .history(HistoryFilter::default(), None, None, None, PAGE_SIZE)
            .ok()
            .unwrap();
        let prs: Vec<_> = history
            .children
            .iter()
            .map(|c| c.pr_url.as_deref())
            .collect();
        assert_eq!(prs, [Some("https://forge/a/pr/5")]);
    }

    #[test]
    fn the_newest_wait_report_names_the_run_and_a_later_box_ends_the_wait() {
        let run = |n: u32| format!(r#","runUrl":"https://forge/runs/{n}""#);
        let model = model_of(
            "ci-wait-run",
            &[
                started("2026-06-01T10:00:00Z", "a", 1),
                waiting_on_ci("2026-06-01T10:01:00Z", "a", 1, ""),
                waiting_on_ci("2026-06-01T10:02:00Z", "a", 1, &run(1)),
                started("2026-06-01T10:00:00Z", "b", 1),
                waiting_on_ci("2026-06-01T10:01:00Z", "b", 1, &run(1)),
                waiting_on_ci("2026-06-01T10:02:00Z", "b", 1, ""),
                started("2026-06-01T10:00:00Z", "c", 1),
                waiting_on_ci("2026-06-01T10:01:00Z", "c", 1, &run(1)),
                box_started("2026-06-01T10:02:00Z", "c", 1, r#","phase":"fix""#),
                started("2026-06-01T10:00:00Z", "d", 1),
                box_started("2026-06-01T10:01:00Z", "d", 1, ""),
                waiting_on_ci("2026-06-01T10:02:00Z", "d", 1, ""),
                started("2026-06-01T10:00:00Z", "e", 1),
                box_started("2026-06-01T10:01:00Z", "e", 1, ""),
            ],
        );
        let run_of = |project| ci_wait(&model, project).map(|wait| wait.run_url);
        assert_eq!(run_of("a"), Some(Some("https://forge/runs/1".into())));
        assert_eq!(run_of("b"), Some(None));
        assert_eq!(run_of("c"), None);
        assert_eq!(run_of("d"), Some(None));
        assert_eq!(run_of("e"), None);
    }

    #[test]
    fn a_wait_and_a_box_in_the_same_second_are_ordered_by_when_they_were_written() {
        let model = model_of(
            "ci-wait-tie",
            &[
                started("2026-06-01T10:00:00Z", "a", 1),
                waiting_on_ci("2026-06-01T10:01:00Z", "a", 1, ""),
                box_started("2026-06-01T10:01:00Z", "a", 1, ""),
                started("2026-06-01T10:00:00Z", "b", 1),
                box_started("2026-06-01T10:01:00Z", "b", 1, ""),
                waiting_on_ci("2026-06-01T10:01:00Z", "b", 1, ""),
            ],
        );
        assert_eq!(ci_wait(&model, "a"), None);
        assert!(ci_wait(&model, "b").is_some());
    }

    #[test]
    fn a_childs_page_carries_a_running_childs_wait_and_not_an_ended_ones() {
        let model = model_of(
            "ci-wait-child",
            &[
                started("2026-06-01T10:00:00Z", "a", 1),
                waiting_on_ci("2026-06-01T10:01:00Z", "a", 1, ""),
                started("2026-06-01T10:00:00Z", "b", 1),
                waiting_on_ci("2026-06-01T10:01:00Z", "b", 1, ""),
                ended("2026-06-01T10:02:00Z", "b", 1, ""),
            ],
        );
        let wait = |id| model.child(id).ok().unwrap().unwrap().ci_wait;
        assert_eq!(
            wait("id-a-1"),
            Some(CiWait {
                pr_url: "https://forge/a/pr/5".into(),
                run_url: None
            })
        );
        assert_eq!(wait("id-b-1"), None);
    }

    #[test]
    fn a_leftover_is_the_newest_running_child_of_its_number_that_is_not_taken() {
        let model = model_of(
            "leftover-match",
            &[
                started("2026-06-01T10:00:00Z", "a", 1),
                started("2026-06-01T10:00:00Z", "b", 1),
                started("2026-06-01T10:00:00Z", "c", 1),
                ended("2026-06-01T10:30:00Z", "c", 1, ""),
                leftover(
                    "2026-06-02T09:00:00Z",
                    "leftover-child-asked-to-stop",
                    "b",
                    1,
                ),
                leftover("2026-06-02T09:00:00Z", "leftover-child-gone", "a", 1),
            ],
        );
        let found = |project, taken: &[&str]| {
            model
                .leftover(project, 1, taken)
                .ok()
                .unwrap()
                .map(|child| child.id.unwrap())
        };
        // Asked to stop reads as running; gone and ended do not.
        assert_eq!(found("b", &[]).as_deref(), Some("id-b-1"));
        assert_eq!(found("a", &[]), None);
        assert_eq!(found("c", &[]), None);
        assert_eq!(found("b", &["id-b-1"]), None);
        assert!(!model.leftover("b", 1, &[]).ok().unwrap().unwrap().ended);
    }
}
