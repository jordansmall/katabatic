//! Asking a Project's launcher to run spindrift's late-merge sweep.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::launch::{self, Host, Project, Report, Run};
use crate::secrets::FileProblem;

pub const DEFAULT_TIME_LIMIT: Duration = Duration::from_secs(300);

/// At most one sweep runs per Project, in a set of its own so a probe and a
/// sweep for one Project can run together.
#[derive(Default)]
pub struct Sweeper {
    running: Arc<Mutex<BTreeSet<String>>>,
    /// Keeps names unique when the wall clock repeats a stamp (it can step back) onto a kept file.
    sequence: AtomicU64,
}

/// Clears a Project's in-flight entry when dropped, so no path (an `Err` from
/// `launch::start`, a panicking forwarder) can leave it stuck.
struct InFlight {
    running: Arc<Mutex<BTreeSet<String>>>,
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
pub enum Sweep {
    Started,
    AlreadyRunning,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Swept {
    Swept {
        project: String,
        skipped_logs: Vec<String>,
    },
    Failed {
        project: String,
        cause: Cause,
        output: Option<PathBuf>,
        skipped_logs: Vec<String>,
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
    /// Nothing was started; names and paths only, never a value.
    MissingCredentials {
        missing: Vec<Vec<String>>,
        files: Vec<(PathBuf, FileProblem)>,
    },
}

impl Sweeper {
    pub fn new() -> Sweeper {
        Sweeper::default()
    }

    pub fn sweep(
        &self,
        host: &Host,
        project: &Project,
        time_limit: Duration,
        reports: Sender<Swept>,
    ) -> io::Result<Sweep> {
        let inserted = self
            .running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(project.name.clone());
        if !inserted {
            return Ok(Sweep::AlreadyRunning);
        }
        let in_flight = InFlight {
            running: Arc::clone(&self.running),
            project: project.name.clone(),
        };
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let sequence = self.sequence.fetch_add(1, Ordering::Relaxed);
        let output = format!("katabatic-late-merge-sweep-{nanos}-{sequence}.log");
        let path = launch::state_dir(host, &project.name).join(&output);
        let (tx, rx) = mpsc::channel();
        launch::start(
            host,
            project,
            Run {
                args: vec!["late-merges".into()],
                time_limit,
                output: Some(output),
                env: BTreeMap::new(),
                report_pipe: None,
            },
            tx,
        )?;
        thread::spawn(move || {
            let outcome = rx
                .iter()
                .find(|r| !matches!(r, Report::StateDirectory { .. }));
            if let Some(report) = outcome {
                let swept = swept_for(report, path);
                // Before the send, so a core that sweeps again on a message is never refused.
                drop(in_flight);
                let _ = reports.send(swept);
            }
        });
        Ok(Sweep::Started)
    }
}

/// Mirrors spindrift's `fmt.Fprintf(warn, "    ?? skipping unreadable log: %s\n", msg)`
/// (cmd/launcher/internal/settle/latemerge.go at the pinned rev). The message
/// text is not fixed, so everything after the marker is kept, with control
/// characters replaced: any line with the marker is carried, whatever wrote it.
fn skipped_logs(path: &Path) -> Vec<String> {
    const MARKER: &str = "?? skipping unreadable log: ";
    let Ok(file) = File::open(path) else {
        return vec![];
    };
    // Lines, not the whole file: a runaway sweep's output is never held in memory at once.
    BufReader::new(file)
        .split(b'\n')
        .map_while(Result::ok)
        .filter_map(|bytes| {
            let line = String::from_utf8_lossy(&bytes);
            let message = line.trim_start().strip_prefix(MARKER)?;
            Some(
                message
                    .trim_end_matches('\r')
                    .chars()
                    .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
                    .collect(),
            )
        })
        .collect()
}

fn swept_for(report: Report, path: PathBuf) -> Swept {
    let skipped_logs = skipped_logs(&path);
    match report {
        Report::Exited {
            project,
            code: Some(0),
            ..
        } => {
            let _ = fs::remove_file(&path);
            Swept::Swept {
                project,
                skipped_logs,
            }
        }
        Report::Exited {
            project,
            code,
            signal,
        } => Swept::Failed {
            project,
            cause: Cause::Exited { code, signal },
            output: Some(path),
            skipped_logs,
        },
        Report::TimedOut {
            project,
            time_limit,
        } => Swept::Failed {
            project,
            cause: Cause::TimedOut { time_limit },
            output: Some(path),
            skipped_logs,
        },
        Report::Held {
            project,
            missing,
            files,
        } => Swept::Failed {
            project,
            cause: Cause::MissingCredentials { missing, files },
            output: None,
            skipped_logs: vec![],
        },
        Report::StateDirectory { .. } => {
            unreachable!("state directory reports are skipped before an outcome")
        }
    }
}
