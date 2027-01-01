//! Choosing the State root. Every command must land on the same directory, so the rule lives
//! here and nowhere else; it is resolved before any configuration is read.

use std::ffi::OsString;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

/// The Applied-build link's name, under the State root.
pub const APPLIED: &str = "applied";

/// Why no State root could be chosen.
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// Neither the setting, `XDG_STATE_HOME` nor `HOME` gave a State root.
    Unset,
    /// The setting is the empty path.
    Empty,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Error::Unset => "cannot choose the State root: neither XDG_STATE_HOME nor HOME is set",
            Error::Empty => "the State root setting is empty",
        })
    }
}

impl std::error::Error for Error {}

/// The State root: the setting as given, else `$XDG_STATE_HOME/katabatic`, else
/// `$HOME/.local/state/katabatic`. Does not create the directory.
pub fn resolve(
    setting: Option<&Path>,
    var: impl Fn(&str) -> Option<OsString>,
) -> Result<PathBuf, Error> {
    if let Some(given) = setting {
        // An empty path would make the root, and the link under it, relative to the working
        // directory, and creating it is a silent no-op.
        if given.as_os_str().is_empty() {
            return Err(Error::Empty);
        }
        return Ok(given.to_path_buf());
    }
    // The XDG Base Directory spec says a relative or empty value is invalid and to be ignored.
    let xdg = var("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute());
    match xdg {
        Some(xdg) => Ok(xdg.join("katabatic")),
        None => match var("HOME").filter(|home| !home.is_empty()) {
            Some(home) => Ok(PathBuf::from(home).join(".local/state/katabatic")),
            None => Err(Error::Unset),
        },
    }
}

/// [`resolve`] against the process environment.
pub fn from_env(setting: Option<&Path>) -> Result<PathBuf, Error> {
    resolve(setting, |name| std::env::var_os(name))
}

/// The directory every Project's state directory sits in, under the State root.
pub fn projects(root: &Path) -> PathBuf {
    root.join("projects")
}

/// Where the named Project's state directory lives; nothing is created.
pub fn project_dir(root: &Path, name: &str) -> PathBuf {
    projects(root).join(name)
}

/// The name of a kept log: `katabatic-<kind>-<nanos>-<sequence>.log`. This is the one rule for
/// Children's and Errands' logs, so [`is_log_name`] can tell a kept log by its name alone.
pub fn log_name(kind: &str, nanos: u128, sequence: u64) -> String {
    format!("katabatic-{kind}-{nanos}-{sequence}.log")
}

/// Whether `name` is shaped as [`log_name`] makes it: a kind of one or more `-`-separated words of
/// lowercase letters, then two numbers. Other `katabatic-` files in a state directory are not logs.
pub fn is_log_name(name: &str) -> bool {
    let Some(rest) = name
        .strip_prefix("katabatic-")
        .and_then(|rest| rest.strip_suffix(".log"))
    else {
        return false;
    };
    let mut parts = rest.rsplitn(3, '-');
    let (Some(sequence), Some(nanos), Some(kind)) = (parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    digits(sequence)
        && digits(nanos)
        && kind
            .split('-')
            .all(|word| !word.is_empty() && word.bytes().all(|b| b.is_ascii_lowercase()))
}

/// The build the State root's link names, or `None` when nothing has been Applied. Does not check
/// that the build is still there.
pub fn applied(root: &Path) -> io::Result<Option<PathBuf>> {
    match std::fs::read_link(root.join(APPLIED)) {
        Ok(build) => Ok(Some(build)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// The Applied build's description, read the one way every command and the Dashboard read it, so
/// they all fail in the same words. The link is resolved first: a build that is not there is
/// "nothing Applied", not an unreadable description.
pub fn applied_description(root: &Path) -> Result<crate::description::Description, String> {
    let build = root.join(APPLIED).canonicalize().map_err(|e| {
        format!(
            "nothing is Applied at {}: a build must be Applied first ({e})",
            root.display()
        )
    })?;
    crate::description::read(&build.join("description.json")).map_err(|e| e.to_string())
}

/// How long a build gets to answer [`takes_up_children`] before it counts as unanswered.
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// The most descriptors the probe's child marks close-on-exec, however high the limit is set.
const PROBE_FD_CAP: libc::rlim_t = 65536;

/// Whether `build` takes up Children handed across a Handoff. `Some(true)` when it says so,
/// `Some(false)` when it refuses (a build that predates the Handoff of Children answers with its
/// usage error) or has no `bin/katabatic` to ask. `None` when no answer could be had this time: the
/// build could not be started, or did not exit within [`PROBE_TIMEOUT`] and was killed. A caller
/// should not remember `None`. Touches nothing of the State root, and the probe inherits none of
/// this process's descriptors.
pub fn takes_up_children(build: &Path) -> Option<bool> {
    match ask_takes_up_children(build) {
        Ok(answer) => answer,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Some(false),
        Err(_) => None,
    }
}

/// As [`takes_up_children`], but a build whose program cannot be started to ask is an error, a
/// missing `bin/katabatic` included: it could not be started to replace a program either.
pub fn ask_takes_up_children(build: &Path) -> io::Result<Option<bool>> {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;

    // Read here: pre_exec runs between fork and exec, where only async-signal-safe calls are fine.
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` is a valid out-pointer for the call.
    let known = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } == 0;
    let highest = if known {
        limit.rlim_cur.min(PROBE_FD_CAP)
    } else {
        PROBE_FD_CAP
    } as libc::c_int;

    let mut command = std::process::Command::new(build.join("bin").join("katabatic"));
    command
        .arg("takes-up-children")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // The State root lock and the crossed report pipes are open, and must stay so here for the
    // exec that forwards them; the probe must not keep them alive. Marked, not closed: std reports
    // an exec failure to the parent through a close-on-exec pipe of its own.
    // SAFETY: only `fcntl` runs in the hook, which is async-signal-safe and allocates nothing.
    unsafe {
        command.pre_exec(move || {
            for fd in 3..highest {
                let flags = libc::fcntl(fd, libc::F_GETFD);
                if flags >= 0 {
                    libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
                }
            }
            Ok(())
        });
    }
    let mut probe = match command.spawn() {
        Ok(probe) => probe,
        Err(e) if passing_spawn_error(&e) => return Ok(None),
        Err(e) => return Err(e),
    };
    let deadline = std::time::Instant::now() + PROBE_TIMEOUT;
    loop {
        match probe.try_wait() {
            Ok(Some(status)) => return Ok(Some(status.success())),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            _ => {
                let _ = probe.kill();
                let _ = probe.wait();
                return Ok(None);
            }
        }
    }
}

/// Whether a failed spawn reflects a shortage of the moment (fork or descriptors) rather than a
/// build that cannot be started, so the probe is asked again at the next input.
fn passing_spawn_error(e: &io::Error) -> bool {
    matches!(
        e.raw_os_error(),
        Some(libc::EAGAIN | libc::EMFILE | libc::ENFILE | libc::ENOMEM)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_log_name_is_recognised_for_every_kind_of_log() {
        for kind in [
            "child",
            "demand",
            "late-merge-sweep",
            "box-build",
            "runtime-check",
        ] {
            assert!(
                is_log_name(&log_name(kind, 1700000000000000000, 3)),
                "{kind}"
            );
        }
        assert_eq!(log_name("demand", 12, 3), "katabatic-demand-12-3.log");
    }

    #[test]
    fn a_name_that_is_not_a_kept_log_is_not_recognised() {
        for name in [
            "katabatic-stamp.json",
            "katabatic--1-2.log",
            "katabatic-demand-old.log",
            "katabatic-demand-1.log",
            "katabatic-demand-1-2.log.tmp",
            "katabatic-Demand-1-2.log",
            "katabatic-demand--1-2.log",
            "katabatic-demand-1-.log",
            "demand-1-2.log",
        ] {
            assert!(!is_log_name(name), "{name}");
        }
    }

    #[test]
    fn a_projects_state_directory_is_named_from_the_root_and_the_name_alone() {
        let root = Path::new("/r");
        assert_eq!(projects(root), Path::new("/r/projects"));
        assert_eq!(project_dir(root, "p"), Path::new("/r/projects/p"));
    }

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> + use<> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| OsString::from(value))
        }
    }

    #[test]
    fn the_setting_wins_over_the_environment() {
        let vars = env(&[("XDG_STATE_HOME", "/xdg"), ("HOME", "/home/me")]);
        let root = resolve(Some(Path::new("/given")), vars);
        assert_eq!(root, Ok(PathBuf::from("/given")));
    }

    #[test]
    fn xdg_state_home_holds_a_katabatic_directory() {
        let vars = env(&[("XDG_STATE_HOME", "/xdg"), ("HOME", "/home/me")]);
        assert_eq!(resolve(None, vars), Ok(PathBuf::from("/xdg/katabatic")));
    }

    #[test]
    fn without_xdg_state_home_it_is_under_home() {
        let vars = env(&[("HOME", "/home/me")]);
        let root = resolve(None, vars);
        assert_eq!(root, Ok(PathBuf::from("/home/me/.local/state/katabatic")));
    }

    #[test]
    fn an_empty_home_counts_as_unset() {
        let vars = env(&[("HOME", "")]);
        assert_eq!(resolve(None, vars), Err(Error::Unset));
    }

    #[test]
    fn nothing_set_is_an_error_that_says_so() {
        let error = resolve(None, env(&[])).unwrap_err();
        assert_eq!(
            error.to_string(),
            "cannot choose the State root: neither XDG_STATE_HOME nor HOME is set"
        );
    }

    #[test]
    fn an_empty_or_relative_xdg_state_home_counts_as_unset() {
        for xdg in ["", "relative/state"] {
            let vars = env(&[("XDG_STATE_HOME", xdg), ("HOME", "/home/me")]);
            let root = resolve(None, vars);
            assert_eq!(
                root,
                Ok(PathBuf::from("/home/me/.local/state/katabatic")),
                "XDG_STATE_HOME={xdg:?}"
            );
        }
    }

    #[test]
    fn an_empty_setting_is_refused() {
        let vars = env(&[("XDG_STATE_HOME", "/xdg"), ("HOME", "/home/me")]);
        assert_eq!(resolve(Some(Path::new("")), vars), Err(Error::Empty));
    }

    #[test]
    fn applied_is_the_build_the_link_names_and_none_without_a_link() {
        let root = std::env::temp_dir().join(format!("katabatic-applied-{}", std::process::id()));
        // A run that panicked left its directory, and the pid can come round again.
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        assert_eq!(applied(&root).unwrap(), None);
        std::os::unix::fs::symlink("/some/build", root.join(APPLIED)).unwrap();
        assert_eq!(applied(&root).unwrap(), Some(PathBuf::from("/some/build")));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn nothing_applied_says_so_with_the_cause() {
        let root = std::env::temp_dir().join(format!("katabatic-noapplied-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let why = applied_description(&root).unwrap_err();
        assert!(
            why.starts_with(&format!(
                "nothing is Applied at {}: a build must be Applied first (",
                root.display()
            )),
            "{why}"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn an_unreadable_description_is_the_description_readers_own_error() {
        let root = std::env::temp_dir().join(format!("katabatic-baddesc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let build = root.join("build");
        std::fs::create_dir_all(&build).unwrap();
        std::fs::write(build.join("description.json"), "not json").unwrap();
        std::os::unix::fs::symlink(&build, root.join(APPLIED)).unwrap();
        let canonical = build.canonicalize().unwrap();
        let expected = crate::description::read(&canonical.join("description.json"))
            .unwrap_err()
            .to_string();
        assert_eq!(applied_description(&root).unwrap_err(), expected);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_applied_builds_description_is_read() {
        let root = std::env::temp_dir().join(format!("katabatic-gooddesc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let build = root.join("build");
        std::fs::create_dir_all(&build).unwrap();
        let text = include_str!("../tests/fixtures/description.json");
        std::fs::write(build.join("description.json"), text).unwrap();
        std::os::unix::fs::symlink(&build, root.join(APPLIED)).unwrap();
        assert!(applied_description(&root).is_ok());
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A build directory whose `bin/katabatic` is the given shell script.
    fn build_with(name: &str, script: &str) -> PathBuf {
        let build = std::env::temp_dir().join(format!("katabatic-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&build);
        std::fs::create_dir_all(build.join("bin")).unwrap();
        // `install` writes the executable in its own process: a concurrent test's fork would
        // otherwise inherit our write fd, and exec of a file open for writing fails ETXTBSY.
        let source = build.join("katabatic.src");
        std::fs::write(&source, format!("#!/bin/sh\n{script}\n")).unwrap();
        let installed = std::process::Command::new("install")
            .args(["-m", "755"])
            .arg(&source)
            .arg(build.join("bin").join("katabatic"))
            .status()
            .unwrap();
        assert!(installed.success());
        build
    }

    #[test]
    fn a_spawn_that_fails_for_want_of_resources_is_unanswered_not_unstartable() {
        for errno in [libc::EAGAIN, libc::EMFILE, libc::ENFILE, libc::ENOMEM] {
            assert!(passing_spawn_error(&io::Error::from_raw_os_error(errno)));
        }
        for errno in [libc::ENOENT, libc::EACCES, libc::ENOEXEC] {
            assert!(!passing_spawn_error(&io::Error::from_raw_os_error(errno)));
        }
    }

    #[test]
    fn a_build_that_does_not_answer_in_time_is_neither_yes_nor_no() {
        let build = build_with("probe-hangs", "exec sleep 60");
        let started = std::time::Instant::now();
        assert_eq!(takes_up_children(&build), None);
        assert!(started.elapsed() < std::time::Duration::from_secs(30));
        std::fs::remove_dir_all(&build).unwrap();
    }

    #[test]
    fn the_probe_does_not_inherit_descriptors_that_cross_an_exec() {
        use std::os::fd::{AsRawFd, FromRawFd};
        let opened = std::fs::File::open("/dev/null").unwrap();
        // Above 255: dash keeps its script on fd 10 and bash on 255, so a held fd there would
        // collide with the shell's own script fd.
        // SAFETY: `opened` is open; F_DUPFD returns a new inheritable descriptor or -1.
        let fd = unsafe { libc::fcntl(opened.as_raw_fd(), libc::F_DUPFD, 300) };
        assert_ne!(fd, -1, "F_DUPFD to 300+: {}", io::Error::last_os_error());
        // SAFETY: `fd` is a fresh descriptor nothing else owns.
        let _held = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
        drop(opened);
        // Exits 0 only when the descriptor is not there.
        let build = build_with("probe-inherits", &format!("! [ -e /dev/fd/{fd} ]"));
        assert_eq!(takes_up_children(&build), Some(true));
        // Still open here, as the exec that forwards it needs.
        // SAFETY: `_held` keeps `fd` open; F_GETFD only reads its flags.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        assert_eq!(flags & libc::FD_CLOEXEC, 0);
        std::fs::remove_dir_all(&build).unwrap();
    }
}
