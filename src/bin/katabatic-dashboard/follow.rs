//! Following the Applied-build link: when it names another build, this process becomes that
//! build's Dashboard, keeping the listening socket so no connection is refused in between.

use std::io::{self, Write};
use std::net::TcpListener;
use std::os::unix::io::{AsRawFd, FromRawFd, IntoRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::Duration;

pub struct Follow {
    pub state_root: PathBuf,
    /// This build, canonicalized: the link naming it is not a move.
    pub build: PathBuf,
    pub interval: Duration,
    /// The `--listen` this process was given, passed on so the new build keeps honouring it.
    pub listen: Option<String>,
}

/// Watches the link on a thread of its own, and replaces the process when it moves. The link
/// is also read straight away, since it may have moved on since this build was chosen.
pub fn watch(follow: Follow, listener: &TcpListener) {
    let listener = match listener.try_clone() {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("katabatic-dashboard: cannot follow the Applied-build link: {error}");
            return;
        }
    };
    let link = follow.state_root.join(katabatic::state_root::APPLIED);
    thread::spawn(move || {
        let mut last = follow.build.clone();
        loop {
            // A link that cannot be resolved is not a move.
            if let Ok(named) = link.canonicalize()
                && named != last
            {
                // Whatever comes of it, this build is not tried again until the link moves on.
                replace(&follow, &named, &listener);
                last = named;
            }
            thread::sleep(follow.interval);
        }
    });
}

fn replace(follow: &Follow, build: &Path, listener: &TcpListener) {
    let mut stdout = io::stdout();
    let _ = writeln!(
        stdout,
        "katabatic-dashboard: replacing itself with {}",
        build.display()
    )
    .and_then(|()| stdout.flush());
    let fd = listener.as_raw_fd();
    let failure = match set_close_on_exec(fd, false) {
        Ok(()) => {
            let mut command = Command::new(build.join("bin").join("katabatic-dashboard"));
            command.arg("--state-root").arg(&follow.state_root);
            if let Some(listen) = &follow.listen {
                command.arg("--listen").arg(listen);
            }
            command.arg("--listener").arg(fd.to_string());
            let failure = command.exec();
            // `exec` leaves SIGPIPE at its default for the program it failed to start.
            // SAFETY: `signal` with SIG_IGN installs no handler code.
            unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
            failure
        }
        Err(error) => error,
    };
    eprintln!(
        "katabatic-dashboard: cannot replace itself with {}: {failure}",
        build.display()
    );
    let _ = set_close_on_exec(fd, true);
}

/// The listener a previous build left open in `fd`, close-on-exec again.
pub fn adopt(fd: RawFd) -> io::Result<TcpListener> {
    set_close_on_exec(fd, true)?;
    // SAFETY: the descriptor is the one the previous build passed on for this, and nothing else
    // in this process owns it.
    let listener = unsafe { TcpListener::from_raw_fd(fd) };
    match listener.local_addr() {
        Ok(_) => Ok(listener),
        Err(error) => {
            // Not a socket after all: leave the descriptor to whatever does own it.
            let _ = listener.into_raw_fd();
            Err(error)
        }
    }
}

fn set_close_on_exec(fd: RawFd, on: bool) -> io::Result<()> {
    // SAFETY: `fcntl` on a descriptor number reads or sets flags only; a closed one is an error.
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
