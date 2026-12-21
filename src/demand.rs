//! Asking a Project's launcher how much Demand it has.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;

use crate::launch::{self, Host, Project, Report, Run};

pub const DEFAULT_TIME_LIMIT: Duration = Duration::from_secs(120);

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
}

#[derive(Debug, Clone, PartialEq)]
pub enum Cause {
    Exited {
        code: Option<i32>,
        signal: Option<i32>,
    },
}

#[derive(Deserialize)]
struct Record {
    v: u64,
    kinds: Option<Kinds>,
    error: Option<serde_json::Value>,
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
            // Held and TimedOut have no Cause yet; they are not reported.
            let Ok(Report::Exited {
                project,
                code,
                signal,
            }) = rx.recv()
            else {
                return;
            };
            let record = fs::read_to_string(&path)
                .ok()
                .and_then(|text| decode(&text));
            let reading = match record {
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
                _ => Reading::CouldNotAsk {
                    project,
                    cause: Cause::Exited { code, signal },
                    output: Some(path),
                },
            };
            let _ = readings.send(reading);
        });
        Ok(Probe::Started)
    }
}

/// Stdout and stderr share one file, so the record is the last line that parses as one.
fn decode(text: &str) -> Option<Record> {
    text.lines()
        .rev()
        .find_map(|line| serde_json::from_str(line).ok())
}
