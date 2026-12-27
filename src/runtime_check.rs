//! Runs a Project's launcher's `doctor --runtime-only` check, outside any Slot.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;

use crate::launch::{self, Host, Project, Report, Run};
use crate::schedule::StateDirectory;
use crate::state_root;

pub const DEFAULT_TIME_LIMIT: Duration = Duration::from_secs(2 * 60);

/// Keeps names unique when the wall clock repeats a stamp (it can step back) onto a kept file.
static SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// What a check came to. `output` is kept for every result, a pass included.
#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeChecked {
    pub project: String,
    pub output: PathBuf,
    pub result: Outcome,
}

/// Every variant but `Passed` is a failed check: `Failed`, `TimedOut` and `NoResult` all count
/// as failure.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Passed,
    Failed {
        rows: Vec<FailingRow>,
    },
    /// Ended at the limit; the output file is the only reason left.
    TimedOut {
        time_limit: Duration,
    },
    /// The launcher ended without a readable verdict, or one that contradicts its exit; the
    /// output file is the reason.
    NoResult,
}

/// A row the launcher judged `fail`, its text as the launcher wrote it.
#[derive(Debug, Clone, PartialEq)]
pub struct FailingRow {
    pub name: String,
    pub output: String,
    pub remedy: String,
}

/// Asks the Project's launcher to run `doctor --runtime-only`, with
/// `--require-cgroup-delegation` when `require_delegation`. Like `box_build::build`, the launcher
/// gets no credentials and no Nix on its `PATH`, and no Secrets file is read. The outcome arrives
/// as one message on `reports`; what the launch found or made of the state directory goes at once
/// to `directories`.
pub fn check(
    host: &Host,
    project: &Project,
    require_delegation: bool,
    time_limit: Duration,
    reports: Sender<RuntimeChecked>,
    directories: Sender<(String, StateDirectory)>,
) -> io::Result<()> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let output = format!("katabatic-runtime-check-{nanos}-{sequence}.log");
    let path = state_root::project_dir(&host.state_root, &project.name).join(&output);
    let mut args = vec!["doctor".to_string(), "--runtime-only".to_string()];
    if require_delegation {
        args.push("--require-cgroup-delegation".into());
    }
    let (tx, rx) = mpsc::channel();
    let started = launch::start_uncredentialed(
        host,
        project,
        Run {
            args,
            time_limit,
            output: Some(output),
            env: BTreeMap::new(),
            report_pipe: None,
        },
        &[],
        tx,
    );
    if let Err(error) = started {
        // The state directory is reported before the spawn, so a failed spawn can leave it behind.
        for report in rx.try_iter() {
            if let Report::StateDirectory { project, directory } = report {
                let _ = directories.send((project, directory));
            }
        }
        return Err(error);
    }
    thread::spawn(move || {
        for report in rx {
            if let Report::StateDirectory { project, directory } = report {
                let _ = directories.send((project, directory));
                continue;
            }
            if let Some(checked) = checked_for(report, &path) {
                let _ = reports.send(checked);
                return;
            }
        }
    });
    Ok(())
}

/// `None` for a report that is not the check's answer.
fn checked_for(report: Report, path: &Path) -> Option<RuntimeChecked> {
    let (project, result) = match report {
        Report::Exited { project, code, .. } => (project, decode(path, code == Some(0))),
        Report::TimedOut {
            project,
            time_limit,
        } => (project, Outcome::TimedOut { time_limit }),
        // start_uncredentialed reads no Secrets file, so nothing can hold the check.
        Report::Held { project, .. } => (project, Outcome::NoResult),
        Report::StateDirectory { .. } => return None,
    };
    Some(RuntimeChecked {
        project,
        output: path.to_path_buf(),
        result,
    })
}

#[derive(Deserialize)]
struct Document {
    v: u64,
    pass: bool,
    rows: Vec<Row>,
}

#[derive(Deserialize)]
struct Row {
    name: String,
    outcome: String,
    output: String,
    remedy: String,
}

/// Stdout and stderr share the kept file, so the verdict is the last line that is a document,
/// not the whole file.
fn decode(path: &Path, exited_zero: bool) -> Outcome {
    let Ok(bytes) = fs::read(path) else {
        return Outcome::NoResult;
    };
    let text = String::from_utf8_lossy(&bytes);
    let document = text
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str::<Document>(line).ok())
        .filter(|document| document.v == 1);
    match document {
        Some(document) if document.pass && exited_zero => Outcome::Passed,
        Some(document) if !document.pass => Outcome::Failed {
            rows: document
                .rows
                .into_iter()
                .filter(|row| row.outcome == "fail")
                .map(|row| FailingRow {
                    name: row.name,
                    output: row.output,
                    remedy: row.remedy,
                })
                .collect(),
        },
        _ => Outcome::NoResult,
    }
}
