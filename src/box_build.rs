//! Makes a Project's Box ready by running its launcher's `build` verb, outside any Slot.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::launch::{self, Host, Project, Report, Run};
use crate::schedule::StateDirectory;
use crate::state_root;

pub const DEFAULT_TIME_LIMIT: Duration = Duration::from_secs(2 * 60 * 60);

/// Keeps names unique when the wall clock repeats a stamp (it can step back) onto a kept file.
static SEQUENCE: AtomicU64 = AtomicU64::new(0);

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

/// Asks the Project's launcher to `build` its Box image, with `nix_dir` last on its `PATH`.
/// The launcher gets no credentials and no Secrets file is read, so a Project whose Secrets file
/// is missing still builds. The outcome arrives as one message on `reports`.
/// What the launch found or made of the state directory goes at once to `directories`: a build
/// that makes it first is the start that tells the core it is fresh.
pub fn build(
    host: &Host,
    project: &Project,
    nix_dir: &Path,
    time_limit: Duration,
    reports: Sender<BoxBuilt>,
    directories: Sender<(String, StateDirectory)>,
) -> io::Result<()> {
    let began = Instant::now();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let output = format!("katabatic-box-build-{nanos}-{sequence}.log");
    let path = state_root::project_dir(&host.state_root, &project.name).join(&output);
    let (tx, rx) = mpsc::channel();
    let started = launch::start_uncredentialed(
        host,
        project,
        Run {
            args: vec!["build".into()],
            time_limit,
            output: Some(output),
            env: BTreeMap::new(),
            report_pipe: None,
        },
        &[nix_dir.to_path_buf()],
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
            if let Some(built) = built_for(report, &path, began.elapsed()) {
                let _ = reports.send(built);
                return;
            }
        }
    });
    Ok(())
}

/// `None` for a report that is not the build's answer.
fn built_for(report: Report, path: &Path, elapsed: Duration) -> Option<BoxBuilt> {
    let (project, result) = match report {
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
        Report::StateDirectory { .. } => return None,
    };
    Some(BoxBuilt {
        project,
        output: path.to_path_buf(),
        result,
        elapsed,
    })
}
