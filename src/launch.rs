//! Starting a Project's launcher in the Project's state directory.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::schedule::StateDirectory;
use crate::secret_command::{self, CommandProblem};
use crate::secrets::{self, FileProblem, Secrets, Source};
use crate::state_root;

/// Katabatic's own state-directory files are named `katabatic-*`, apart from `.spindrift/`.
const STAMP_FILE: &str = "katabatic-stamp.json";

/// Names launcher_env reserves, all set apart from `XDG_RUNTIME_DIR` on macOS;
/// neither an extra variable nor a credential name may take one.
const BASE_VARS: [&str; 8] = [
    "PATH",
    "HOME",
    "USER",
    "XDG_RUNTIME_DIR",
    "TMPDIR",
    "LANG",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_NOSYSTEM",
];

const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// How long one secret command may take; the Project is held at the start it exceeds.
const SECRET_COMMAND_LIMIT: Duration = Duration::from_secs(10);

/// The descriptor number a report pipe has in the launcher, as spindrift's own Daemon uses.
pub const REPORT_FD: i32 = 3;
const REPORT_FD_VAR: &str = "SPINDRIFT_REPORT_FD";

#[derive(Clone)]
pub struct Host {
    pub state_root: PathBuf,
    pub katabatic_bins: Vec<PathBuf>,
    /// Searched only by a secret command, after katabatic_bins; no launcher sees it.
    pub secret_command_bins: Vec<PathBuf>,
    pub extra_vars: BTreeMap<String, String>,
    /// The git configuration file every launcher gets as git's global configuration.
    pub git_config: PathBuf,
    /// Offered to every Project; `None` means none configured.
    pub secrets_file: Option<PathBuf>,
}

#[derive(Clone)]
pub struct Project {
    pub name: String,
    pub launcher: PathBuf,
    pub runtime_bin: PathBuf,
    pub helper_bins: Vec<PathBuf>,
    /// Credential rules: any one alternative of a rule meets it. Only names
    /// declared in some rule or in `optional` reach the launcher.
    pub credentials: Vec<Vec<String>>,
    /// Names offered to the launcher when a file supplies them, never required.
    pub optional: Vec<String>,
    /// Its own Secrets file; its values win over the host-wide file's.
    pub secrets_file: Option<PathBuf>,
}

pub struct Run {
    pub args: Vec<String>,
    /// A limit too large for `Instant` to represent (e.g. `Duration::MAX`) means no limit.
    pub time_limit: Duration,
    /// File name in the state directory that receives the launcher's stdout and stderr; discarded when `None`.
    pub output: Option<String>,
    /// Non-secret variables Katabatic sets for this run: after the host's extra variables, before credentials.
    pub env: BTreeMap<String, String>,
    /// Write end of a pipe the caller made (see `report_pipe`). The launcher gets it as
    /// `REPORT_FD`, named in `SPINDRIFT_REPORT_FD`. Start consumes it, so the caller's
    /// reader sees EOF once the launcher and its descendants close theirs. Dropped
    /// unused when nothing is started.
    pub report_pipe: Option<OwnedFd>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Report {
    Exited {
        project: String,
        code: Option<i32>,
        signal: Option<i32>,
    },
    TimedOut {
        project: String,
        time_limit: Duration,
    },
    /// Nothing was started: credentials the Project needs are not usable.
    /// Names and paths only, never a value.
    Held {
        project: String,
        missing: Vec<Vec<String>>,
        files: Vec<(PathBuf, FileProblem)>,
    },
    /// What the start found or did about the state directory; sent before the launcher is
    /// spawned, so it precedes `Exited` and `TimedOut`.
    StateDirectory {
        project: String,
        directory: StateDirectory,
    },
}

/// Sends signals to a started launcher. Inert when nothing was started or once the launcher is
/// reaped.
#[derive(Debug, Clone, Default)]
pub struct Signaller {
    /// `Some` only while the launcher is unreaped; the waiter clears it under the lock it reaps
    /// with.
    pid: Arc<Pid>,
}

/// The pid lock, with a condvar notified when the waiter clears the pid.
#[derive(Debug, Default)]
struct Pid {
    running: Mutex<Option<u32>>,
    cleared: Condvar,
    /// The launcher's pid for good, even after `running` is cleared; 0 when nothing was started.
    id: u32,
}

impl Signaller {
    /// For a launcher already reaped, whose exit someone else holds: inert, but still knows its id.
    pub fn reaped(pid: u32) -> Signaller {
        Signaller {
            pid: Arc::new(Pid {
                id: pid,
                ..Pid::default()
            }),
        }
    }

    /// The launcher's process id, still known after it is reaped. `None` when nothing was started.
    pub fn id(&self) -> Option<u32> {
        Some(self.pid.id).filter(|&id| id != 0)
    }

    /// Makes the waiter stand down without reaping the launcher, so another supervisor can wait
    /// for it by its pid. Whether it did: `false` when the launcher was already reaped (or the
    /// time limit already took it), in which case the waiter's report is sent. A released
    /// Signaller is inert.
    pub fn release(&self) -> bool {
        let mut running = lock(&self.pid.running);
        let released = running.take().is_some();
        self.pid.cleared.notify_all();
        released
    }

    /// Signals the launcher itself, not its process group (the time limit's kill
    /// is the one that takes the group). Whether it was delivered: `false` once
    /// the launcher has been reaped, so a reused pid is never signalled.
    pub fn signal(&self, signal: i32) -> bool {
        self.signal_then(signal, || {})
    }

    /// Ends the launcher and its whole process group, as the time limit does, but leaves the
    /// waiter to reap and report as for any exit. Whether the group was signalled: `false` once
    /// the launcher has been reaped, so a reused pid is never signalled. A launcher that has
    /// exited unreaped still has its group taken, since its id is held until the waiter reaps.
    pub fn end_group(&self) -> bool {
        let pid = lock(&self.pid.running);
        let Some(pid) = *pid else { return false };
        // SAFETY: kill has no memory preconditions; the launcher is unreaped, so its pid, and the
        // group id, are ours while the lock is held.
        unsafe { libc::kill(-(pid as i32), libc::SIGKILL) == 0 }
    }

    /// Like `signal`, running `delivered` before the pid lock is released if the signal went
    /// out, so the waiter cannot reap and report in between. A launcher that has exited but not
    /// yet been reaped gets nothing: it can no longer act on the signal.
    pub fn signal_then(&self, signal: i32, delivered: impl FnOnce()) -> bool {
        let pid = lock(&self.pid.running);
        let Some(pid) = *pid else { return false };
        if has_exited(pid) {
            return false;
        }
        // SAFETY: kill has no memory preconditions; the pid is ours while the waiter has not
        // reaped it.
        let sent = unsafe { libc::kill(pid as i32, signal) } == 0;
        if sent {
            delivered();
        }
        sent
    }

    /// Waits up to `wait` for the launcher to be reaped, returning as soon as it is. If it is still
    /// unreaped then, runs `f` while holding the pid lock; whether it ran.
    pub fn after_unless_reaped(&self, wait: Duration, f: impl FnOnce()) -> bool {
        let (pid, _) = self
            .pid
            .cleared
            .wait_timeout_while(lock(&self.pid.running), wait, |pid| pid.is_some())
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let running = pid.is_some();
        if running {
            f();
        }
        running
    }
}

/// Whether the unreaped child `pid` has already exited. WNOWAIT leaves it for the waiter's
/// `try_wait`.
fn has_exited(pid: u32) -> bool {
    // SAFETY: an all-zero siginfo_t is a valid out-parameter for waitid.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    // SAFETY: info outlives the call; waitid with WNOHANG does not block.
    let status = unsafe {
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    // SAFETY: waitid filled info in on success; si_pid is zero while the child still runs.
    status == 0 && unsafe { info.si_pid() } != 0
}

fn lock(pid: &Mutex<Option<u32>>) -> MutexGuard<'_, Option<u32>> {
    pid.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn start(
    host: &Host,
    project: &Project,
    run: Run,
    credentials: Credentials,
    reports: Sender<Report>,
) -> io::Result<Signaller> {
    start_with(host, project, run, Some(credentials), &[], reports)
}

/// Runs the launcher with `args` and waits for it, with no credentials and no Secrets file read.
/// Unlike a start, its stdout and stderr are this process's own, so what it prints passes through
/// unchanged, and it has no time limit and no process group of its own, so an operator's Ctrl-C
/// reaches it; the same Ctrl-C also ends Katabatic while it waits, so the exit code is then lost.
pub fn run_attached(host: &Host, project: &Project, args: &[String]) -> io::Result<ExitStatus> {
    let run = Run {
        args: args.to_vec(),
        time_limit: Duration::MAX,
        output: None,
        env: BTreeMap::new(),
        report_pipe: None,
    };
    validate(host, project, &run)?;
    let env = launcher_env(host, project, &run, BTreeMap::new(), &[])?;
    // Not created here: the program's first probe must still find it missing and report `Created`.
    let state_dir = state_root::project_dir(&host.state_root, &project.name);
    if !state_dir.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "Project {:?} has no state directory at {} yet: it has never been started",
                project.name,
                state_dir.display()
            ),
        ));
    }
    Command::new(&project.launcher)
        .args(&run.args)
        .current_dir(&state_dir)
        .env_clear()
        .envs(&env)
        .stdin(Stdio::null())
        .status()
}

/// With `credentials` `None`, no Secrets file is read, host-wide or the Project's own, so a missing
/// or unusable one never holds the run (no `Report::Held` is sent). `path_tail` is appended to the
/// launcher's `PATH` after its runtime, helper and Katabatic directories.
pub(crate) fn start_with(
    host: &Host,
    project: &Project,
    run: Run,
    credentials: Option<Credentials>,
    path_tail: &[PathBuf],
    reports: Sender<Report>,
) -> io::Result<Signaller> {
    validate(host, project, &run)?;
    let credentials = if let Some(Credentials(read)) = credentials {
        match read {
            Ok(credentials) => credentials,
            Err(Hold { missing, files }) => {
                let _ = reports.send(Report::Held {
                    project: project.name.clone(),
                    missing,
                    files,
                });
                return Ok(Signaller::default());
            }
        }
    } else {
        BTreeMap::new()
    };
    let env = launcher_env(host, project, &run, credentials, path_tail)?;
    let (state_dir, directory) = ensure_state_dir(&host.state_root, &project.name)?;
    let _ = reports.send(Report::StateDirectory {
        project: project.name.clone(),
        directory,
    });
    let output_path = run.output.as_ref().map(|name| state_dir.join(name));
    let (stdout, stderr) = match &output_path {
        Some(path) => {
            let file = OpenOptions::new()
                .write(true)
                .create_new(true)
                // Kept output can hold Issue Tracker error text.
                .mode(0o600)
                .open(path)?;
            // One description for both streams, so their writes share an offset.
            (Stdio::from(file.try_clone()?), Stdio::from(file))
        }
        None => (Stdio::null(), Stdio::null()),
    };

    let mut command = Command::new(&project.launcher);
    command
        .args(&run.args)
        .current_dir(&state_dir)
        .env_clear()
        .envs(&env)
        .stdin(Stdio::null())
        // Launcher output is discarded unless the run names a file to capture it in.
        .stdout(stdout)
        .stderr(stderr)
        // Own process group, so a timeout can end the launcher's descendants too.
        .process_group(0);
    if let Some(pipe) = &run.report_pipe {
        let fd = pipe.as_raw_fd();
        // SAFETY: place_report_fd calls only async-signal-safe functions.
        unsafe { command.pre_exec(move || place_report_fd(fd)) };
    }
    let spawned = command.spawn();
    // Our copy must go once the launcher holds its own, or the reader never sees EOF.
    drop(run.report_pipe);
    let child = match spawned {
        Ok(child) => child,
        Err(error) => {
            if let Some(path) = &output_path {
                let _ = fs::remove_file(path);
            }
            return Err(error);
        }
    };
    // Dropping the handle neither kills nor reaps: the waiter reaps by pid.
    let pid = child.id();
    drop(child);
    Ok(spawn_waiter(
        &project.name,
        pid,
        run.time_limit,
        run.time_limit,
        reports,
    ))
}

/// Waits for a launcher another supervisor released (see `Signaller::release`), reporting as
/// `start` does. The time limit still counts from `start`, the instant the launcher began.
pub fn resume(
    project: &str,
    pid: u32,
    time_limit: Duration,
    start: SystemTime,
    reports: Sender<Report>,
) -> Signaller {
    // Counted on the wall clock (SystemTime) so it can cross the program replacement; a clock step
    // across a release makes the limit fire early (forward) or late (back).
    let left = start.checked_add(time_limit).map_or(Duration::MAX, |end| {
        end.duration_since(SystemTime::now()).unwrap_or_default()
    });
    spawn_waiter(project, pid, time_limit, left, reports)
}

/// `time_limit` is what a timeout reports; `left` is how long the launcher may still run.
fn spawn_waiter(
    project: &str,
    pid: u32,
    time_limit: Duration,
    left: Duration,
    reports: Sender<Report>,
) -> Signaller {
    let name = project.to_string();
    let signaller = Signaller {
        pid: Arc::new(Pid {
            running: Mutex::new(Some(pid)),
            cleared: Condvar::new(),
            id: pid,
        }),
    };
    let waiter_pid = Arc::clone(&signaller.pid);
    thread::spawn(move || {
        let report = match wait_until(pid, left, &waiter_pid) {
            Ok(Waited::Exited(status)) => Report::Exited {
                project: name,
                code: status.code(),
                signal: status.signal(),
            },
            Ok(Waited::TimedOut) => Report::TimedOut {
                project: name,
                time_limit,
            },
            // Released: another supervisor waits now, and reports.
            Ok(Waited::Released) => return,
            // Our Child was reaped elsewhere, so its pid may be reused: no group
            // kill, and the run is reported ended with no known status.
            Err(_) => Report::Exited {
                project: name,
                code: None,
                signal: None,
            },
        };
        let _ = reports.send(report);
    });
    signaller
}

enum Waited {
    Exited(ExitStatus),
    TimedOut,
    /// The pid was cleared by `Signaller::release` before the launcher was reaped.
    Released,
}

/// Reaps `pid` if it has exited; with `block`, waits for it to.
fn reap(pid: u32, block: bool) -> io::Result<Option<ExitStatus>> {
    loop {
        let mut status = 0;
        // SAFETY: status outlives the call; the pid is our unreaped child.
        let waited = unsafe {
            libc::waitpid(
                pid as i32,
                &mut status,
                if block { 0 } else { libc::WNOHANG },
            )
        };
        match waited {
            0 => return Ok(None),
            -1 => {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
            _ => return Ok(Some(ExitStatus::from_raw(status))),
        }
    }
}

/// Waits for the launcher to exit, or kills its whole process group once
/// `limit` has passed. Polls rather than waiting on a second thread
/// so the group is only signalled while the leader is still unreaped: its
/// pid, and so the group id, cannot have been reused. `pid` is cleared under
/// its lock in the same step that reaps, so a `Signaller` never sees a reaped pid.
fn wait_until(id: u32, limit: Duration, pid: &Pid) -> io::Result<Waited> {
    // `None`: the limit is too far off to represent (e.g. Duration::MAX), so never time out.
    let deadline = Instant::now().checked_add(limit);
    loop {
        let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
        {
            let mut guard = lock(&pid.running);
            // Cleared by someone else: released, not reaped.
            if guard.is_none() {
                return Ok(Waited::Released);
            }
            match reap(id, false) {
                Ok(None) => {}
                reaped => {
                    *guard = None;
                    pid.cleared.notify_all();
                    return reaped.map(|status| Waited::Exited(status.expect("reaped")));
                }
            }
            if left.is_some_and(|l| l.is_zero()) {
                // SAFETY: kill has no memory preconditions; the launcher is unreaped, so its pid
                // is ours.
                unsafe { libc::kill(-(id as i32), libc::SIGKILL) };
                // Cleared and unlocked before the wait: a launcher stuck in uninterruptible sleep
                // must not block a `Signaller`, which signals only while the pid is `Some`.
                *guard = None;
                pid.cleared.notify_all();
                drop(guard);
                reap(id, true)?;
                return Ok(Waited::TimedOut);
            }
        }
        thread::sleep(left.map_or(POLL_INTERVAL, |l| l.min(POLL_INTERVAL)));
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.to_string())
}

pub(crate) fn bad_var_name(name: &str) -> bool {
    name.is_empty() || name.contains(['=', '\0']) || BASE_VARS.contains(&name)
}

/// A name that would not be a single component of the state root's `projects` directory.
pub(crate) fn bad_project_name(name: &str) -> bool {
    name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0'])
}

pub(crate) fn bad_credential_name(name: &str) -> bool {
    bad_var_name(name) || !secrets::is_name(name)
}

fn validate(host: &Host, project: &Project, run: &Run) -> io::Result<()> {
    let name = &project.name;
    if bad_project_name(name) {
        return Err(invalid("project name must be a single safe path component"));
    }
    if let Some(output) = &run.output
        && (!output.starts_with("katabatic-") || output.contains(['/', '\0']))
    {
        return Err(invalid(
            "output must be a single path component starting katabatic-",
        ));
    }
    if !project.launcher.is_absolute() {
        return Err(invalid("launcher must be an absolute path"));
    }
    for (name, value) in &host.extra_vars {
        if bad_var_name(name) {
            return Err(invalid(
                "extra variable name is empty, malformed or shadows the base",
            ));
        }
        if value.contains('\0') {
            return Err(invalid("extra variable value contains NUL"));
        }
    }
    for (name, value) in &run.env {
        if bad_var_name(name) || name == REPORT_FD_VAR {
            return Err(invalid(
                "run variable name is empty, malformed or shadows the base",
            ));
        }
        if value.contains('\0') {
            return Err(invalid("run variable value contains NUL"));
        }
    }
    if project.credentials.iter().any(|rule| rule.is_empty()) {
        return Err(invalid("credential rule has no alternatives"));
    }
    for name in project
        .credentials
        .iter()
        .flatten()
        .chain(&project.optional)
    {
        if bad_credential_name(name) {
            return Err(invalid(
                "credential name is empty, malformed or shadows the base",
            ));
        }
    }
    Ok(())
}

/// The whole environment a launcher starts with, built from nothing.
fn launcher_env(
    host: &Host,
    project: &Project,
    run: &Run,
    credentials: BTreeMap<String, String>,
    path_tail: &[PathBuf],
) -> io::Result<BTreeMap<String, String>> {
    let dirs = std::iter::once(&project.runtime_bin)
        .chain(&project.helper_bins)
        .chain(&host.katabatic_bins)
        .chain(path_tail);
    let mut env = base_env(host, dirs)?;
    env.extend(host.extra_vars.clone());
    // Before the per-run values, so a credential's name cannot displace Katabatic's own.
    env.extend(credentials);
    env.extend(run.env.clone());
    if run.report_pipe.is_some() {
        env.insert(REPORT_FD_VAR.to_string(), REPORT_FD.to_string());
    }
    Ok(env)
}

/// The fixed variables every launcher gets, with `PATH` made of `dirs`. A secret command gets
/// the same, so it sees nothing a launcher would not.
fn base_env<'a>(
    host: &Host,
    dirs: impl Iterator<Item = &'a PathBuf>,
) -> io::Result<BTreeMap<String, String>> {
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

    let git_config = host
        .git_config
        .to_str()
        .ok_or_else(|| invalid("the git configuration path must be UTF-8"))?;
    let (home, user) = current_account()?;
    let mut env = BTreeMap::from([
        ("PATH".to_string(), path.join(":")),
        ("HOME".to_string(), home),
        ("USER".to_string(), user),
        ("TMPDIR".to_string(), "/tmp".to_string()),
        ("LANG".to_string(), "C.UTF-8".to_string()),
        ("GIT_CONFIG_GLOBAL".to_string(), git_config.to_string()),
        ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
    ]);
    // macOS has no /run/user, and podman fails on an XDG_RUNTIME_DIR it cannot lstat.
    if !cfg!(target_os = "macos") {
        // SAFETY: geteuid has no preconditions and cannot fail.
        let uid = unsafe { libc::geteuid() };
        env.insert("XDG_RUNTIME_DIR".to_string(), format!("/run/user/{uid}"));
    }
    Ok(env)
}

/// Why a Project cannot start: what no usable file supplies, and which
/// configured files are unusable. Names and paths only, never a value.
struct Hold {
    missing: Vec<Vec<String>>,
    files: Vec<(PathBuf, FileProblem)>,
}

/// What `read_credentials` found: the Project's declared credentials, or why it is held.
/// Opaque, so no value can leak through it; only `start` opens it.
pub struct Credentials(Result<BTreeMap<String, String>, Hold>);

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("held", &self.0.is_err())
            .finish_non_exhaustive()
    }
}

/// Reads the Project's declared credentials from its Secrets files, afresh on every call.
pub fn read_credentials(host: &Host, project: &Project) -> Credentials {
    #[cfg(debug_assertions)]
    wait_at_test_gate(&project.name);
    Credentials(credentials(host, project))
}

/// Debug builds only: stands in for a slow secret command. When `KATABATIC_TEST_CREDENTIAL_GATE`
/// names a directory, the read touches `<dir>/<project>.reading`, then waits while `<dir>/<project>`
/// exists.
#[cfg(debug_assertions)]
fn wait_at_test_gate(project: &str) {
    // The name comes from config; keep the gate files inside the gate directory.
    if Path::new(project).file_name() != Some(std::ffi::OsStr::new(project)) {
        return;
    }
    let Some(dir) = std::env::var_os("KATABATIC_TEST_CREDENTIAL_GATE") else {
        return;
    };
    let dir = PathBuf::from(dir);
    let _ = fs::write(dir.join(format!("{project}.reading")), "");
    while dir.join(project).exists() {
        thread::sleep(Duration::from_millis(20));
    }
}

/// The Project's declared credentials (required rules and optional names), from
/// Secrets files read afresh now.
/// Every alternative of a rule that a file supplies is passed on, not only the
/// first, so a launcher can use whichever it prefers.
/// Names a file holds that the Project declares in neither are dropped. A
/// missing or failing optional name never holds. Every configured file is
/// checked even when nothing is declared, so a bad file holds the Project
/// before it ever needs a name from it.
fn credentials(host: &Host, project: &Project) -> Result<BTreeMap<String, String>, Hold> {
    let mut files = Vec::new();
    let mut load = |path: &Option<PathBuf>| -> (Secrets, PathBuf) {
        let Some(path) = path else {
            return (Secrets::default(), PathBuf::new());
        };
        let secrets = secrets::read(path).unwrap_or_else(|problem| {
            files.push((path.clone(), problem));
            Secrets::default()
        });
        (secrets, path.clone())
    };
    let host_wide = load(&host.secrets_file);
    let own = load(&project.secrets_file);

    // A bad file makes the Hold certain, so a command run now would only have its value thrown away.
    let held_by_file = !files.is_empty();
    // Filled when the first command is about to run; `None` inside means the base failed.
    let mut command_env: Option<Option<BTreeMap<String, String>>> = None;
    let mut found = BTreeMap::new();
    let mut failed = BTreeSet::new();
    let mut missing = BTreeSet::new();
    // Per name, the Project's own entry shadows the host-wide one, in either form.
    let lookup = |name: &String| {
        [&own, &host_wide]
            .into_iter()
            .find_map(|(secrets, path)| secrets.get(name).map(|source| (source, path)))
    };
    let mut run_command = |command: &str| {
        command_env
            .get_or_insert_with(|| {
                let dirs = host.katabatic_bins.iter().chain(&host.secret_command_bins);
                base_env(host, dirs).ok().map(|mut env| {
                    // rbw and similar tools keep their agent socket under TMPDIR on macOS.
                    env.insert("TMPDIR".to_string(), command_tmpdir());
                    env
                })
            })
            .as_ref()
            .ok_or(CommandProblem::Failed)
            .and_then(|env| secret_command::run(command, env, SECRET_COMMAND_LIMIT))
    };
    for rule in &project.credentials {
        let mut met = false;
        for name in rule {
            let Some((source, path)) = lookup(name) else {
                continue;
            };
            met = true;
            if found.contains_key(name) || failed.contains(name) {
                continue;
            }
            match source {
                Source::Value(value) => {
                    found.insert(name.clone(), value.to_string());
                }
                Source::Command { command, line } => {
                    if held_by_file {
                        continue;
                    }
                    match run_command(command) {
                        Ok(value) => {
                            found.insert(name.clone(), value);
                        }
                        Err(problem) => {
                            failed.insert(name.clone());
                            files.push((path.clone(), command_problem(problem, line)));
                        }
                    }
                }
            }
        }
        if !met {
            missing.insert(rule.clone());
        }
    }
    // A name a rule also declares was settled above: a required name's failure still Holds.
    for name in project.optional.iter().collect::<BTreeSet<_>>() {
        if found.contains_key(name) || failed.contains(name) {
            continue;
        }
        match lookup(name) {
            Some((Source::Value(value), _)) => {
                found.insert(name.clone(), value.to_string());
            }
            Some((Source::Command { command, .. }, _)) if !held_by_file => {
                if let Ok(value) = run_command(command) {
                    found.insert(name.clone(), value);
                }
            }
            _ => {}
        }
    }
    if missing.is_empty() && files.is_empty() {
        Ok(found)
    } else {
        Err(Hold {
            missing: missing.into_iter().collect(),
            files,
        })
    }
}

fn command_problem(problem: CommandProblem, line: usize) -> FileProblem {
    match problem {
        CommandProblem::Failed => FileProblem::CommandFailed { line },
        CommandProblem::Empty => FileProblem::CommandEmpty { line },
        CommandProblem::TimedOut => FileProblem::CommandTimedOut { line },
    }
}

/// `TMPDIR` for a secret command: on macOS the account's per-user temp dir as the system
/// reports it, otherwise (or when it reports none) `/tmp`. Launchers keep `base_env`'s `/tmp`.
fn command_tmpdir() -> String {
    #[cfg(target_os = "macos")]
    {
        let mut buf = vec![0 as libc::c_char; 1024];
        loop {
            // SAFETY: buf is valid for buf.len() bytes for the duration of the call.
            let needed = unsafe {
                libc::confstr(libc::_CS_DARWIN_USER_TEMP_DIR, buf.as_mut_ptr(), buf.len())
            };
            if needed > buf.len() {
                buf.resize(needed, 0);
                continue;
            }
            if needed > 1 {
                // SAFETY: confstr wrote a NUL-terminated string of `needed` bytes into buf.
                let dir = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) };
                if let Ok(dir) = dir.to_str() {
                    return dir.to_string();
                }
            }
            break;
        }
    }
    "/tmp".to_string()
}

/// Home directory and login name of whoever Katabatic runs as, from the
/// account database rather than the process environment.
pub fn current_account() -> io::Result<(String, String)> {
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
/// is how lost history stays distinguishable from a fresh start. Returns the
/// directory and what was found or done.
pub fn ensure_state_dir(state_root: &Path, name: &str) -> io::Result<(PathBuf, StateDirectory)> {
    let dir = state_root::project_dir(state_root, name);
    fs::create_dir_all(dir.parent().expect("a state directory has a parent"))?;
    let found = match fs::create_dir(&dir) {
        Ok(()) => {
            let stamped_at_unix = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let stamp = Stamp {
                created_by: "katabatic",
                created_at_unix: stamped_at_unix,
            };
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(dir.join(STAMP_FILE))?;
            file.write_all(&serde_json::to_vec(&stamp)?)?;
            StateDirectory::Created { stamped_at_unix }
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => read_stamp(&dir),
        Err(e) => return Err(e),
    };
    Ok((dir, found))
}

/// An unreadable, oversized or unparseable stamp counts as none: the history's start is unknown.
fn read_stamp(dir: &Path) -> StateDirectory {
    #[derive(Deserialize)]
    struct Stamped {
        created_at_unix: u64,
    }
    // Far past any real stamp; a longer file is cut short here and so fails to parse.
    const LIMIT: u64 = 4096;
    let mut bytes = Vec::new();
    File::open(dir.join(STAMP_FILE))
        .and_then(|file| file.take(LIMIT).read_to_end(&mut bytes))
        .ok()
        .and_then(|_| serde_json::from_slice::<Stamped>(&bytes).ok())
        .map_or(StateDirectory::Unstamped, |stamp| StateDirectory::Stamped {
            at_unix: stamp.created_at_unix,
        })
}

/// A pipe for a launcher's report records: the read end for the caller, the
/// write end for `Run.report_pipe`. Both are close-on-exec.
// macOS cannot create a pipe and mark it close-on-exec in one step, so a launcher
// started on another thread in between can inherit the write end, and the Child's
// pipe would not close while that launcher lives. std takes the same risk for every
// pipe it makes there, so launcher starts are not serialised against it.
pub fn report_pipe() -> io::Result<(File, OwnedFd)> {
    let (read, write) = io::pipe()?;
    Ok((File::from(OwnedFd::from(read)), OwnedFd::from(write)))
}

/// Runs between fork and exec: makes `fd` the launcher's `REPORT_FD`, open across exec.
fn place_report_fd(fd: i32) -> io::Result<()> {
    // SAFETY: dup2 and fcntl take no pointers and are async-signal-safe.
    unsafe {
        if libc::dup2(fd, REPORT_FD) < 0 {
            return Err(io::Error::last_os_error());
        }
        // dup2 onto itself (fd == REPORT_FD) keeps close-on-exec, so clear it explicitly.
        let flags = libc::fcntl(REPORT_FD, libc::F_GETFD);
        if flags < 0 || libc::fcntl(REPORT_FD, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_until(mut done: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if done() {
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        false
    }

    #[test]
    fn has_exited_sees_an_exited_child_without_reaping_it() {
        let mut child = Command::new("sh").args(["-c", "exit 3"]).spawn().unwrap();
        assert!(wait_until(|| has_exited(child.id())));
        // Still unreaped, so the waiter's `try_wait` gets the status WNOWAIT left behind.
        let status = child.try_wait().unwrap().expect("status was left unreaped");
        assert_eq!(status.code(), Some(3));
    }

    #[test]
    fn has_exited_is_false_for_a_running_child() {
        let mut child = Command::new("sh").args(["-c", "sleep 5"]).spawn().unwrap();
        assert!(!has_exited(child.id()));
        child.kill().unwrap();
        child.wait().unwrap();
    }
}
