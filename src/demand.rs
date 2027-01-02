//! Asking a Project's launcher how much Demand it has.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;

use crate::errand::{Errand, Read, Replacement};
use crate::launch::Report;
use crate::schedule;
use crate::secrets::FileProblem;

pub const DEFAULT_TIME_LIMIT: Duration = Duration::from_secs(120);

/// spindrift's `DemandRateLimited` exit code.
const RATE_LIMITED_EXIT: i32 = 4;

/// The probe as an Errand: at most one per Project, and a replacement ends it early.
pub struct AskForDemand;

impl Errand for AskForDemand {
    type Message = Reading;
    const LOG: &'static str = "demand";
    const REPLACEMENT: Replacement = Replacement::EndsEarly;

    fn args(&self) -> Vec<String> {
        vec![
            "demand".into(),
            "--include-stranded".into(),
            "--answer-cache".into(),
        ]
    }

    fn read(&self, report: Report, output: &Path) -> Read<Reading> {
        let reading = match report {
            Report::StateDirectory { project, directory } => {
                Reading::StateDirectory { project, directory }
            }
            other => match reading_for(other, output) {
                Some(reading) => reading,
                None => return Read::Nothing,
            },
        };
        if reading.is_answer() {
            Read::Answer(reading)
        } else {
            Read::Before(reading)
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Reading {
    Counts {
        project: String,
        work: u64,
        research: u64,
        recover: u64,
        /// One entry per issue-backed kind, research and work.
        in_progress: BTreeMap<schedule::Kind, schedule::InProgress>,
        /// Issues waiting on an External blocker.
        held: Vec<Held>,
        /// Issues waiting on a blocker on the Project's own route.
        held_on_route: u64,
        /// One entry per enabled Security source; empty from a launcher that predates them.
        security: Vec<SecuritySource>,
    },
    CouldNotAsk {
        project: String,
        cause: Cause,
        output: Option<PathBuf>,
    },
    /// The launcher refused because the tracker is rate limited. Not a successful
    /// run, so its output is kept.
    RateLimited {
        project: String,
        reset: Option<SystemTime>,
        output: PathBuf,
    },
    /// What the probe's start found of the Project's state directory. Not an answer: it comes
    /// before one, and the probe is still running.
    StateDirectory {
        project: String,
        directory: schedule::StateDirectory,
    },
}

impl Reading {
    /// Whether this reading ends the probe. A state directory report comes before the answer.
    pub fn is_answer(&self) -> bool {
        !matches!(self, Reading::StateDirectory { .. })
    }
}

/// An issue waiting on an External blocker.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Held {
    pub issue: String,
    pub blocker: String,
    pub state: BlockerState,
    /// Spindrift's lookup error as reported; it sends one only for an unreadable blocker.
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BlockerState {
    Open,
    Unreadable,
}

/// One enabled Security source as the launcher read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecuritySource {
    pub name: String,
    pub state: SecurityState,
}

impl SecuritySource {
    pub fn is_due(&self) -> bool {
        self.state == SecurityState::Due
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecurityState {
    Due,
    /// `next_due` is `None` when only a tip move lifts it.
    NotDue {
        next_due: Option<SystemTime>,
    },
    /// Neither Demand nor a failed probe.
    Unreadable {
        reason: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Cause {
    Exited {
        code: Option<i32>,
        signal: Option<i32>,
        /// The error the launcher's last record carried, when it left one.
        error: Option<LauncherError>,
    },
    TimedOut {
        time_limit: Duration,
    },
    /// Exited 0 but left no version 1 record with counts.
    Undecodable,
    /// Nothing was started; names and paths only, never a value.
    Held {
        missing: Vec<Vec<String>>,
        files: Vec<(PathBuf, FileProblem)>,
    },
}

/// The launcher's own words, as printed in its error record.
#[derive(Debug, Clone, PartialEq)]
pub struct LauncherError {
    pub class: String,
    pub message: String,
}

#[derive(Deserialize)]
struct Record {
    v: u64,
    kinds: Option<Kinds>,
    error: Option<DemandError>,
}

#[derive(Deserialize)]
struct DemandError {
    class: String,
    #[serde(default)]
    message: String,
    reset: Option<String>,
}

#[derive(Deserialize)]
struct Kinds {
    work: WorkKind,
    research: Kind,
    recover: Kind,
    /// Absent from an older spindrift.
    #[serde(default, deserialize_with = "lenient_security")]
    security: Vec<SecurityEntry>,
}

/// A null or malformed section, or an entry that does not decode, must not lose the Demand of
/// every other kind: such a source is skipped.
fn lenient_security<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<SecurityEntry>, D::Error> {
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    let Some(serde_json::Value::Array(entries)) = value else {
        return Ok(Vec::new());
    };
    Ok(entries
        .into_iter()
        .filter_map(|entry| serde_json::from_value(entry).ok())
        .collect())
}

#[derive(Deserialize)]
struct SecurityEntry {
    name: String,
    #[serde(default)]
    due: bool,
    next_due: Option<String>,
    #[serde(default)]
    unreadable: bool,
    reason: Option<String>,
}

impl From<SecurityEntry> for SecuritySource {
    fn from(entry: SecurityEntry) -> Self {
        let state = if entry.unreadable {
            SecurityState::Unreadable {
                reason: entry.reason,
            }
        } else if entry.due {
            SecurityState::Due
        } else {
            SecurityState::NotDue {
                next_due: entry.next_due.as_deref().and_then(parse_instant),
            }
        };
        SecuritySource {
            name: entry.name,
            state,
        }
    }
}

#[derive(Deserialize)]
struct Kind {
    ready: u64,
    #[serde(default)]
    in_progress: Groups,
}

#[derive(Deserialize)]
struct WorkKind {
    ready: u64,
    #[serde(default)]
    in_progress: Groups,
    #[serde(default)]
    held_on_route: u64,
    #[serde(default)]
    held: Vec<Held>,
}

/// spindrift's names for the groups of in-progress issues.
#[derive(Deserialize, Default)]
struct Groups {
    #[serde(default)]
    unmarked: Vec<String>,
    #[serde(default)]
    marked_locked: Vec<String>,
    #[serde(default)]
    marked_free: Vec<String>,
}

impl From<Groups> for schedule::InProgress {
    fn from(groups: Groups) -> Self {
        schedule::InProgress {
            untraced: groups.unmarked,
            live: groups.marked_locked,
            stranded: groups.marked_free,
        }
    }
}

/// `None` for a report that is not the probe's answer.
fn reading_for(report: Report, path: &Path) -> Option<Reading> {
    let (project, code, signal) = match report {
        Report::Exited {
            project,
            code,
            signal,
        } => (project, code, signal),
        Report::TimedOut {
            project,
            time_limit,
        } => {
            return Some(Reading::CouldNotAsk {
                project,
                cause: Cause::TimedOut { time_limit },
                output: Some(path.to_path_buf()),
            });
        }
        Report::Held {
            project,
            missing,
            files,
        } => {
            return Some(Reading::CouldNotAsk {
                project,
                cause: Cause::Held { missing, files },
                output: None,
            });
        }
        Report::StateDirectory { .. } => return None,
    };
    let record = fs::read_to_string(path).ok().and_then(|text| decode(&text));
    Some(match record {
        Some(Record {
            v: 1,
            kinds: Some(kinds),
            error: None,
        }) if code == Some(0) => {
            let _ = fs::remove_file(path);
            Reading::Counts {
                project,
                work: kinds.work.ready,
                research: kinds.research.ready,
                recover: kinds.recover.ready,
                in_progress: BTreeMap::from([
                    (schedule::Kind::Research, kinds.research.in_progress.into()),
                    (schedule::Kind::Work, kinds.work.in_progress.into()),
                ]),
                held: kinds.work.held,
                held_on_route: kinds.work.held_on_route,
                security: kinds.security.into_iter().map(Into::into).collect(),
            }
        }
        Some(Record {
            v: 1,
            error: Some(error),
            ..
        }) if code == Some(RATE_LIMITED_EXIT) && error.class == "rate_limited" => {
            Reading::RateLimited {
                project,
                reset: error.reset.as_deref().and_then(parse_reset),
                output: path.to_path_buf(),
            }
        }
        // Exit 0 promised an answer; one we cannot read is not an empty queue.
        _ if code == Some(0) => Reading::CouldNotAsk {
            project,
            cause: Cause::Undecodable,
            output: Some(path.to_path_buf()),
        },
        record => Reading::CouldNotAsk {
            project,
            cause: Cause::Exited {
                code,
                signal,
                error: record
                    .filter(|record| record.v == 1)
                    .and_then(|record| record.error)
                    .map(|error| LauncherError {
                        class: error.class,
                        message: error.message,
                    }),
            },
            output: Some(path.to_path_buf()),
        },
    })
}

/// Stdout and stderr share one file, so the record is the last line that parses as one.
fn decode(text: &str) -> Option<Record> {
    text.lines()
        .rev()
        .find_map(|line| serde_json::from_str(line).ok())
}

/// An RFC 3339 UTC instant, fraction dropped. Anything else, such as `on_tip_move`, is no instant.
fn parse_instant(text: &str) -> Option<SystemTime> {
    match text.split_once('.') {
        Some((whole, fraction)) => {
            let digits = fraction.strip_suffix('Z')?;
            if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            parse_reset(&format!("{whole}Z"))
        }
        None => parse_reset(text),
    }
}

/// spindrift writes `reset` as `time.RFC3339` of a UTC time: `YYYY-MM-DDTHH:MM:SSZ`.
fn parse_reset(text: &str) -> Option<SystemTime> {
    let b = text.as_bytes();
    if b.len() != 20
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
        || b[19] != b'Z'
    {
        return None;
    }
    let field = |range: std::ops::Range<usize>| -> Option<i64> {
        let digits = &text[range];
        digits
            .bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| digits.parse().ok())?
    };
    let (year, month, day) = (field(0..4)?, field(5..7)?, field(8..10)?);
    let (hour, minute, second) = (field(11..13)?, field(14..16)?, field(17..19)?);
    if !(1..=12).contains(&month)
        || !(1..=days_in_month(year, month)).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    // Days from civil (Howard Hinnant), shifting the year to start in March.
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + hour * 3_600 + minute * 60 + second;
    u64::try_from(secs)
        .ok()
        .map(|s| UNIX_EPOCH + Duration::from_secs(s))
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}
