//! Runs a Project's launcher's `doctor --runtime-only` check, outside any Slot, as an Errand.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use crate::errand::{Errand, Read, Replacement};
use crate::launch::Report;
use crate::schedule::StateDirectory;

pub const DEFAULT_TIME_LIMIT: Duration = Duration::from_secs(2 * 60);

/// Asks the Project's launcher to run `doctor --runtime-only`, with `--require-cgroup-delegation`
/// when `require_delegation`. Started uncredentialed with no Nix on its `PATH`, so a Project whose
/// Secrets file is missing is still checked. A replacement waits for it.
pub struct CheckRuntime {
    pub require_delegation: bool,
}

impl Errand for CheckRuntime {
    type Message = Checking;
    const LOG: &'static str = "runtime-check";
    const REPLACEMENT: Replacement = Replacement::WaitsFor;

    fn args(&self) -> Vec<String> {
        let mut args = vec!["doctor".to_string(), "--runtime-only".to_string()];
        if self.require_delegation {
            args.push("--require-cgroup-delegation".into());
        }
        args
    }

    fn read(&self, report: Report, output: &Path) -> Read<Checking> {
        let (project, result) = match report {
            // A check that makes the state directory first is the start that tells the core it is
            // fresh, so this goes on before the answer.
            Report::StateDirectory { project, directory } => {
                return Read::Before(Checking::StateDirectory { project, directory });
            }
            Report::Exited { project, code, .. } => (project, decode(output, code == Some(0))),
            Report::TimedOut {
                project,
                time_limit,
            } => (project, Outcome::TimedOut { time_limit }),
            // start_uncredentialed reads no Secrets file, so nothing can hold the check.
            Report::Held { project, .. } => (project, Outcome::NoResult),
        };
        Read::Answer(Checking::Checked(RuntimeChecked {
            project,
            output: output.to_path_buf(),
            result,
        }))
    }
}

/// What a check sends while it is out.
#[derive(Debug, Clone, PartialEq)]
pub enum Checking {
    /// What the start found or made of the Project's state directory. Not the answer.
    StateDirectory {
        project: String,
        directory: StateDirectory,
    },
    Checked(RuntimeChecked),
}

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
