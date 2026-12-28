//! Asking a Project's launcher to run spindrift's late-merge sweep.

use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::errand::{Errand, Read, Replacement};
use crate::launch::Report;
use crate::secrets::FileProblem;

pub const DEFAULT_TIME_LIMIT: Duration = Duration::from_secs(300);

/// The late-merge sweep as an Errand: at most one per Project, and a replacement ends it early.
pub struct LateMergeSweep;

impl Errand for LateMergeSweep {
    type Message = Swept;
    const LOG: &'static str = "late-merge-sweep";
    const REPLACEMENT: Replacement = Replacement::EndsEarly;

    fn args(&self) -> Vec<String> {
        vec!["late-merges".into()]
    }

    fn read(&self, report: Report, output: &Path) -> Read<Swept> {
        match swept_for(report, output) {
            Some(swept) => Read::Answer(swept),
            None => Read::Nothing,
        }
    }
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
fn swept_for(report: Report, path: &Path) -> Option<Swept> {
    Some(match report {
        Report::Exited {
            project,
            code: Some(0),
            ..
        } => {
            let (skipped_logs, late_merges) = (skipped_logs(path), late_merges(path));
            let _ = fs::remove_file(path);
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
            output: Some(path.to_path_buf()),
            skipped_logs: skipped_logs(path),
            late_merges: late_merges(path),
        },
        Report::TimedOut {
            project,
            time_limit,
        } => Swept::Failed {
            project,
            cause: Cause::TimedOut { time_limit },
            output: Some(path.to_path_buf()),
            skipped_logs: skipped_logs(path),
            late_merges: late_merges(path),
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
