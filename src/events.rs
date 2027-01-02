//! The Events: one JSON object per line, recorded in the Events database and written to stdout.

use std::collections::VecDeque;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::de::value::MapDeserializer;
use serde::{Deserialize, Serialize};

use crate::events_database;
use crate::identity::Generator;
use crate::removal::{self, Removal};

/// The Events' own format marker, carried on every line.
pub const SCHEMA: u64 = 1;

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// Year, month, day and seconds into the day, in UTC; `None` before the epoch. Written by hand
/// because no date crate is a dependency.
fn civil(time: SystemTime) -> Option<(i64, i64, i64, i64)> {
    let secs = i64::try_from(time.duration_since(UNIX_EPOCH).ok()?.as_secs()).ok()?;
    let (days, rest) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil date from a day count, shifted to start the year on 1 March so a leap day ends it.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = if month_from_march < 10 {
        month_from_march + 3
    } else {
        month_from_march - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    Some((year, month, day, rest))
}

/// `time` as `YYYY-MM-DDTHH:MM:SSZ`, dropping the fraction; `None` before the epoch.
pub fn rfc3339(time: SystemTime) -> Option<String> {
    let (year, month, day, rest) = civil(time)?;
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3_600,
        rest % 3_600 / 60,
        rest % 60
    ))
}

/// The inverse of [`rfc3339`]: only that exact `YYYY-MM-DDTHH:MM:SSZ` form parses, so a reader
/// never guesses at an offset or a fraction the writer does not produce.
pub fn parse_rfc3339(text: &str) -> Option<SystemTime> {
    let bytes = text.as_bytes();
    if bytes.len() != 20 || !bytes.is_ascii() {
        return None;
    }
    for (index, separator) in [
        (4, b'-'),
        (7, b'-'),
        (10, b'T'),
        (13, b':'),
        (16, b':'),
        (19, b'Z'),
    ] {
        if bytes[index] != separator {
            return None;
        }
    }
    let field = |from: usize, to: usize| -> Option<i64> {
        let digits = &text[from..to];
        if digits.bytes().all(|b| b.is_ascii_digit()) {
            digits.parse().ok()
        } else {
            None
        }
    };
    let (year, month, day) = (field(0, 4)?, field(5, 7)?, field(8, 10)?);
    let (hour, minute, second) = (field(11, 13)?, field(14, 16)?, field(17, 19)?);
    if !(1..=12).contains(&month) || hour > 23 || minute > 59 || second > 59 || day < 1 {
        return None;
    }
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let month_length = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if day > month_length {
        return None;
    }
    // Days since the epoch, counting the year from 1 March as `civil` does.
    let shifted_year = year - i64::from(month <= 2);
    let era = shifted_year.div_euclid(400);
    let year_of_era = shifted_year.rem_euclid(400);
    let month_from_march = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * month_from_march + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    let secs = u64::try_from(days * 86_400 + hour * 3_600 + minute * 60 + second).ok()?;
    Some(UNIX_EPOCH + Duration::from_secs(secs))
}

fn date(time: SystemTime) -> Option<String> {
    let (year, month, day, _) = civil(time)?;
    Some(format!("{year:04}-{month:02}-{day:02}"))
}

/// Every `event` value an `Event` is written with, in the enum's order: the variant names serde
/// itself derived, learned from the error it raises for a kind no variant has.
pub fn kinds() -> &'static [&'static str] {
    static NAMES: OnceLock<&'static [&'static str]> = OnceLock::new();
    NAMES.get_or_init(|| {
        let tag = [("event", "")].into_iter();
        match Event::deserialize(MapDeserializer::<_, UnknownVariant>::new(tag)) {
            Err(UnknownVariant(Some(expected))) => expected,
            _ => unreachable!("an empty kind names no variant of Event"),
        }
    })
}

/// The deserializer error that keeps the variant names serde reports as expected.
#[derive(Debug)]
struct UnknownVariant(Option<&'static [&'static str]>);

impl std::fmt::Display for UnknownVariant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no such variant")
    }
}

impl std::error::Error for UnknownVariant {}

impl serde::de::Error for UnknownVariant {
    fn custom<T: std::fmt::Display>(_: T) -> Self {
        Self(None)
    }

    fn unknown_variant(_: &str, expected: &'static [&'static str]) -> Self {
        Self(Some(expected))
    }
}

/// The `event` value of the variant `Event::$variant`. Naming a variant that is renamed or
/// removed fails to compile, so a query that names a kind cannot drift from the type.
macro_rules! kind {
    ($variant:ident) => {{
        let _ =
            |event: &$crate::events::Event| matches!(event, $crate::events::Event::$variant { .. });
        $crate::events::kind_named(stringify!($variant))
    }};
}
pub(crate) use kind;

/// The `event` value of the variant named `variant`, as serde's `rename_all = "kebab-case"`
/// writes it; use [`kind!`], which checks the variant exists.
#[doc(hidden)]
pub fn kind_named(variant: &str) -> &'static str {
    let mut kebab = String::new();
    for (at, c) in variant.chars().enumerate() {
        if c.is_ascii_uppercase() && at > 0 {
            kebab.push('-');
        }
        kebab.push(c.to_ascii_lowercase());
    }
    kinds()
        .iter()
        .find(|kind| **kind == kebab)
        .unwrap_or_else(|| panic!("no kind for {variant}"))
}

/// A value a newer build may write that this one has no case for: `Unknown` keeps it as written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Open<T> {
    Known(T),
    Unknown(serde_json::Value),
}

impl<T: Serialize> Open<T> {
    /// The word as written: a known case's wire name, a string's own text, or any other value as
    /// compact JSON.
    pub fn text(&self) -> String {
        let value = match self {
            Open::Known(known) => serde_json::to_value(known).unwrap_or(serde_json::Value::Null),
            Open::Unknown(value) => value.clone(),
        };
        match value {
            serde_json::Value::String(text) => text,
            other => other.to_string(),
        }
    }
}

impl<T> From<T> for Open<T> {
    fn from(known: T) -> Self {
        Open::Known(known)
    }
}

/// One thing the program reports. Value words (`kind`, `why`, `exit`, `reason`, `outcome`, ...)
/// are the words the text log already uses; paths are absolute and lossily converted to text, and
/// no credential value is ever a field, only names, paths and line numbers.
///
/// A field that is `None` is left out of the line, never written as `null`.
///
/// A field added to an existing kind needs a default (an `Option`, or `#[serde(default)]`), because
/// lines written before it existed must still read as their own kind. A field's wire name is never
/// changed: keep it with `#[serde(rename)]`, as `acct` does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "event",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum Event {
    ChildStarted {
        project: String,
        slot: u32,
        child: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        child_id: Option<String>,
        /// `recover`, `research`, `security` or `work`.
        kind: String,
        child_log: String,
        // Defaulted, not required: the Dashboard's sentence never reads `pin` or `spindriftVersion`.
        #[serde(default)]
        pin: String,
        #[serde(default)]
        spindrift_version: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        configuration_revision: Option<String>,
        /// The Child's Model account; left out for the host's own.
        #[serde(skip_serializing_if = "Option::is_none")]
        model_account: Option<String>,
    },
    /// A Child that crossed a Handoff from a build that gave it no identity was taken up and given
    /// one; this carries what its record knows, so its `children_v1` row can be made.
    ChildAdopted {
        project: String,
        slot: u32,
        child: u64,
        child_id: String,
        /// `recover`, `research`, `security` or `work`, or whatever other name the record carries.
        kind: String,
        child_log: String,
        pin: String,
        spindrift_version: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        configuration_revision: Option<String>,
        /// The Child's Model account; left out for the host's own.
        #[serde(skip_serializing_if = "Option::is_none")]
        model_account: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        issue: Option<String>,
        /// When the Child started, which the line's own time is not.
        #[serde(skip_serializing_if = "Option::is_none")]
        started_at: Option<String>,
    },
    /// A Child an earlier Katabatic left a record of had already gone when this one started.
    LeftoverChildGone {
        project: String,
        // Defaulted, not required: the Dashboard's sentence never reads `slot`.
        #[serde(default)]
        slot: u32,
        child: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        child_id: Option<String>,
        #[serde(default)]
        child_log: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        issue: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        source: Option<String>,
    },
    /// A Child an earlier Katabatic left running was asked to drain and then abort.
    LeftoverChildAskedToStop {
        project: String,
        slot: u32,
        child: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        child_id: Option<String>,
        #[serde(default)]
        child_log: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        issue: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        source: Option<String>,
    },
    /// A Child an earlier Katabatic left running is gone: it exited while this one waited for it,
    /// or, after the wait, a later check found its process gone.
    LeftoverChildEnded {
        project: String,
        slot: u32,
        child: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        child_id: Option<String>,
        #[serde(default)]
        child_log: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        issue: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        source: Option<String>,
    },
    ChildNotStarted {
        project: String,
        slot: u32,
        child: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        child_id: Option<String>,
        kind: String,
        /// `held` or `launch-failed`.
        why: String,
        /// Only for `launch-failed`.
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    ChildClaimed {
        project: String,
        slot: u32,
        child: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        child_id: Option<String>,
        /// What the claim names: an issue, or a Security source, never both.
        #[serde(skip_serializing_if = "Option::is_none")]
        issue: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        record_id: Option<String>,
    },
    /// A Child's own Box image build began. Not `BoxBuilt` (the Box build Errand Katabatic runs for
    /// a Project) and not `BoxStarted`: the build comes before any claim, so it names no issue.
    ImageBuildStarted {
        project: String,
        slot: u32,
        child: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        child_id: Option<String>,
    },
    /// A Child's own Box image build ended; see `ImageBuildStarted`.
    ImageBuildFinished {
        project: String,
        slot: u32,
        child: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        child_id: Option<String>,
    },
    /// One per Box: the first from the Claimed message, later ones from the Child's Box events.
    BoxStarted {
        project: String,
        slot: u32,
        child: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        child_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        issue: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        phase: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pass_log: Option<String>,
    },
    /// A Child began Waiting out a limit; not written again until that wait has ended.
    WaitingOutALimit {
        project: String,
        slot: u32,
        child: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        child_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        issue: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        /// What the Child reported as its limit's reset, written as given and
        /// not checked to be a time; only when it reported one.
        #[serde(skip_serializing_if = "Option::is_none")]
        reset: Option<String>,
    },
    /// A Child stopped Waiting out a limit: its next Box-started record or its exit.
    WaitingOutALimitEnded {
        project: String,
        slot: u32,
        child: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        child_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        issue: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        /// The reset reported when that wait began; only when one was reported.
        #[serde(skip_serializing_if = "Option::is_none")]
        reset: Option<String>,
    },
    /// A Child reported waiting on CI for its PR; every report is its own event, so one is
    /// written when the wait begins and another each time its run first appears or changes.
    WaitingOnCi {
        project: String,
        slot: u32,
        child: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        child_id: Option<String>,
        issue: String,
        pr_url: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        run_url: Option<String>,
    },
    /// A recover Child settled `issue`; written right after that Child's `child-ended`.
    RecoverOutcome {
        project: String,
        issue: String,
        /// `landed`, `released` or `parked`.
        outcome: String,
    },
    ChildEnded {
        project: String,
        slot: u32,
        child: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        child_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        issue: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        /// `exited` or `timed-out`.
        exit: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        code: Option<i32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        signal: Option<i32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        time_limit_seconds: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        outcome: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        recover: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        why: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        settle_reason: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pr_url: Option<String>,
        child_log: String,
        /// Always present, empty when the Child announced none.
        pass_logs: Vec<String>,
        stopped_on_request: bool,
    },
    /// `line` is already clipped.
    ReportLineUndecodable {
        project: String,
        slot: u32,
        child: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        child_id: Option<String>,
        line: String,
    },
    TurnExpired {
        project: String,
        slot: u32,
        child: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        child_id: Option<String>,
    },
    Held {
        project: String,
        #[serde(flatten)]
        cause: Open<HeldCause>,
    },
    HoldEnded {
        project: String,
        #[serde(flatten)]
        cause: Open<HoldEndedCause>,
    },
    /// A Box build ended. Internal until the Published surfaces spec shapes it.
    BoxBuilt {
        project: String,
        /// `passed`, `failed` or `timed-out`.
        result: String,
        output: String,
        #[serde(default)]
        seconds: u64,
    },
    ForeignClaimsChanged {
        project: String,
        issues: Vec<ClaimedIssue>,
    },
    ExternalBlockersChanged {
        project: String,
        issues: Vec<BlockedIssue>,
    },
    PoolResized {
        from: u64,
        to: u64,
    },
    /// A Child began Waiting out a limit of this Model account, which had none waiting before.
    /// Every Project on the account is Held until `model-account-released`.
    ModelAccountLimited {
        /// The name the description gives the account; absent for the host's own.
        #[serde(rename = "account", skip_serializing_if = "Option::is_none")]
        acct: Option<String>,
    },
    /// The last Child waiting out a limit of this Model account stopped waiting or ended.
    ModelAccountReleased {
        #[serde(rename = "account", skip_serializing_if = "Option::is_none")]
        acct: Option<String>,
    },
    /// The Project is outside its own window or the host's, so it starts nothing until
    /// `project-awake`; its running Children go on.
    ProjectAsleep {
        project: String,
    },
    ProjectAwake {
        project: String,
    },
    BackingOff {
        project: String,
    },
    BackingOffEnded {
        project: String,
    },
    DemandChanged {
        project: String,
        research: u64,
        work: u64,
        recover: u64,
        /// Left out when none, so a line with no security Demand is the line it always was.
        #[serde(default, skip_serializing_if = "is_zero")]
        security: u64,
    },
    ProbeFailed {
        project: String,
        /// `exited`, `timed-out` or `undecodable`.
        cause: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        code: Option<i32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        signal: Option<i32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        class: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        time_limit_seconds: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    ProbeRateLimited {
        project: String,
        /// RFC 3339.
        #[serde(skip_serializing_if = "Option::is_none")]
        reset: Option<String>,
        output: String,
    },
    /// The first answer after a probe failed.
    ProbeRecovered {
        project: String,
    },
    /// The first failed sweep after a successful one, or after the program started.
    SweepFailed {
        project: String,
        /// The kept output file; none when the sweep never ran, as with missing credentials.
        #[serde(skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    /// The first successful sweep after a failed one.
    SweepRecovered {
        project: String,
    },
    /// A sweep recorded `issue` as merged after the fact; written each time, before the sweep's
    /// failed or recovered event.
    LateMergeRecorded {
        project: String,
        issue: String,
    },
    /// A PR merged: a Child's settled record said so, or (`late`) a sweep recorded it after the
    /// fact. A late one names no slot, Child or PR: those keys are absent then, not null.
    PrMerged {
        project: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        slot: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        child: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        child_id: Option<String>,
        issue: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        pr_url: Option<String>,
        late: bool,
    },
    /// A Request was taken up to be acted on. `request` is the Request's id: the line's own `id`
    /// names the event.
    RequestAccepted {
        request: String,
        kind: Open<crate::requests::Kind>,
        /// The Project's name.
        target: String,
        origin: Open<crate::requests::Origin>,
    },
    /// A Request was turned away; the other fields are the same as `RequestAccepted`'s. `kind`,
    /// `target` and `origin` are absent only for an unreadable Request: its file gave none of them.
    /// A stale Request carries all three.
    RequestRefused {
        request: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        kind: Option<Open<crate::requests::Kind>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        origin: Option<Open<crate::requests::Origin>>,
        reason: Open<crate::requests::Refusal>,
    },
    /// A Request brought the Project's Backing-off wait to an end now, so its Trial Child starts by
    /// the ordinary rules rather than when the wait would have ended; tells a Trial started by hand
    /// from one started by the wait. `request` is the Request's id.
    TrialBroughtForward {
        project: String,
        request: String,
    },
    /// Katabatic first saw the Project's pause file, or saw its end replaced: pausing again
    /// replaces the end, and a second `paused` records the new one. `made` and `ends` are
    /// `YYYY-MM-DDTHH:MM:SSZ`. `made` and `origin` are absent for a pause file this build could
    /// read the end of but not the rest.
    Paused {
        project: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        made: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        origin: Option<Open<crate::requests::Origin>>,
        ends: String,
    },
    /// The pause file went away before its end. Katabatic only sees the file vanish, so it cannot
    /// say who resumed.
    Resumed {
        project: String,
    },
    /// The pause reached its end. `ends` is the pause's own end, earlier than this event's time for
    /// a pause found already ended when Katabatic started.
    PauseExpired {
        project: String,
        ends: String,
    },
    /// The first request to stop.
    Stopping,
    /// The Applied-build link names a build other than the running one, so the program starts
    /// nothing more and waits to be replaced by it.
    BeganWaitingToReplaceItself {
        /// The build this program runs from.
        running: String,
        /// The build the link names.
        applied: String,
    },
    /// The link names the running build again, so the replacement it waited for is off and the
    /// program starts Children again.
    ReplacementCancelled {
        /// The build this program runs from.
        running: String,
        /// The build the program had been waiting to be replaced by.
        applied: String,
    },
    /// The build the link names could not be started, so the program carries on as itself and
    /// tries again only when the link next moves.
    ReplacementFailed {
        /// The build this program runs from.
        running: String,
        /// The build the program could not be replaced by.
        applied: String,
        /// What went wrong.
        why: String,
    },
    /// A program started by a Handoff: Katabatic was replaced by this build, in the same process.
    Replaced {
        /// The build that handed over.
        old: String,
        /// The build this program runs from.
        new: String,
        /// How many Children crossed the replacement.
        children: u64,
    },
    /// The database queue dropped its oldest entries during an outage, so the history lacks them;
    /// this records the missing span.
    EventsLost {
        /// How many events were dropped.
        count: u64,
        /// RFC 3339: the `at` of the first event dropped.
        from: String,
        /// RFC 3339: the `at` of the last event dropped.
        to: String,
    },
}

/// Why a Project is held, written as the `cause` key followed by that cause's own fields.
///
/// A field added here needs a default; see [`Event`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "cause",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum HeldCause {
    Credentials {
        /// Alternatives of credential names, any one of which would meet the rule.
        need: Vec<Vec<String>>,
        files: Vec<CredentialFile>,
    },
    ForeignClaim {
        issues: Vec<ClaimedIssue>,
        /// `already-in-progress` or `not-katabatic`.
        history: String,
        /// RFC 3339.
        #[serde(skip_serializing_if = "Option::is_none")]
        stamped_at: Option<String>,
    },
    Box,
    /// `reason` is the failed Runtime check's own words.
    Runtime {
        reason: String,
    },
    ModelAccount,
}

/// What ended a hold, written as the `cause` key followed by that cause's own fields.
///
/// A field added here needs a default; see [`Event`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cause", rename_all = "kebab-case")]
pub enum HoldEndedCause {
    Credentials,
    ForeignClaim {
        issues: Vec<ClaimedIssue>,
    },
    /// `reason` is what the Hold said when it began.
    Runtime {
        reason: String,
    },
    /// `output` is the file of the build that passed.
    Box {
        output: String,
    },
}

/// A field added here needs a default; see [`Event`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialFile {
    pub path: String,
    /// `absent`, `unreadable`, `readable-by-other`, `malformed`, `command-failed`,
    /// `command-empty` or `command-timed-out`.
    pub problem: String,
    /// Only for `malformed` and the `command-*` problems; the line of the `_CMD` entry. The
    /// command's output is never reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
}

/// A field added here needs a default; see [`Event`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimedIssue {
    pub kind: String,
    pub issue: String,
}

/// A field added here needs a default; see [`Event`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockedIssue {
    pub issue: String,
    pub blocker: String,
    /// The configured Project that owns the blocker; omitted when none, or more than one, could.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// `open` or `unreadable`.
    pub state: String,
    /// Launcher text, only for `unreadable`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// An event line read back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recorded {
    pub id: String,
    pub at: SystemTime,
    pub event: Event,
}

/// Why a line did not read as an [`Event`]; each keeps the line as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotRead {
    /// Its `event` is a kind this build does not know.
    UnknownKind { kind: String, line: String },
    /// Not JSON, not an event object, a schema other than [`SCHEMA`], a bad `at`, or a known
    /// kind whose fields do not read.
    Unreadable { line: String },
}

#[derive(Deserialize)]
struct ReadLine {
    id: String,
    at: String,
    #[serde(flatten)]
    event: Event,
}

/// Reads one line the Writer made back into the event it was made from.
pub fn read(line: &str) -> Result<Recorded, NotRead> {
    let unreadable = || NotRead::Unreadable {
        line: line.to_owned(),
    };
    let value: serde_json::Value = serde_json::from_str(line).map_err(|_| unreadable())?;
    if value.get("schema").and_then(|schema| schema.as_u64()) != Some(SCHEMA) {
        return Err(unreadable());
    }
    let Some(kind) = value.get("event").and_then(|kind| kind.as_str()) else {
        return Err(unreadable());
    };
    if !kinds().contains(&kind) {
        return Err(NotRead::UnknownKind {
            kind: kind.to_owned(),
            line: line.to_owned(),
        });
    }
    let read = ReadLine::deserialize(value).map_err(|_| unreadable())?;
    let at = parse_rfc3339(&read.at).ok_or_else(unreadable)?;
    Ok(Recorded {
        id: read.id,
        at,
        event: read.event,
    })
}

#[derive(Serialize)]
struct Line<'a> {
    schema: u64,
    id: &'a str,
    at: String,
    #[serde(flatten)]
    event: &'a Event,
}

/// Why `Writer::write` did not leave the line everywhere it goes.
#[derive(Debug)]
pub enum WriteError {
    /// The line could not be made, so it went nowhere.
    Unwritable(io::Error),
    /// The line was made; each target that refused it is `Some`.
    Output {
        database: Option<rusqlite::Error>,
        stdout: Option<io::Error>,
    },
}

/// The most events the database queue holds; past it the oldest are dropped.
const QUEUE_LIMIT: usize = 10_000;

/// An event waiting for the database.
struct Queued {
    id: String,
    /// The event's `at`, kept so a dropped entry can still bound the span that was lost.
    at: String,
    event: Event,
    line: String,
}

/// What the queue's bound has dropped, for the `events-lost` event to report.
struct Lost {
    count: u64,
    /// The `at` of the first and of the last entry dropped.
    from: String,
    to: String,
}

/// Records each event in the Events database and writes it to `out`.
pub struct Writer<W: Write> {
    state_root: PathBuf,
    database_path: PathBuf,
    /// Opened by the first write that can, so a database that cannot be opened costs the run
    /// nothing but its rows. One connection per process: SQLite's locks are the process's own.
    database: Option<rusqlite::Connection>,
    identities: Generator,
    /// Events not yet in the database, with their identities and lines (no newline), in the
    /// order they were made. An entry leaves only when a transaction holding it commits, so a
    /// failed write loses nothing until the queue passes `QUEUE_LIMIT`, when the oldest entry
    /// goes instead; a repeat of one is a no-op by its identity.
    queue: VecDeque<Queued>,
    /// Set by the first entry dropped since the queue was last written.
    lost: Option<Lost>,
    out: W,
    removal: Option<Removal>,
    /// The date log removal last ran for.
    removed: Option<String>,
    /// The latest UTC date an event is known to be in the database for: read at open, then moved
    /// by each line recorded. A later date than this is a day turnover, which prunes the database
    /// and removes old logs.
    last_date: Option<String>,
}

impl<W: Write> Writer<W> {
    /// Absolutizes `state_root` now so a later change of working directory cannot move the database.
    pub fn new(state_root: &Path, out: W) -> io::Result<Self> {
        let state_root = std::path::absolute(state_root)?;
        Ok(Writer {
            database_path: state_root.join(crate::events_database::FILE_NAME),
            state_root,
            database: None,
            identities: Generator::new(),
            queue: VecDeque::new(),
            lost: None,
            out,
            removal: None,
            removed: None,
            last_date: None,
        })
    }

    /// Has the Writer remove old logs, as `removal` says, when an event is written on a later UTC
    /// day than the database's latest, or the database holds none, and at no other time: a restart
    /// on the same day removes none. On that same turnover it removes old events, and the Children
    /// that ended long ago, from the database. Removing a Child's row leaves its log files alone,
    /// and removing log files leaves the row naming them.
    pub fn removing(mut self, removal: Removal) -> Self {
        self.removal = Some(removal);
        self
    }

    /// Writes `event` as of `at` under a new identity: the line joins the database queue, which is
    /// written whole, then goes to the sink, which is flushed. A queue that cannot be written is
    /// kept for the next attempt.
    pub fn write(&mut self, at: SystemTime, event: &Event) -> Result<(), WriteError> {
        // Opened before the identity is made so the seed is in place for the first one; a failure
        // is carried to the line's write, so each line costs one attempt to open.
        let opened = self.database().map(|_| ());
        let id = self.identities.next(at).map_err(WriteError::Unwritable)?;
        self.write_opened(opened, &id, at, event)
    }

    /// Writes `event` under the given identity, so a repeat of the same event is the same event.
    pub fn write_as(&mut self, id: &str, at: SystemTime, event: &Event) -> Result<(), WriteError> {
        let opened = self.database().map(|_| ());
        self.write_opened(opened, id, at, event)
    }

    /// How many events wait for the database.
    pub fn queued(&self) -> usize {
        self.queue.len()
    }

    /// Writes the whole queue, in order, in one transaction; it is emptied only on commit.
    /// Once it commits, what the queue dropped before then is recorded as an `events-lost`.
    pub fn flush(&mut self) -> rusqlite::Result<()> {
        self.flush_queue()?;
        self.record_loss(SystemTime::now());
        Ok(())
    }

    /// Writes the `events-lost` for what the queue has dropped, if anything, through the usual
    /// path so it has an identity, is queued until it lands, and reaches stdout.
    /// `lost` is taken first so the write's own flush finds nothing to record. Errors once the
    /// line is queued are dropped, as it stays queued for the next flush. Earlier ones would lose
    /// the span, but `at` is one the triggering write accepted or is now, so only the OS
    /// randomness behind the identity can fail.
    fn record_loss(&mut self, at: SystemTime) {
        if let Some(lost) = self.lost.take() {
            let _ = self.write(
                at,
                &Event::EventsLost {
                    count: lost.count,
                    from: lost.from,
                    to: lost.to,
                },
            );
        }
    }

    fn flush_queue(&mut self) -> rusqlite::Result<()> {
        if self.queue.is_empty() {
            return Ok(());
        }
        self.database()?;
        let db = self.database.as_mut().expect("opened above");
        let tx = db.transaction()?;
        for entry in &self.queue {
            events_database::insert_event(&tx, &entry.id, &entry.at, &entry.event, &entry.line)?;
        }
        tx.commit()?;
        self.queue.clear();
        Ok(())
    }

    /// The body of a write, given the outcome of opening the database for this line.
    fn write_opened(
        &mut self,
        opened: rusqlite::Result<()>,
        id: &str,
        at: SystemTime,
        event: &Event,
    ) -> Result<(), WriteError> {
        let (Some(stamp), Some(date)) = (rfc3339(at), date(at)) else {
            return Err(WriteError::Unwritable(io::Error::new(
                io::ErrorKind::InvalidInput,
                "event time is before the Unix epoch",
            )));
        };
        let mut line = serde_json::to_vec(&Line {
            schema: SCHEMA,
            id,
            at: stamp.clone(),
            event,
        })
        .map_err(|e| WriteError::Unwritable(io::Error::other(e)))?;
        line.push(b'\n');

        // A target that cannot be written still leaves the line on the others.
        let text = std::str::from_utf8(&line[..line.len() - 1])
            .map_err(|e| WriteError::Unwritable(io::Error::other(e)))?;
        if self.queue.len() >= QUEUE_LIMIT
            && let Some(dropped) = self.queue.pop_front()
        {
            let lost = self.lost.get_or_insert_with(|| Lost {
                count: 0,
                from: dropped.at.clone(),
                to: String::new(),
            });
            lost.count += 1;
            lost.to = dropped.at;
        }
        self.queue.push_back(Queued {
            id: id.to_owned(),
            at: stamp,
            event: event.clone(),
            line: text.to_owned(),
        });
        let database = opened.and_then(|()| self.flush_queue()).err();
        // Before the prune moves `last_date`, and whether or not the line reached the database.
        self.remove_on_new_day(at, &date);
        if database.is_none() {
            self.prune_on_new_day(at, &date);
        }
        let stdout = self
            .out
            .write_all(&line)
            .and_then(|()| self.out.flush())
            .err();
        // After the triggering event's own stdout line, so stdout stays in identity order.
        if database.is_none() {
            self.record_loss(at);
        }
        match (database, stdout) {
            (None, None) => Ok(()),
            (database, stdout) => Err(WriteError::Output { database, stdout }),
        }
    }

    /// Prunes the database when `date` is later than any recorded so far. An empty database has
    /// nothing to prune. A failure is reported and costs the line nothing.
    fn prune_on_new_day(&mut self, at: SystemTime, date: &str) {
        let Some(last) = self.last_date.as_deref() else {
            self.last_date = Some(date.to_owned());
            return;
        };
        if date <= last {
            return;
        }
        self.last_date = Some(date.to_owned());
        let cutoff =
            |age: Option<Duration>| age.and_then(|age| at.checked_sub(age)).and_then(rfc3339);
        let removal = self.removal.as_ref();
        let events_before = cutoff(removal.and_then(|removal| removal.events));
        let children_before = cutoff(removal.and_then(|removal| removal.children));
        if events_before.is_none() && children_before.is_none() {
            return;
        }
        let Some(db) = self.database.as_mut() else {
            return;
        };
        let cutoffs = events_database::Cutoffs {
            events_before: events_before.as_deref(),
            children_before: children_before.as_deref(),
        };
        if let Err(error) = events_database::prune(db, &cutoffs) {
            eprintln!("katabatic: cannot remove old history: {error}");
        }
    }

    /// The connection, opened if need be. Opening is the one moment the database is read: the
    /// identities are seeded from its greatest, so their order holds across a Handoff's `exec`.
    /// A seed that cannot be read leaves the clock alone to order them.
    fn database(&mut self) -> rusqlite::Result<&mut rusqlite::Connection> {
        if self.database.is_none() {
            let db = events_database::open(&self.database_path)?;
            if let Ok(Some(greatest)) = events_database::greatest_id(&db) {
                self.identities.seed(&greatest);
            }
            self.last_date = events_database::latest_date(&db).ok().flatten();
            self.database = Some(db);
        }
        Ok(self.database.as_mut().expect("opened above"))
    }

    /// Removes old logs once per date, on a day turnover (see `removing`). A database that keeps
    /// failing never moves `last_date`, so `removed` holds it to one removal a date.
    fn remove_on_new_day(&mut self, at: SystemTime, date: &str) {
        let turned_over = self.last_date.as_deref().is_none_or(|last| date > last);
        if !turned_over || self.removed.as_deref() == Some(date) {
            return;
        }
        if let Some(removal) = &self.removal {
            for (path, error) in removal::run(&self.state_root, at, removal) {
                eprintln!("katabatic: cannot remove {}: {error}", path.display());
            }
            self.removed = Some(date.to_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn kinds_come_from_the_type_in_its_order() {
        let kinds = kinds();
        assert_eq!(kinds.first(), Some(&"child-started"));
        assert_eq!(kinds.get(1), Some(&"child-adopted"));
        assert_eq!(kinds.last(), Some(&"events-lost"));
        assert!(kinds.contains(&"waiting-out-a-limit-ended"));
        assert!(!kinds.contains(&"nonsense"));
    }

    #[test]
    fn a_kind_is_named_by_its_variant() {
        assert_eq!(kind!(Stopping), "stopping");
        assert_eq!(kind!(PrMerged), "pr-merged");
        assert_eq!(kind!(WaitingOutALimitEnded), "waiting-out-a-limit-ended");
        assert_eq!(
            kind!(LeftoverChildAskedToStop),
            "leftover-child-asked-to-stop"
        );
    }

    #[test]
    #[should_panic(expected = "no kind for")]
    fn a_name_no_variant_has_is_refused() {
        kind_named("NotAVariant");
    }
    #[test]
    fn a_time_is_written_as_rfc_3339_in_utc_to_the_whole_second() {
        let at = |secs, nanos| UNIX_EPOCH + Duration::new(secs, nanos);
        assert_eq!(rfc3339(at(0, 0)), Some("1970-01-01T00:00:00Z".into()));
        assert_eq!(
            rfc3339(at(1_782_036_000, 999_999_999)),
            Some("2026-06-21T10:00:00Z".into())
        );
        // A leap day, and a year boundary.
        assert_eq!(
            rfc3339(at(951_782_400, 0)),
            Some("2000-02-29T00:00:00Z".into())
        );
        assert_eq!(
            rfc3339(at(1_767_225_599, 0)),
            Some("2025-12-31T23:59:59Z".into())
        );
        assert_eq!(rfc3339(UNIX_EPOCH - Duration::from_secs(1)), None);
    }

    #[test]
    fn a_refused_request_names_its_reason_beside_the_request() {
        use crate::requests::Refusal;
        let line = |reason: Refusal| {
            serde_json::to_string(&Event::RequestRefused {
                request: "r1".into(),
                kind: Some(crate::requests::Kind::CheckNow.into()),
                target: Some("demo".into()),
                origin: Some(
                    crate::requests::Origin::Cli {
                        user: "alice".into(),
                    }
                    .into(),
                ),
                reason: reason.into(),
            })
            .unwrap()
        };
        assert_eq!(
            line(Refusal::NoSuchProject),
            r#"{"event":"request-refused","request":"r1","kind":"check-now","target":"demo","origin":{"via":"cli","user":"alice"},"reason":"no-such-project"}"#
        );
        for (reason, word) in [
            (Refusal::Disabled, "disabled"),
            (Refusal::Asleep, "asleep"),
            (Refusal::RateLimited, "rate-limited"),
            (Refusal::Stale, "stale"),
            (Refusal::Unreadable, "unreadable"),
            (Refusal::NoSuchChild, "no-such-child"),
            (Refusal::Paused, "paused"),
        ] {
            assert!(line(reason).ends_with(&format!(r#""reason":"{word}"}}"#)));
        }
    }

    #[test]
    fn an_unreadable_request_is_refused_without_the_fields_its_file_did_not_give() {
        let line = serde_json::to_string(&Event::RequestRefused {
            request: "r1".into(),
            kind: None,
            target: None,
            origin: None,
            reason: crate::requests::Refusal::Unreadable.into(),
        })
        .unwrap();
        assert_eq!(
            line,
            r#"{"event":"request-refused","request":"r1","reason":"unreadable"}"#
        );
    }

    #[test]
    fn an_accepted_request_names_its_id_kind_target_and_origin() {
        let event = Event::RequestAccepted {
            request: "01945f2c-0000-7000-8000-00000000000a".into(),
            kind: crate::requests::Kind::CheckNow.into(),
            target: "demo".into(),
            origin: crate::requests::Origin::Cli {
                user: "alice".into(),
            }
            .into(),
        };
        assert_eq!(
            serde_json::to_string(&event).unwrap(),
            r#"{"event":"request-accepted","request":"01945f2c-0000-7000-8000-00000000000a","kind":"check-now","target":"demo","origin":{"via":"cli","user":"alice"}}"#
        );
    }

    #[test]
    fn a_trial_brought_forward_names_the_project_and_the_request() {
        let event = Event::TrialBroughtForward {
            project: "demo".into(),
            request: "r1".into(),
        };
        assert_eq!(
            serde_json::to_string(&event).unwrap(),
            r#"{"event":"trial-brought-forward","project":"demo","request":"r1"}"#
        );
    }

    #[test]
    fn a_pause_is_recorded_with_its_made_origin_and_end() {
        let paused = Event::Paused {
            project: "demo".into(),
            made: Some("2026-01-02T03:00:00Z".into()),
            origin: Some(
                crate::requests::Origin::Cli {
                    user: "alice".into(),
                }
                .into(),
            ),
            ends: "2026-01-02T05:00:00Z".into(),
        };
        assert_eq!(
            serde_json::to_string(&paused).unwrap(),
            r#"{"event":"paused","project":"demo","made":"2026-01-02T03:00:00Z","origin":{"via":"cli","user":"alice"},"ends":"2026-01-02T05:00:00Z"}"#
        );
        let partial = Event::Paused {
            project: "demo".into(),
            made: None,
            origin: None,
            ends: "2026-01-02T05:00:00Z".into(),
        };
        assert_eq!(
            serde_json::to_string(&partial).unwrap(),
            r#"{"event":"paused","project":"demo","ends":"2026-01-02T05:00:00Z"}"#
        );
    }

    #[test]
    fn a_resume_names_only_the_project() {
        let event = Event::Resumed {
            project: "demo".into(),
        };
        assert_eq!(
            serde_json::to_string(&event).unwrap(),
            r#"{"event":"resumed","project":"demo"}"#
        );
    }

    #[test]
    fn a_pause_expiry_carries_the_pauses_own_end() {
        let event = Event::PauseExpired {
            project: "demo".into(),
            ends: "2026-01-02T05:00:00Z".into(),
        };
        assert_eq!(
            serde_json::to_string(&event).unwrap(),
            r#"{"event":"pause-expired","project":"demo","ends":"2026-01-02T05:00:00Z"}"#
        );
    }
}
