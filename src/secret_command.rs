use std::collections::BTreeMap;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// Absolute because the command's search path holds only the directories the
/// description names, so a bare `sh` may not resolve; the Nix build bakes in its own.
const SHELL: &str = match option_env!("KATABATIC_SH") {
    Some(sh) => sh,
    None => "/bin/sh",
};

const POLL: Duration = Duration::from_millis(5);

/// Why a secret command supplied no value. Carries nothing: the command's
/// output, stderr and exit status may be part of a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandProblem {
    Failed,
    Empty,
    TimedOut,
}

/// Runs `command` through `sh -c` with exactly `env`, and returns its stdout
/// with trailing `\r`/`\n` trimmed. `limit` covers both the exit and stdout
/// reaching EOF.
pub fn run(
    command: &str,
    env: &BTreeMap<String, String>,
    limit: Duration,
) -> Result<String, CommandProblem> {
    let deadline = Instant::now() + limit;
    let mut child = Command::new(SHELL)
        .args(["-c", command])
        .env_clear()
        .envs(env)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|_| CommandProblem::Failed)?;
    let mut stdout = child.stdout.take().expect("stdout was piped");
    // Read on this thread, bounded by the deadline: a reader thread blocked on
    // a pipe that an escaped grandchild keeps open could never be stopped, and
    // would leak itself and the descriptor on every call.
    let bytes = match read_until(&mut stdout, deadline) {
        Ok(bytes) => bytes,
        Err(problem) => return Err(abandon(child, problem)),
    };
    drop(stdout);

    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(POLL),
            Ok(None) => return Err(abandon(child, CommandProblem::TimedOut)),
            Err(_) => return Err(abandon(child, CommandProblem::Failed)),
        }
    };
    if !status.success() {
        return Err(CommandProblem::Failed);
    }
    let text = String::from_utf8(bytes).map_err(|_| CommandProblem::Failed)?;
    match text.trim_end_matches(['\r', '\n']) {
        "" => Err(CommandProblem::Empty),
        value => Ok(value.to_string()),
    }
}

/// Kills the whole process group (a grandchild may be what holds the stdout
/// pipe open), reaps the shell, and hands back `problem`.
fn abandon(mut child: Child, problem: CommandProblem) -> CommandProblem {
    // SAFETY: plain syscall; the child leads its own group (`process_group(0)`).
    unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
    let _ = child.wait();
    problem
}

/// Reads `pipe` to EOF, giving up with `TimedOut` at `deadline`.
fn read_until(pipe: &mut ChildStdout, deadline: Instant) -> Result<Vec<u8>, CommandProblem> {
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        // Round up so a sub-millisecond remainder cannot spin at timeout 0.
        let millis = remaining
            .as_millis()
            .saturating_add(1)
            .min(i32::MAX as u128) as libc::c_int;
        let mut fds = libc::pollfd {
            fd: pipe.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `fds` is a valid pollfd and the count is 1.
        match unsafe { libc::poll(&mut fds, 1, millis) } {
            0 if Instant::now() >= deadline => return Err(CommandProblem::TimedOut),
            0 => {}
            n if n < 0 => {
                if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    return Err(CommandProblem::Failed);
                }
            }
            // Readable, or hung up: either way this read cannot block.
            _ => match pipe.read(&mut chunk) {
                Ok(0) => return Ok(bytes),
                Ok(n) => bytes.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return Err(CommandProblem::Failed),
            },
        }
    }
}
