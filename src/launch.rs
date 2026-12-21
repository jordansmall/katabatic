//! Starting a Project's launcher in the Project's state directory.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::Duration;

/// Katabatic's own state-directory files are named `katabatic-*`, apart from `.spindrift/`.
const STAMP_FILE: &str = "katabatic-stamp.json";

pub struct Host {
    pub state_root: PathBuf,
    pub katabatic_bins: Vec<PathBuf>,
    pub extra_vars: BTreeMap<String, String>,
}

pub struct Project {
    pub name: String,
    pub launcher: PathBuf,
    pub runtime_bin: PathBuf,
    pub helper_bins: Vec<PathBuf>,
}

pub struct Run {
    pub args: Vec<String>,
    pub time_limit: Duration,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Report {
    Exited {
        project: String,
        code: Option<i32>,
        signal: Option<i32>,
    },
}

pub fn start(host: &Host, project: &Project, run: Run, reports: Sender<Report>) -> io::Result<()> {
    validate(project)?;
    let state_dir = ensure_state_dir(host, &project.name)?;

    let mut child = Command::new(&project.launcher)
        .args(&run.args)
        .current_dir(&state_dir)
        .envs(&host.extra_vars)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        // Launcher output is deliberately discarded until Child logs exist (a later ticket).
        .stderr(Stdio::null())
        .spawn()?;

    let name = project.name.clone();
    thread::spawn(move || {
        let report = match child.wait() {
            Ok(status) => Report::Exited {
                project: name,
                code: status.code(),
                signal: status.signal(),
            },
            Err(_) => Report::Exited {
                project: name,
                code: None,
                signal: None,
            },
        };
        let _ = reports.send(report);
    });
    Ok(())
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.to_string())
}

fn validate(project: &Project) -> io::Result<()> {
    let name = &project.name;
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']) {
        return Err(invalid("project name must be a single safe path component"));
    }
    if !project.launcher.is_absolute() {
        return Err(invalid("launcher must be an absolute path"));
    }
    Ok(())
}

#[derive(Serialize)]
struct Stamp {
    created_by: &'static str,
    created_at_unix: u64,
}

/// Creates the state directory on first need and stamps it. A directory that
/// already exists is left alone, stamp or not: an unstamped existing directory
/// is how lost history stays distinguishable from a fresh start.
fn ensure_state_dir(host: &Host, name: &str) -> io::Result<PathBuf> {
    let projects = host.state_root.join("projects");
    fs::create_dir_all(&projects)?;
    let dir = projects.join(name);
    match fs::create_dir(&dir) {
        Ok(()) => {
            let stamp = Stamp {
                created_by: "katabatic",
                created_at_unix: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs()),
            };
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(dir.join(STAMP_FILE))?;
            file.write_all(&serde_json::to_vec(&stamp)?)?;
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    Ok(dir)
}
