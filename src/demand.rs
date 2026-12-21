//! Asking a Project's launcher how much Demand it has.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;

use crate::launch::{self, Host, Project, Report, Run};
use crate::secrets::FileProblem;

pub const DEFAULT_TIME_LIMIT: Duration = Duration::from_secs(120);

/// spindrift's `DemandRateLimited` exit code.
const RATE_LIMITED_EXIT: i32 = 4;

#[derive(Default)]
pub struct Prober {}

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
}

#[derive(Debug, Clone, PartialEq)]
pub enum Cause {
    Exited {
        code: Option<i32>,
        signal: Option<i32>,
    },
    TimedOut {
        time_limit: Duration,
    },
    /// Exited 0 but left no version 1 record with counts.
    Undecodable,
    /// Nothing was started; names and paths only, never a value.
    Held {
        missing: Vec<String>,
        files: Vec<(PathBuf, FileProblem)>,
    },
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
    reset: Option<String>,
}

#[derive(Deserialize)]
struct Kinds {
    work: Kind,
    research: Kind,
    recover: Kind,
}

#[derive(Deserialize)]
struct Kind {
    ready: u64,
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
        readings: Sender<Reading>,
    ) -> io::Result<Probe> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let output = format!("katabatic-demand-{nanos}.log");
        let path = launch::state_dir(host, &project.name).join(&output);
        let (tx, rx) = mpsc::channel();
        launch::start(
            host,
            project,
            Run {
                args: vec!["demand".into(), "--include-stranded".into()],
                time_limit,
                output: Some(output),
            },
            tx,
        )?;
        thread::spawn(move || {
            if let Ok(report) = rx.recv() {
                let _ = readings.send(reading_for(report, path));
            }
        });
        Ok(Probe::Started)
    }
}

fn reading_for(report: Report, path: PathBuf) -> Reading {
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
            return Reading::CouldNotAsk {
                project,
                cause: Cause::TimedOut { time_limit },
                output: Some(path),
            };
        }
        Report::Held {
            project,
            missing,
            files,
        } => {
            return Reading::CouldNotAsk {
                project,
                cause: Cause::Held { missing, files },
                output: None,
            };
        }
    };
    let record = fs::read_to_string(&path)
        .ok()
        .and_then(|text| decode(&text));
    match record {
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
        _ => Reading::CouldNotAsk {
            project,
            cause: Cause::Exited { code, signal },
            output: Some(path),
        },
    }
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
        || !(1..=31).contains(&day)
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
