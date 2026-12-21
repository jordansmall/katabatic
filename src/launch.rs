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

/// Names launcher_env always sets; an extra variable may not take one.
const BASE_VARS: [&str; 6] = ["PATH", "HOME", "USER", "XDG_RUNTIME_DIR", "TMPDIR", "LANG"];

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
    validate(host, project)?;
    let env = launcher_env(host, project)?;
    let state_dir = ensure_state_dir(host, &project.name)?;

    let mut child = Command::new(&project.launcher)
        .args(&run.args)
        .current_dir(&state_dir)
        .env_clear()
        .envs(&env)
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

fn validate(host: &Host, project: &Project) -> io::Result<()> {
    let name = &project.name;
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']) {
        return Err(invalid("project name must be a single safe path component"));
    }
    if !project.launcher.is_absolute() {
        return Err(invalid("launcher must be an absolute path"));
    }
    for (name, value) in &host.extra_vars {
        if name.is_empty() || name.contains(['=', '\0']) || BASE_VARS.contains(&name.as_str()) {
            return Err(invalid(
                "extra variable name is empty, malformed or shadows the base",
            ));
        }
        if value.contains('\0') {
            return Err(invalid("extra variable value contains NUL"));
        }
    }
    Ok(())
}

/// The whole environment a launcher starts with. Built from nothing; later
/// additions (Secrets) belong here too.
fn launcher_env(host: &Host, project: &Project) -> io::Result<BTreeMap<String, String>> {
    let dirs = std::iter::once(&project.runtime_bin)
        .chain(&project.helper_bins)
        .chain(&host.katabatic_bins);
    let mut path = Vec::new();
    for dir in dirs {
        let dir = dir
            .to_str()
            .ok_or_else(|| invalid("search path directories must be UTF-8"))?;
        if !dir.starts_with('/') || dir.contains(':') {
            return Err(invalid(
                "search path directories must be absolute and free of ':'",
            ));
        }
        path.push(dir);
    }

    let (home, user) = current_account()?;
    // SAFETY: geteuid has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    let mut env = BTreeMap::from([
        ("PATH".to_string(), path.join(":")),
        ("HOME".to_string(), home),
        ("USER".to_string(), user),
        ("XDG_RUNTIME_DIR".to_string(), format!("/run/user/{uid}")),
        ("TMPDIR".to_string(), "/tmp".to_string()),
        ("LANG".to_string(), "C.UTF-8".to_string()),
    ]);
    env.extend(host.extra_vars.clone());
    Ok(env)
}

/// Home directory and login name of whoever Katabatic runs as, from the
/// account database rather than the process environment.
fn current_account() -> io::Result<(String, String)> {
    use std::ffi::CStr;
    let mut buf = vec![0 as libc::c_char; 4096];
    loop {
        // SAFETY: an all-zero passwd is a valid out-parameter for getpwuid_r.
        let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: buf and pwd outlive the call; the strings it fills in point into buf.
        let rc = unsafe {
            libc::getpwuid_r(
                libc::geteuid(),
                &mut pwd,
                buf.as_mut_ptr(),
                buf.len(),
                &mut found,
            )
        };
        if rc == libc::ERANGE {
            buf.resize(buf.len() * 2, 0);
            continue;
        }
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }
        if found.is_null() {
            return Err(io::Error::other(
                "no account entry for the user Katabatic runs as",
            ));
        }
        let text = |p: *const libc::c_char| {
            // SAFETY: on success pw_dir and pw_name are NUL-terminated strings inside buf.
            unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
        };
        return Ok((text(pwd.pw_dir), text(pwd.pw_name)));
    }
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
