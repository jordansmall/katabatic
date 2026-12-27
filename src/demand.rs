//! Asking a Project's launcher how much Demand it has.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;

use crate::launch::{self, Credentials, Host, Project, Report, Run, Signaller};
use crate::schedule;
use crate::secrets::FileProblem;
use crate::state_root;

pub const DEFAULT_TIME_LIMIT: Duration = Duration::from_secs(120);

/// spindrift's `DemandRateLimited` exit code.
const RATE_LIMITED_EXIT: i32 = 4;

/// At most one probe runs per Project; the in-flight set is keyed by Project name.
#[derive(Default)]
pub struct Prober {
    running: Running,
    /// Keeps names unique when the wall clock repeats a stamp (it can step back) onto a kept file.
    sequence: AtomicU64,
}

/// The in-flight launchers by Project; the handle is there once the launcher has started.
type Running = Arc<Mutex<BTreeMap<String, Option<Signaller>>>>;

/// Clears a Project's in-flight entry when dropped, so no path (an `Err` from
/// `launch::start`, a panicking forwarder) can leave it stuck.
struct InFlight {
    running: Running,
    project: String,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.project);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    Started,
    AlreadyRunning,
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

impl Prober {
    pub fn new() -> Prober {
        Prober::default()
    }

    pub fn probe(
        &self,
        host: &Host,
        project: &Project,
        time_limit: Duration,
        credentials: Credentials,
        readings: Sender<Reading>,
    ) -> io::Result<Probe> {
        match self
            .running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(project.name.clone())
        {
            Entry::Occupied(_) => return Ok(Probe::AlreadyRunning),
            Entry::Vacant(slot) => slot.insert(None),
        };
        let in_flight = InFlight {
            running: Arc::clone(&self.running),
            project: project.name.clone(),
        };
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let sequence = self.sequence.fetch_add(1, Ordering::Relaxed);
        let output = format!("katabatic-demand-{nanos}-{sequence}.log");
        let path = state_root::project_dir(&host.state_root, &project.name).join(&output);
        let (tx, rx) = mpsc::channel();
        let signaller = launch::start(
            host,
            project,
            Run {
                args: vec![
                    "demand".into(),
                    "--include-stranded".into(),
                    "--answer-cache".into(),
                ],
                time_limit,
                output: Some(output),
                env: BTreeMap::new(),
                report_pipe: None,
            },
            credentials,
            tx,
        );
        let signaller = match signaller {
            Ok(signaller) => signaller,
            Err(error) => {
                // The directory may already be created and stamped; the core must still hear it.
                for report in rx.try_iter() {
                    forward_state_directory(report, &readings);
                }
                return Err(error);
            }
        };
        // Absent when the launcher was already reaped and the entry cleared.
        if let Some(slot) = self
            .running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get_mut(&project.name)
        {
            *slot = Some(signaller);
        }
        thread::spawn(move || {
            for report in rx {
                let Some(report) = forward_state_directory(report, &readings) else {
                    continue;
                };
                if let Some(reading) = reading_for(report, path.clone()) {
                    // Before the send, so a core that re-probes on a reading is never refused.
                    drop(in_flight);
                    let _ = readings.send(reading);
                    return;
                }
            }
        });
        Ok(Probe::Started)
    }

    /// Ends every probe still running, launcher and process group, as its time limit would. Each
    /// is still reaped and still reports, so a caller that stops listening to readings counts them
    /// out by the report.
    pub fn end_all(&self) {
        for signaller in self
            .running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .flatten()
        {
            signaller.end_group();
        }
    }
}

/// Hands a state directory report to the core; any other report is given back.
fn forward_state_directory(report: Report, readings: &Sender<Reading>) -> Option<Report> {
    match report {
        Report::StateDirectory { project, directory } => {
            let _ = readings.send(Reading::StateDirectory { project, directory });
            None
        }
        other => Some(other),
    }
}

/// `None` for a report that is not the probe's answer.
fn reading_for(report: Report, path: PathBuf) -> Option<Reading> {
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
                output: Some(path),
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
    let record = fs::read_to_string(&path)
        .ok()
        .and_then(|text| decode(&text));
    Some(match record {
        Some(Record {
            v: 1,
            kinds: Some(kinds),
            error: None,
        }) if code == Some(0) => {
            let _ = fs::remove_file(&path);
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
                output: path,
            }
        }
        // Exit 0 promised an answer; one we cannot read is not an empty queue.
        _ if code == Some(0) => Reading::CouldNotAsk {
            project,
            cause: Cause::Undecodable,
            output: Some(path),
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
            output: Some(path),
        },
    })
}

/// Stdout and stderr share one file, so the record is the last line that parses as one.
fn decode(text: &str) -> Option<Record> {
    text.lines()
        .rev()
        .find_map(|line| serde_json::from_str(line).ok())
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
