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
use std::os::fd::AsRawFd;
use std::path::Path;

/// The lock file's name, under the State root.
pub const FILE: &str = "katabatic.lock";

/// The State root lock, held until this is dropped or the process ends.
#[derive(Debug)]
pub struct Lock {
    _file: File,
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
    Ok((i32::from(probe.l_type) != libc::F_UNLCK).then_some(probe.l_pid))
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
    let request = whole_file();
    // SAFETY: `request` is a valid `flock` and the descriptor is open for the call.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETLK, &request) } == 0 {
        return Ok(Lock { _file: file });
    }
    let error = io::Error::last_os_error();
    if !matches!(error.raw_os_error(), Some(libc::EAGAIN | libc::EACCES)) {
        return Err(error);
    }
    let holder = match conflicting(&file) {
        Ok(Some(0)) => "a process outside this PID namespace".to_string(),
        Ok(Some(pid)) => format!("process {pid}"),
        // The holder may have died between the two calls.
        _ => "a process that could not be identified".to_string(),
    };
    Err(io::Error::new(
        io::ErrorKind::WouldBlock,
        format!(
            "the state root {} is in use by another Katabatic ({holder})",
            state_root.display()
        ),
    ))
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
