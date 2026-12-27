//! Asking a Project's launcher to run spindrift's late-merge sweep.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::launch::{self, Credentials, Host, Project, Report, Run, Signaller};
use crate::secrets::FileProblem;
use crate::state_root;

pub const DEFAULT_TIME_LIMIT: Duration = Duration::from_secs(300);

/// At most one sweep runs per Project, in a set of its own so a probe and a
/// sweep for one Project can run together.
#[derive(Default)]
pub struct Sweeper {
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
pub enum Sweep {
    Started,
    AlreadyRunning,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Swept {
    Swept {
        project: String,
        skipped_logs: Vec<String>,
        late_merges: Vec<String>,
    },
    Failed {
        project: String,
        cause: Cause,
        output: Option<PathBuf>,
        skipped_logs: Vec<String>,
        late_merges: Vec<String>,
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
        credentials: Credentials,
        reports: Sender<Swept>,
    ) -> io::Result<Sweep> {
        match self
            .running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(project.name.clone())
        {
            Entry::Occupied(_) => return Ok(Sweep::AlreadyRunning),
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
        let output = format!("katabatic-late-merge-sweep-{nanos}-{sequence}.log");
        let path = state_root::project_dir(&host.state_root, &project.name).join(&output);
        let (tx, rx) = mpsc::channel();
        let signaller = launch::start(
            host,
            project,
            Run {
                args: vec!["late-merges".into()],
                time_limit,
                output: Some(output),
                env: BTreeMap::new(),
                report_pipe: None,
            },
            credentials,
            tx,
        )?;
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
                if let Some(swept) = swept_for(report, path.clone()) {
                    // Before the send, so a core that sweeps again on a message is never refused.
                    drop(in_flight);
                    let _ = reports.send(swept);
                    return;
                }
            }
        });
        Ok(Sweep::Started)
    }

    /// Ends every sweep still running, launcher and process group, as its time limit would. Each
    /// is still reaped and still reports.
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

/// Mirrors spindrift's `fmt.Fprintf(w, "reconcile: recorded %d late merge(s): %s\n", ...)`
/// (cmd/launcher/reconcile_cmd.go at the pinned rev), whose list is Record IDs,
/// `kind:issue@time`, joined by ", ". The issue is the field between the first
/// `:` and the last `@` (the time holds `:` but no `@`); an entry of any other shape is dropped.
fn late_merges(path: &Path) -> Vec<String> {
    const MARKER: &str = "reconcile: recorded ";
    let Ok(file) = File::open(path) else {
        return vec![];
    };
    BufReader::new(file)
        .split(b'\n')
        .map_while(Result::ok)
        .filter_map(|bytes| {
            let line = String::from_utf8_lossy(&bytes).into_owned();
            let (_, ids) = line
                .trim_end_matches('\r')
                .strip_prefix(MARKER)?
                .split_once(" late merge(s): ")?;
            Some(ids.split(", ").filter_map(issue_of).collect::<Vec<_>>())
        })
        .flatten()
        .collect()
}

fn issue_of(record_id: &str) -> Option<String> {
    let (_, rest) = record_id.split_once(':')?;
    let (issue, _) = rest.rsplit_once('@')?;
    (!issue.is_empty()).then(|| {
        issue
            .chars()
            .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
            .collect()
    })
}

/// `None` for a report that is not the sweep's answer.
fn swept_for(report: Report, path: PathBuf) -> Option<Swept> {
    let skipped_logs = skipped_logs(&path);
    let late_merges = late_merges(&path);
    Some(match report {
        Report::Exited {
            project,
            code: Some(0),
            ..
        } => {
            let _ = fs::remove_file(&path);
            Swept::Swept {
                project,
                skipped_logs,
                late_merges,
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
            late_merges,
        },
        Report::TimedOut {
            project,
            time_limit,
        } => Swept::Failed {
            project,
            cause: Cause::TimedOut { time_limit },
            output: Some(path),
            skipped_logs,
            late_merges,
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
            late_merges: vec![],
        },
        Report::StateDirectory { .. } => return None,
    })
}
