//! Makes a Project's Box ready by running its launcher's `build` verb, outside any Slot.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::errand::{Errand, Read, Replacement};
use crate::launch::Report;
use crate::schedule::StateDirectory;

pub const DEFAULT_TIME_LIMIT: Duration = Duration::from_secs(2 * 60 * 60);

/// Asks the Project's launcher to `build` its Box image, with `nix_dir` last on its `PATH`.
/// Started uncredentialed, so a Project whose Secrets file is missing still builds. A replacement
/// waits for it.
pub struct BuildBox {
    nix_dir: PathBuf,
    began: Instant,
}

impl BuildBox {
    /// The build's `elapsed` runs from here, so make it as the build is started.
    pub fn new(nix_dir: &Path) -> BuildBox {
        BuildBox {
            nix_dir: nix_dir.to_path_buf(),
            began: Instant::now(),
        }
    }
}

impl Errand for BuildBox {
    type Message = Building;
    const LOG: &'static str = "box-build";
    const REPLACEMENT: Replacement = Replacement::WaitsFor;

    fn args(&self) -> Vec<String> {
        vec!["build".into()]
    }

    fn path_tail(&self) -> Vec<PathBuf> {
        vec![self.nix_dir.clone()]
    }

    fn read(&self, report: Report, output: &Path) -> Read<Building> {
        let (project, result) = match report {
            // A build that makes the state directory first is the start that tells the core it is
            // fresh, so this goes on before the answer.
            Report::StateDirectory { project, directory } => {
                return Read::Before(Building::StateDirectory { project, directory });
            }
            Report::Exited {
                project,
                code: Some(0),
                ..
            } => (project, Outcome::Passed),
            Report::Exited {
                project,
                code,
                signal,
            } => (project, Outcome::Failed { code, signal }),
            Report::TimedOut {
                project,
                time_limit,
            } => (project, Outcome::TimedOut { time_limit }),
            // start_uncredentialed reads no Secrets file, so nothing can hold the build.
            Report::Held { project, .. } => (
                project,
                Outcome::Failed {
                    code: None,
                    signal: None,
                },
            ),
        };
        Read::Answer(Building::Built(BoxBuilt {
            project,
            output: output.to_path_buf(),
            result,
            elapsed: self.began.elapsed(),
        }))
    }
}

/// What a build sends while it is out.
#[derive(Debug, Clone, PartialEq)]
pub enum Building {
    /// What the start found or made of the Project's state directory. Not the answer.
    StateDirectory {
        project: String,
        directory: StateDirectory,
    },
    Built(BoxBuilt),
}

/// What a build came to. `output` is kept for every result, a pass included.
#[derive(Debug, Clone, PartialEq)]
pub struct BoxBuilt {
    pub project: String,
    pub output: PathBuf,
    pub result: Outcome,
    /// How long the build ran.
    pub elapsed: Duration,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Passed,
    Failed {
        code: Option<i32>,
        signal: Option<i32>,
    },
    TimedOut {
        time_limit: Duration,
    },
}
