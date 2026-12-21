//! Stand-in for a Project's launcher, used by the integration tests.
//!
//! It records what it was started with (to `STAND_IN_RECORD`) and then
//! behaves as directed by `STAND_IN_*` variables. Being an example, it is
//! never part of an operator's build.
//!
//! Where it would exit with `STAND_IN_EXIT`, `STAND_IN_KILL=<signal number>`
//! makes it send that signal to itself instead, after any report lines are
//! written.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{self, Write};
use std::os::fd::FromRawFd;
use std::path::Path;
use std::process;
use std::time::Duration;

use serde_json::{Value, json};

fn main() {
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

    // Atomic so a test never reads a half-written record.
    let tmp = format!("{record_path}.tmp");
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

    if let Ok(text) = env::var("STAND_IN_STDOUT") {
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

    if let Ok(path) = env::var("STAND_IN_WAIT_FOR") {
        while !Path::new(&path).exists() {
            std::thread::sleep(Duration::from_millis(10));
        }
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
    process::exit(code);
}

/// Descriptors open in this process, excluding the one `read_dir` itself holds
/// (the only one whose link target is /proc/self/fd's own directory).
fn open_fds() -> Vec<i64> {
    let own_dir = fs::canonicalize("/proc/self/fd").unwrap();
    let mut fds: Vec<i64> = fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(|e| {
            let e = e.ok()?;
            let fd: i64 = e.file_name().to_str()?.parse().ok()?;
            let target = fs::read_link(e.path()).ok()?;
            (target != own_dir).then_some(fd)
        })
        .collect();
    fds.sort();
    fds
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
    file.write_all(bytes).unwrap();
}
