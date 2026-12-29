//! Stand-in for a Project's launcher, used by the integration tests.
//!
//! It records what it was started with (to `STAND_IN_RECORD`) and then
//! behaves as directed by `STAND_IN_*` variables. Being an example, it is
//! never part of an operator's build.
//!
//! Where it would exit with `STAND_IN_EXIT`, `STAND_IN_KILL=<signal number>`
//! makes it send that signal to itself instead, after any report lines are
//! written.
//!
//! `STAND_IN_SIGNALS=<path>` makes it take SIGTERM and SIGINT as data: the file
//! is created at once and each signal received is appended as a `TERM` or
//! `INT` line. Alone, that is a launcher that ignores both and keeps running.
//! `STAND_IN_EXIT_ON_SIGNAL=<n>` makes the nth signal write
//! `STAND_IN_REPORT_ON_STOP` to the report pipe and exit with `STAND_IN_EXIT`,
//! as a launcher exits 7 after a stop. Combine with `STAND_IN_HANG=1` to stop
//! mid-issue. `STAND_IN_LINGER=<seconds>` leaves a copy of itself asleep at
//! that exit, holding the report pipe open after the launcher itself is gone.
//! That copy is started with `STAND_IN_LINGER_ONLY=<seconds>`, which makes it
//! do nothing but sleep; it is internal and not for tests to set.
//!
//! `STAND_IN_STDOUT_WAIT_FOR=<path>` holds `STAND_IN_STDOUT` back until that file exists, so a
//! probe's answer can arrive after something else has happened. It gives up, exiting 1, after
//! 60 seconds. `STAND_IN_STDOUT_THEN=<text>` with `STAND_IN_STDOUT_SWITCH=<path>` prints that text
//! instead of `STAND_IN_STDOUT` once the file exists, so a test decides which run is the first to
//! answer differently.
//!
//! `STAND_IN_AT_GATE=<path>` creates that file once `STAND_IN_REPORT` is written, just before the
//! `STAND_IN_WAIT_FOR` gate, so a test knows how far the stand-in has got before it acts.
//!
//! `STAND_IN_STDOUT_AFTER=<text>` is printed once the `STAND_IN_WAIT_FOR` gate opens, before
//! `STAND_IN_REPORT_AFTER`.
//!
//! `STAND_IN_HOLD_MS=<milliseconds>` sleeps that long after the `STAND_IN_WAIT_FOR` gate opens,
//! before `STAND_IN_STDOUT_AFTER` and `STAND_IN_REPORT_AFTER`, so a test can keep a launcher
//! holding its Slot while the program acts on the others.
//!
//! `STAND_IN_DESCENDANT=<path>` starts a sleeping copy of itself right after the record is written
//! and writes that copy's pid to the file, so a test can check that ending the launcher's process
//! group left nothing behind.
//!
//! A launcher started by Katabatic inherits no `STAND_IN_*` variable, so the
//! variables can come from a script file instead: when `<argv[0]>.script.json`
//! exists (argv[0] as given, so each symlink to this binary has its own), it is
//! read before anything else. Its `env` object applies to every run, and
//! `runs.<verb>` is a list of such objects, keyed by the first argument: the
//! nth start of that verb, counted across processes, takes the nth entry (the
//! last once past the end). Its `log` names a file that gets one line per event,
//! in order across processes: `start <verb> <pid>` once the record is written,
//! `report <pid>` just before each report write, `signal <TERM|INT> <pid>`, and
//! `exit <pid>` just before the process exits.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{self, Write};
use std::os::fd::FromRawFd;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// The script's `log` path, set once at the top of main.
static LOG: OnceLock<PathBuf> = OnceLock::new();

fn main() {
    if let Ok(seconds) = env::var("STAND_IN_LINGER_ONLY") {
        std::thread::sleep(Duration::from_secs_f64(seconds.parse().unwrap()));
        return;
    }
    // Before any thread exists and before any STAND_IN_* variable is read.
    apply_script();
    // Blocked before any thread exists, so every thread inherits the mask and
    // only the watcher's sigwait can take a signal.
    let signals = env::var("STAND_IN_SIGNALS").ok().map(block_signals);

    let record_path = env::var("STAND_IN_RECORD").expect("STAND_IN_RECORD is required");

    let env_map: BTreeMap<String, String> = env::vars_os()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect();

    let tree = env::var("STAND_IN_TREE")
        .ok()
        .map(|dir| Value::Object(record_tree(Path::new(&dir))));

    let record = json!({
        "pid": process::id(),
        "cwd": env::current_dir().unwrap().to_string_lossy(),
        "args": env::args().skip(1).collect::<Vec<_>>(),
        "env": env_map,
        "fds": open_fds(),
        "tree": tree,
        "report_fd_is_pipe": report_fd_is_pipe(),
    });

    // Atomic so a test never reads a half-written record. The tmp name is per process because
    // stand-ins started together share one record path, and a shared tmp can be renamed away
    // under another stand-in's rename.
    let tmp = format!("{record_path}.{}.tmp", process::id());
    fs::write(&tmp, serde_json::to_vec_pretty(&record).unwrap()).unwrap();
    fs::rename(&tmp, &record_path).unwrap();

    if let Ok(path) = env::var("STAND_IN_STARTS") {
        let mut starts = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        writeln!(starts, "{}", process::id()).unwrap();
    }
    log_line(&format!(
        "start {} {}",
        env::args().nth(1).unwrap_or_default(),
        process::id()
    ));

    if let Ok(path) = env::var("STAND_IN_DESCENDANT") {
        // Not waited for: it is meant to outlive any exit that does not take its group down.
        #[allow(clippy::zombie_processes)]
        let descendant = process::Command::new(env::current_exe().unwrap())
            .env("STAND_IN_LINGER_ONLY", "60")
            .spawn()
            .unwrap();
        let tmp = format!("{path}.{}.tmp", process::id());
        fs::write(&tmp, descendant.id().to_string()).unwrap();
        fs::rename(&tmp, &path).unwrap();
    }

    if let Some((set, file)) = signals {
        std::thread::spawn(move || watch_signals(set, file));
    }

    if let Ok(path) = env::var("STAND_IN_STDOUT_WAIT_FOR") {
        // Bounded, so a failed test cannot leave a stand-in polling forever.
        let deadline = Instant::now() + Duration::from_secs(60);
        while !Path::new(&path).exists() {
            if Instant::now() >= deadline {
                eprintln!("stand-in: gave up waiting for {path}");
                process::exit(1);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    let switched = env::var("STAND_IN_STDOUT_SWITCH").is_ok_and(|path| Path::new(&path).exists());
    let stdout = if switched {
        env::var("STAND_IN_STDOUT_THEN")
    } else {
        env::var("STAND_IN_STDOUT")
    };
    if let Ok(text) = stdout {
        print!("{text}");
        io::stdout().flush().unwrap();
    }

    if let Ok(text) = env::var("STAND_IN_STDERR") {
        eprint!("{text}");
    }

    if let Ok(path) = env::var("STAND_IN_REPORT_FILE") {
        write_report(&fs::read(path).unwrap());
    }
    if let Ok(text) = env::var("STAND_IN_REPORT") {
        write_report(text.as_bytes());
    }

    if let Ok(path) = env::var("STAND_IN_AT_GATE") {
        // Atomic like the record, so a test that sees the file knows the report above is written.
        let tmp = format!("{path}.{}.tmp", process::id());
        fs::write(&tmp, "").unwrap();
        fs::rename(&tmp, &path).unwrap();
    }

    if let Ok(path) = env::var("STAND_IN_WAIT_FOR") {
        while !Path::new(&path).exists() {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    if let Some(ms) = env::var("STAND_IN_HOLD_MS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
    {
        std::thread::sleep(Duration::from_millis(ms));
    }

    if let Ok(text) = env::var("STAND_IN_STDOUT_AFTER") {
        print!("{text}");
        io::stdout().flush().unwrap();
    }

    if let Ok(text) = env::var("STAND_IN_REPORT_AFTER") {
        write_report(text.as_bytes());
    }

    if env::var("STAND_IN_HANG").as_deref() == Ok("1") {
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    }

    if let Some(signal) = env::var("STAND_IN_KILL")
        .ok()
        .and_then(|s| s.parse::<i32>().ok())
    {
        // SAFETY: signalling this very process.
        unsafe { libc::kill(libc::getpid(), signal) };
        // A signal this process ignores or handles must not fall through to STAND_IN_EXIT, which
        // a test could mistake for a real exit; 99 is no code a test asks for.
        std::thread::sleep(Duration::from_secs(2));
        process::exit(99);
    }

    let code = env::var("STAND_IN_EXIT")
        .ok()
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    log_line(&format!("exit {}", process::id()));
    process::exit(code);
}

/// Applies `<argv[0]>.script.json`, if it exists, to this process's environment.
///
/// argv[0] as given, not `current_exe`, so a symlink per Project can each have its own script.
/// The nth start of a verb (counted across processes) takes the nth entry of `runs.<verb>`, the
/// last entry once past the end.
fn apply_script() {
    let Some(argv0) = env::args_os().next() else {
        return;
    };
    let mut script_path = argv0;
    script_path.push(".script.json");
    let script_path = PathBuf::from(script_path);
    let Ok(text) = fs::read_to_string(&script_path) else {
        return;
    };
    let script: Value = serde_json::from_str(&text).expect("the script is not JSON");

    let mut vars: Vec<(String, String)> = Vec::new();
    let mut collect = |entry: &Value| {
        for (name, value) in entry.as_object().expect("script variables are an object") {
            vars.push((
                name.clone(),
                value.as_str().expect("a variable is text").into(),
            ));
        }
    };
    if let Some(entry) = script.get("env") {
        collect(entry);
    }
    let verb = env::args().nth(1).unwrap_or_default();
    if let Some(list) = script.get("runs").and_then(|runs| runs.get(&verb)) {
        let list = list.as_array().expect("a verb's runs are a list");
        if !list.is_empty() {
            let nth = claim_run(&script_path, &verb);
            collect(&list[nth.min(list.len() - 1)]);
        }
    }
    for (name, value) in vars {
        // SAFETY: no thread exists yet; main calls this before spawning any.
        unsafe { env::set_var(name, value) };
    }
    if let Some(path) = script.get("log").and_then(Value::as_str) {
        LOG.set(path.into()).unwrap();
    }
}

/// Takes the lowest unclaimed number for `verb`, by creating a file with `create_new` so
/// concurrent stand-ins never share one.
fn claim_run(script_path: &Path, verb: &str) -> usize {
    (0..)
        .find(|n| {
            let mut claim = script_path.as_os_str().to_owned();
            claim.push(format!(".{verb}.{n}"));
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(claim)
            {
                Ok(_) => true,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => false,
                Err(e) => panic!("cannot claim a run: {e}"),
            }
        })
        .unwrap()
}

/// Appends one line to the script's log, if it names one. A single `write` on an O_APPEND file,
/// so lines from concurrent processes never interleave.
fn log_line(line: &str) {
    let Some(path) = LOG.get() else { return };
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    file.write_all(format!("{line}\n").as_bytes()).unwrap();
}

/// Blocks SIGTERM and SIGINT in the calling thread and opens the record `path`.
fn block_signals(path: String) -> (libc::sigset_t, fs::File) {
    let file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    // SAFETY: an all-zero sigset_t is a valid out-parameter for sigemptyset, which then
    // initialises it.
    let mut set: libc::sigset_t = unsafe { std::mem::zeroed() };
    // SAFETY: set outlives these calls; a null old-mask pointer is allowed.
    unsafe {
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
    }
    (set, file)
}

fn watch_signals(set: libc::sigset_t, mut file: fs::File) {
    let exit_on: Option<u32> = env::var("STAND_IN_EXIT_ON_SIGNAL")
        .ok()
        .and_then(|n| n.parse().ok());
    let mut count = 0;
    loop {
        let mut signal = 0;
        // SAFETY: set and signal outlive the call.
        if unsafe { libc::sigwait(&set, &mut signal) } != 0 {
            continue;
        }
        // macOS's sigwait turns an interrupted wait into success without setting `signal`.
        let name = match signal {
            libc::SIGTERM => "TERM",
            libc::SIGINT => "INT",
            _ => continue,
        };
        // Unbuffered, so the line is in the file before anything the test sees afterwards.
        writeln!(file, "{name}").unwrap();
        log_line(&format!("signal {name} {}", process::id()));
        count += 1;
        if exit_on == Some(count) {
            if let Ok(text) = env::var("STAND_IN_REPORT_ON_STOP") {
                write_report(text.as_bytes());
            }
            if let Ok(seconds) = env::var("STAND_IN_LINGER") {
                // Inherits the report descriptor; not waited for. Its own binary, as PATH is not
                // ours.
                #[allow(clippy::zombie_processes)]
                let _lingerer = process::Command::new(env::current_exe().unwrap())
                    .env("STAND_IN_LINGER_ONLY", seconds)
                    .spawn()
                    .unwrap();
            }
            let code = env::var("STAND_IN_EXIT").ok().and_then(|c| c.parse().ok());
            log_line(&format!("exit {}", process::id()));
            process::exit(code.unwrap_or(0));
        }
    }
}

/// Descriptors open in this process, found by probing rather than listing /proc/self/fd, which
/// macOS lacks. The cap keeps a huge descriptor limit from making every record slow, so a
/// descriptor at 1024 or above is never recorded.
fn open_fds() -> Vec<i64> {
    let limit = i64::from(unsafe { libc::getdtablesize() }).min(1024);
    (0..limit)
        .filter(|&fd| unsafe { libc::fcntl(fd as libc::c_int, libc::F_GETFD) } != -1)
        .collect()
}

fn record_tree(root: &Path) -> serde_json::Map<String, Value> {
    let mut out = serde_json::Map::new();
    walk(root, root, &mut out);
    out
}

fn walk(root: &Path, dir: &Path, out: &mut serde_json::Map<String, Value>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let rel = path
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            out.insert(rel, Value::Null);
            walk(root, &path, out);
        } else if kind.is_file() {
            let body = fs::read(&path).unwrap_or_default();
            out.insert(
                rel,
                Value::String(String::from_utf8_lossy(&body).into_owned()),
            );
        }
    }
}

/// The descriptor `SPINDRIFT_REPORT_FD` names, if set and numeric.
fn report_fd() -> Option<i32> {
    env::var("SPINDRIFT_REPORT_FD").ok()?.parse().ok()
}

fn report_fd_is_pipe() -> bool {
    let Some(fd) = report_fd() else { return false };
    // SAFETY: an all-zero stat is a valid out-parameter for fstat.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: st outlives the call.
    unsafe { libc::fstat(fd, &mut st) == 0 && st.st_mode & libc::S_IFMT == libc::S_IFIFO }
}

/// Writes `bytes` verbatim to the report descriptor; nothing when none was given.
fn write_report(bytes: &[u8]) {
    let Some(fd) = report_fd() else { return };
    // SAFETY: the descriptor is the launcher's to use; ManuallyDrop keeps it open afterwards.
    let mut file = std::mem::ManuallyDrop::new(unsafe { fs::File::from_raw_fd(fd) });
    // Logged first: once the bytes land the program may act on them before this process logs.
    log_line(&format!("report {}", process::id()));
    file.write_all(bytes).unwrap();
}
