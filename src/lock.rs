//! The State root lock: one Katabatic per State root.
//!
//! A POSIX record lock on `katabatic.lock`, not `flock(2)`: `F_GETLK` lets a reader ask who holds
//! it without taking it, and names the holder, so nothing is written into the file. The operating
//! system drops the lock when the holder dies.
//!
//! A record lock is dropped when the process closes any descriptor to the file, so nothing else
//! in Katabatic may open the lock file for as long as a `Lock` lives. Children do not inherit it:
//! the standard library opens files close-on-exec.

use std::fs::{File, OpenOptions};
use std::io;
use std::mem;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// The lock file's name, under the State root.
pub const FILE: &str = "katabatic.lock";

/// The State root lock, held until this is dropped or the process ends.
#[derive(Debug)]
pub struct Lock {
    file: File,
}

impl Lock {
    /// The descriptor holding the lock, for a Handoff to pass on.
    pub fn descriptor(&self) -> RawFd {
        self.file.as_raw_fd()
    }

    /// Lets the descriptor, and so the lock, survive an `exec` of this process. Only this one
    /// descriptor may: reopening the lock file anywhere would drop the lock.
    pub fn keep_across_exec(&self) -> io::Result<()> {
        set_close_on_exec(&self.file, false)
    }

    /// Undoes `keep_across_exec` after an exec that failed, so Children do not inherit the lock.
    pub fn close_on_exec(&self) -> io::Result<()> {
        set_close_on_exec(&self.file, true)
    }

    /// Takes over the lock a Handoff left open in descriptor `fd`: the previous program of this
    /// process held it, so it never lapsed. Fails unless `fd` is the lock file of `state_root`.
    /// The descriptor is made close-on-exec again, so Children do not inherit it.
    pub fn adopt(state_root: &Path, fd: RawFd) -> io::Result<Lock> {
        let path = state_root.join(FILE);
        let wrong = |why: String| {
            io::Error::other(format!(
                "handoff descriptor {fd} is not the lock file {}: {why}",
                path.display()
            ))
        };
        // SAFETY: `stat` is plain data, and all zeros is a valid value of every field.
        let mut held: libc::stat = unsafe { mem::zeroed() };
        // SAFETY: `held` is a valid `stat`; a descriptor that is not open only makes this fail.
        if unsafe { libc::fstat(fd, &mut held) } != 0 {
            return Err(wrong(io::Error::last_os_error().to_string()));
        }
        let named = std::fs::metadata(&path).map_err(|e| wrong(e.to_string()))?;
        if (held.st_dev as u64, held.st_ino as u64) != (named.dev(), named.ino()) {
            return Err(wrong("it names another file".into()));
        }
        // SAFETY: `fd` is open and, as the Handoff's contract says, ours alone from here on.
        let file = unsafe { File::from_raw_fd(fd) };
        // Naming the lock file proves nothing: another process may hold the lock. Re-taking a
        // lock this process holds is a no-op; a refusal must not close `fd` on the way out.
        if let Err(error) = set_lock(&file) {
            let refusal = refusal(state_root, &file, error);
            mem::forget(file);
            return Err(refusal);
        }
        set_close_on_exec(&file, true)?;
        Ok(Lock { file })
    }
}

fn set_close_on_exec(file: &File, on: bool) -> io::Result<()> {
    let fd = file.as_raw_fd();
    // SAFETY: the descriptor is open for both calls.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags == -1 {
        return Err(io::Error::last_os_error());
    }
    let flags = if on {
        flags | libc::FD_CLOEXEC
    } else {
        flags & !libc::FD_CLOEXEC
    };
    // SAFETY: as above.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, flags) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A whole-file write-lock request, or a probe for one.
fn whole_file() -> libc::flock {
    // SAFETY: `flock` is plain data, and all zeros is a valid value of every field.
    let mut request: libc::flock = unsafe { mem::zeroed() };
    request.l_type = libc::F_WRLCK as _;
    request.l_whence = libc::SEEK_SET as _;
    request
}

/// The pid of the process holding a conflicting lock on `file`, if there is one.
fn conflicting(file: &File) -> io::Result<Option<i32>> {
    let mut probe = whole_file();
    // SAFETY: `probe` is a valid `flock` and the descriptor is open for the call.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETLK, &mut probe) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok((i64::from(probe.l_type) != i64::from(libc::F_UNLCK)).then_some(probe.l_pid))
}

/// Takes the State root lock, creating the State root if it is not there. Fails, naming the State
/// root and the holder, when another process holds it.
pub fn acquire(state_root: &Path) -> io::Result<Lock> {
    std::fs::create_dir_all(state_root)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(state_root.join(FILE))?;
    match set_lock(&file) {
        Ok(()) => Ok(Lock { file }),
        Err(error) => Err(refusal(state_root, &file, error)),
    }
}

/// Takes the whole-file write lock on `file` without waiting.
fn set_lock(file: &File) -> io::Result<()> {
    let request = whole_file();
    // SAFETY: `request` is a valid `flock` and the descriptor is open for the call.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETLK, &request) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The error for a failed `set_lock`: naming the holder when another process holds the lock.
fn refusal(state_root: &Path, file: &File, error: io::Error) -> io::Error {
    if !matches!(error.raw_os_error(), Some(libc::EAGAIN | libc::EACCES)) {
        return error;
    }
    let holder = match conflicting(file) {
        Ok(Some(0)) => "a process outside this PID namespace".to_string(),
        Ok(Some(pid)) => format!("process {pid}"),
        // The holder may have died between the two calls.
        _ => "a process that could not be identified".to_string(),
    };
    io::Error::new(
        io::ErrorKind::WouldBlock,
        format!(
            "the state root {} is in use by another Katabatic ({holder})",
            state_root.display()
        ),
    )
}

/// The pid of the process holding the State root lock, or `None` when it is free or was never
/// taken. Takes no lock and writes nothing, but cannot see a lock this process holds itself, and
/// closing its descriptor would drop that lock: call it only from a process that holds none.
pub fn holder(state_root: &Path) -> io::Result<Option<i32>> {
    match File::open(state_root.join(FILE)) {
        Ok(file) => conflicting(&file),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Whether Katabatic is running with a State root, as far as the lock can say.
#[derive(Debug)]
pub enum Running {
    Not,
    /// Running as this process.
    Process(i32),
    /// Running, but in a process the kernel cannot name from this PID namespace.
    OutsideNamespace,
    CannotTell(io::Error),
}

/// Whether Katabatic is running with `state_root`, by who holds its lock. Takes no lock, like
/// `holder`, so it has the same caveat: it cannot see a lock this process holds itself, and
/// closing its descriptor would drop that lock: call it only from a process that holds none.
pub fn running(state_root: &Path) -> Running {
    Running::from_holder(holder(state_root))
}

impl Running {
    fn from_holder(holder: io::Result<Option<i32>>) -> Running {
        match holder {
            Ok(None) => Running::Not,
            Ok(Some(0)) => Running::OutsideNamespace,
            Ok(Some(pid)) => Running::Process(pid),
            Err(e) => Running::CannotTell(e),
        }
    }

    /// The one wording of the answer, for every command and the Dashboard.
    pub fn message(&self, state_root: &Path) -> String {
        let root = state_root.display();
        match self {
            Running::Not => format!("Katabatic is not running with the State root {root}"),
            Running::Process(pid) => {
                format!("Katabatic is running as process {pid} with the State root {root}")
            }
            Running::OutsideNamespace => format!(
                "Katabatic is running in a process outside this PID namespace with the State root {root}"
            ),
            Running::CannotTell(e) => {
                format!("cannot tell whether Katabatic is running with the State root {root}: {e}")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(label: &str) -> std::path::PathBuf {
        let root =
            std::env::temp_dir().join(format!("katabatic-lock-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn nothing_runs_in_an_empty_state_root() {
        let root = temp_root("empty");
        let running = running(&root);
        assert!(matches!(running, Running::Not), "{running:?}");
        assert_eq!(
            running.message(&root),
            format!(
                "Katabatic is not running with the State root {}",
                root.display()
            )
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_state_root_that_cannot_be_read_cannot_tell() {
        let root = temp_root("unreadable");
        let file = root.join("not-a-directory");
        std::fs::write(&file, "").unwrap();
        let running = running(&file);
        assert!(matches!(running, Running::CannotTell(_)), "{running:?}");
        let message = running.message(&file);
        assert!(
            message.starts_with(&format!(
                "cannot tell whether Katabatic is running with the State root {}: ",
                file.display()
            )),
            "{message}"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_holder_maps_to_one_answer_and_one_wording() {
        let root = Path::new("/state");
        let answer = |holder| Running::from_holder(holder).message(root);
        assert_eq!(
            answer(Ok(None)),
            "Katabatic is not running with the State root /state"
        );
        assert_eq!(
            answer(Ok(Some(42))),
            "Katabatic is running as process 42 with the State root /state"
        );
        assert_eq!(
            answer(Ok(Some(0))),
            "Katabatic is running in a process outside this PID namespace with the State root /state"
        );
        assert_eq!(
            answer(Err(io::Error::other("boom"))),
            "cannot tell whether Katabatic is running with the State root /state: boom"
        );
    }
}
