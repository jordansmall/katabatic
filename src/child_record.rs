//! Katabatic's own record of each running Child, kept under the State root. Not a Published
//! surface: a later Katabatic reads these to find the Children an earlier one left running.

use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::child::{self, NoteClass, Outcome, RecoverOutcome};
use crate::subject::Subject;

/// Beside `projects/`, `events/`, `roots/`, `status.json`, `katabatic.lock` and `applied`, none of
/// which it may collide with.
pub const DIR: &str = "children";

/// What tells a process apart from a later one with the same id: its start time as the operating
/// system reports it. Only compared for equality; the unit differs by platform.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Token(pub u64);

/// New fields get `#[serde(default)]` so a record written by an earlier Katabatic still reads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub id: u64,
    /// The Child's identity, minted before it started; absent in a record an earlier Katabatic wrote.
    #[serde(default)]
    pub child_id: Option<String>,
    pub project: String,
    /// `recover`, `research`, `security` or `work`.
    pub kind: String,
    pub slot: u32,
    /// The Applied build the Child's Katabatic ran from.
    pub build: PathBuf,
    pub launcher_pid: u32,
    pub launcher_token: Token,
    /// Seconds since the Unix epoch.
    pub started_at: u64,
    #[serde(default)]
    pub claimed: bool,
    #[serde(default)]
    pub issue: Option<String>,
    /// The Security source a `security` Child claimed, in place of an issue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub log: PathBuf,
    pub pin: String,
    /// The spindrift version that built the Child's harness.
    pub spindrift_version: String,
    /// The Model account the Child started under; written as `null` for the host's, which a
    /// record with no such field (written before it existed) also reads as.
    #[serde(default, rename = "model_account")]
    pub model_acct: Option<String>,
    /// Absent when the Configuration was built from a dirty tree.
    #[serde(default)]
    pub configuration_revision: Option<String>,
    /// Set while the Child is handed over to the next program of this process. Boxed to keep
    /// `Record`, which rides in messages, small.
    #[serde(default)]
    pub crossing: Option<Box<Crossing>>,
}

/// What a release gave back of a running Child, kept so the program a Handoff replaces this one
/// with can take the Child up again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Crossing {
    /// The Katabatic that released the Child. Pids are reused, so the fd here is only this
    /// process's own, inherited across its exec, if the pid and `owner_token` both match.
    pub owner_pid: u32,
    pub owner_token: Token,
    /// The report pipe's descriptor number, valid only in the owner's process.
    pub pipe_fd: i32,
    pub unread: Vec<u8>,
    pub skipping: bool,
    /// Kept whole, not as the record's `started_at` seconds, because the time limit is counted
    /// on from it.
    pub start: SystemTime,
    pub claim: Option<ClaimRecord>,
    pub settled: Option<SettledRecord>,
    pub pass_logs: Vec<PathBuf>,
    pub requests: u32,
    pub aborted: Option<SystemTime>,
    pub exit: Option<ExitRecord>,
    /// Whether a `WaitBegan` was sent and its `WaitEnded` not yet.
    #[serde(default)]
    pub waiting: bool,
}

/// `child::Claim`, which is not itself a Serde type.
///
/// An issue claim serializes as `"issue":"<n>"` ahead of `at` and `record_id`, as it did when
/// `issue` was a plain field: the previous build reads `issue` as a required String.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimRecord {
    #[serde(flatten)]
    pub subject: SubjectRecord,
    pub at: SystemTime,
    pub record_id: Option<String>,
}

/// `subject::Subject`, which is not itself a Serde type.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubjectRecord {
    Issue(String),
    Source(String),
}

/// `child::Settled`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettledRecord {
    pub note: Option<NoteClass>,
    pub why: Option<String>,
    pub outcome: Option<Outcome>,
    pub pr_url: Option<String>,
    pub record_id: Option<String>,
    pub recover: Option<RecoverOutcome>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// `child::Exit`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExitRecord {
    Exited {
        code: Option<i32>,
        signal: Option<i32>,
    },
    TimedOut {
        time_limit: Duration,
    },
}

pub fn directory(state_root: &Path) -> PathBuf {
    state_root.join(DIR)
}

/// The file a Child's record lives in. Child ids restart at 1 in every Katabatic, so the launcher
/// (which the record names anyway) is part of the name: a record kept for a later start to find
/// is never overwritten by a new Katabatic's Child of the same id.
pub fn path(state_root: &Path, record: &Record) -> PathBuf {
    directory(state_root).join(format!(
        "{}-{}-{}.json",
        record.launcher_pid, record.launcher_token.0, record.id
    ))
}

/// Replace the Child's record. It is written beside the target and renamed into place, so a
/// reader sees the old record or the new one, never a part.
pub fn write(state_root: &Path, record: &Record) -> io::Result<()> {
    fs::create_dir_all(directory(state_root))?;
    write_to(&path(state_root, record), record)
}

fn write_to(target: &Path, record: &Record) -> io::Result<()> {
    let mut text = serde_json::to_string_pretty(record).map_err(io::Error::other)?;
    text.push('\n');
    crate::whole_file::replace(target, text.as_bytes())
}

/// The start time the operating system reports for `pid`, or `None` when no such process exists
/// or it is a zombie. A zombie reads as gone: an orphan nobody reaps stays one for good.
#[cfg(target_os = "linux")]
pub fn start_token(pid: u32) -> Option<Token> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_stat(&stat)
}

/// The command name is in parentheses and may itself hold spaces and parentheses, so the fields
/// are counted from the last `)`.
#[cfg(target_os = "linux")]
fn parse_stat(stat: &str) -> Option<Token> {
    let rest = &stat[stat.rfind(')')? + 1..];
    let mut fields = rest.split_whitespace();
    // `rest` starts at field 3, the state; the start time is field 22, in clock ticks since boot.
    if matches!(fields.next()?, "Z" | "X") {
        return None;
    }
    fields.nth(18)?.parse().ok().map(Token)
}

#[cfg(target_os = "macos")]
pub fn start_token(pid: u32) -> Option<Token> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let got = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    if got != size || info.pbi_status == libc::SZOMB {
        return None;
    }
    Some(Token(
        info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec,
    ))
}

/// Whether the live process `pid` is the one that had `token`, not a later one with the same id.
pub fn alive_as(pid: u32, token: Token) -> bool {
    start_token(pid) == Some(token)
}

/// This process's own start token. An exec keeps it, which is what lets a Handoff's new program
/// tell a crossing its predecessor wrote from one left by an unrelated process of the same id.
pub fn own_token() -> Option<Token> {
    start_token(std::process::id())
}

/// Send `signal` to the record's launcher, only if it is still the process the record names; the
/// identity is checked immediately before `kill`, never earlier. Returns whether it was sent.
///
/// The check and the signal are not atomic, so a recycled pid in between is still possible but
/// needs a process to exit and the id to be reissued within microseconds.
pub fn signal_if_alive(record: &Record, signal: libc::c_int) -> bool {
    if !record.is_alive() {
        return false;
    }
    let Ok(pid) = libc::pid_t::try_from(record.launcher_pid) else {
        return false;
    };
    unsafe { libc::kill(pid, signal) == 0 }
}

impl Record {
    /// Gives a record an earlier build wrote without an identity one, minted for the time the
    /// Child started so it sorts with the Children of that time. Returns whether an identity was
    /// minted. Without OS randomness the Child is still taken up, just without an identity.
    fn mint_missing_identity(&mut self) -> bool {
        if self.child_id.is_some() {
            return false;
        }
        match crate::identity::Generator::new()
            .next(UNIX_EPOCH + Duration::from_secs(self.started_at))
        {
            Ok(id) => {
                self.child_id = Some(id);
                true
            }
            Err(e) => {
                eprintln!("katabatic: cannot give Child {} an identity: {e}", self.id);
                false
            }
        }
    }

    /// Whether the launcher this record names is still running.
    pub fn is_alive(&self) -> bool {
        alive_as(self.launcher_pid, self.launcher_token)
    }

    /// The Child as it was released, with `pipe` as its report pipe, from the `crossing` taken out
    /// of this record. The caller makes `pipe` from `Crossing::pipe_fd` with `OwnedFd::from_raw_fd`,
    /// which is sound only once `Crossing::owned_by` this process and the descriptor was
    /// inherited across its own exec; nothing here checks that.
    pub fn released(&self, crossing: Crossing, pipe: OwnedFd) -> child::Released {
        child::Released {
            pid: self.launcher_pid,
            report_pipe: pipe,
            unread: crossing.unread,
            skipping: crossing.skipping,
            start: crossing.start,
            child_log: self.log.clone(),
            claim: crossing.claim.map(|c| child::Claim {
                subject: match c.subject {
                    SubjectRecord::Issue(issue) => Subject::Issue(issue),
                    SubjectRecord::Source(source) => Subject::Source(source),
                },
                at: c.at,
                record_id: c.record_id,
            }),
            settled: crossing.settled.map(|s| child::Settled {
                note: s.note,
                why: s.why,
                outcome: s.outcome,
                pr_url: s.pr_url,
                record_id: s.record_id,
                recover: s.recover,
                reason: s.reason,
            }),
            waiting: crossing.waiting,
            pass_logs: crossing.pass_logs,
            requests: crossing.requests,
            aborted: crossing.aborted,
            exit: crossing.exit.map(|e| match e {
                ExitRecord::Exited { code, signal } => child::Exit::Exited { code, signal },
                ExitRecord::TimedOut { time_limit } => child::Exit::TimedOut { time_limit },
            }),
        }
    }
}

impl Crossing {
    /// What `released` holds, for `owner_pid` (this process) with `owner_token`. The pipe stays
    /// open and owned by `released`: only its descriptor number is kept.
    pub fn of(released: &child::Released, owner_pid: u32, owner_token: Token) -> Crossing {
        Crossing {
            owner_pid,
            owner_token,
            pipe_fd: released.report_pipe.as_raw_fd(),
            unread: released.unread.clone(),
            skipping: released.skipping,
            start: released.start,
            claim: released.claim.as_ref().map(|c| ClaimRecord {
                subject: match &c.subject {
                    Subject::Issue(issue) => SubjectRecord::Issue(issue.clone()),
                    Subject::Source(source) => SubjectRecord::Source(source.clone()),
                },
                at: c.at,
                record_id: c.record_id.clone(),
            }),
            settled: released.settled.as_ref().map(|s| SettledRecord {
                note: s.note,
                why: s.why.clone(),
                outcome: s.outcome,
                pr_url: s.pr_url.clone(),
                record_id: s.record_id.clone(),
                recover: s.recover,
                reason: s.reason.clone(),
            }),
            pass_logs: released.pass_logs.clone(),
            requests: released.requests,
            aborted: released.aborted,
            exit: released.exit.as_ref().map(|e| match *e {
                child::Exit::Exited { code, signal } => ExitRecord::Exited { code, signal },
                child::Exit::TimedOut { time_limit } => ExitRecord::TimedOut { time_limit },
            }),
            waiting: released.waiting,
        }
    }

    /// Whether this process is the one that wrote the crossing, the same process after its exec:
    /// the same id and the same start token. Anything else holds no descriptor of ours.
    pub fn owned_by(&self, pid: u32, token: Token) -> bool {
        self.owner_pid == pid && self.owner_token == token
    }
}

/// Delete the Child's record; one already gone is not an error.
pub fn remove(state_root: &Path, record: &Record) -> io::Result<()> {
    match fs::remove_file(path(state_root, record)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Sets or clears close-on-exec on the open descriptor `fd`. A Child's report pipe is cleared to
/// cross a Handoff and set again as soon as the new program owns it, so no later launcher
/// inherits it.
pub fn close_on_exec(fd: RawFd, on: bool) -> io::Result<()> {
    // SAFETY: a descriptor that is not open only makes the call fail.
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

/// Whether `fd` is an open pipe other than stdin, stdout or stderr.
fn is_inherited_pipe(fd: RawFd) -> bool {
    // SAFETY: `stat` is plain data, and all zeros is a valid value of every field.
    let mut info: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is a valid `stat`; a descriptor that is not open only makes this fail.
    fd > 2
        && unsafe { libc::fstat(fd, &mut info) } == 0
        && info.st_mode & libc::S_IFMT == libc::S_IFIFO
}

/// The Children the program this one replaced, in this same process, handed over: every record
/// whose crossing this process wrote, in id order, each with its report pipe made close-on-exec
/// again. Each record is rewritten without its crossing, so the descriptor number it held is
/// never taken for a pipe again. Fails on the first record it cannot supervise (its descriptor
/// is not an inherited pipe, is another Child's, or cannot be made close-on-exec): that Child
/// would run on unsupervised and uncounted. Its record keeps the crossing, so the next start
/// without a Handoff finds it as a leftover.
///
/// The `bool` is whether the record had no identity and was given one here: that Child has no
/// `children_v1` row yet.
pub fn take_crossed(state_root: &Path) -> io::Result<Vec<(Record, child::Released, bool)>> {
    let Some(token) = own_token() else {
        return Ok(Vec::new());
    };
    let pid = std::process::id();
    let mut taken: Vec<(Record, child::Released, bool)> = Vec::new();
    for (_, mut record) in read_all(state_root) {
        // Taking it out of the in-memory record loses nothing: a record that fails below is never
        // written back.
        let Some(crossing) = record.crossing.take_if(|c| c.owned_by(pid, token)) else {
            continue;
        };
        let fd = crossing.pipe_fd;
        if !is_inherited_pipe(fd)
            || taken
                .iter()
                .any(|(_, r, _)| r.report_pipe.as_raw_fd() == fd)
        {
            return Err(io::Error::other(format!(
                "Child {} crossed with descriptor {fd}, which is no pipe of ours",
                record.id
            )));
        }
        // SAFETY: `fd` is an open pipe, no other taken Child holds it, and the record names this
        // process as the one that left it open across its own exec.
        let pipe = unsafe { OwnedFd::from_raw_fd(fd) };
        if let Err(e) = close_on_exec(fd, true) {
            return Err(io::Error::other(format!(
                "cannot take up Child {}'s pipe: {e}",
                record.id
            )));
        }
        let minted = record.mint_missing_identity();
        let released = record.released(*crossing, pipe);
        if let Err(e) = write(state_root, &record) {
            eprintln!(
                "katabatic: cannot rewrite the record of Child {}: {e}",
                record.id
            );
        }
        taken.push((record, released, minted));
    }
    taken.sort_by_key(|(record, _, _)| record.id);
    Ok(taken)
}

/// How often the leftover Children are looked at while waiting for them to exit.
const POLL: Duration = Duration::from_millis(50);

/// How long a launcher has to take the SIGTERM before the SIGINT goes anyway. It must exceed
/// `MACOS_DRAIN_PAUSE`, or the fallback would fire before that pause could end.
const TAKE_BOUND: Duration = Duration::from_secs(2);

/// How long after the SIGTERM macOS counts it as taken.
#[cfg(target_os = "macos")]
const MACOS_DRAIN_PAUSE: Duration = Duration::from_secs(1);
#[cfg(target_os = "macos")]
const _: () = assert!(TAKE_BOUND.as_millis() > MACOS_DRAIN_PAUSE.as_millis());

/// What `settle_leftovers` found out about a Child an earlier Katabatic left a record of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leftover {
    /// Its launcher was already gone when the record was read; the record is removed.
    Gone,
    /// Its launcher is alive and was asked to drain and then abort.
    Asked,
    /// Its launcher exited during the wait; the record is removed.
    Ended,
}

/// A live launcher that has been sent SIGTERM and not yet SIGINT.
struct Draining {
    file: PathBuf,
    record: Record,
    termed_at: Instant,
    aborted: bool,
}

/// Whether the launcher of `record` has taken the SIGTERM it was sent. Two signals pending at once
/// are delivered lowest number first, so SIGINT sent before SIGTERM is taken would arrive first.
#[cfg(target_os = "linux")]
fn drain_taken(record: &Record, _termed_at: Instant) -> bool {
    let Ok(status) = fs::read_to_string(format!("/proc/{}/status", record.launcher_pid)) else {
        return true;
    };
    let pending = |key: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok())
            .unwrap_or(0)
    };
    // ShdPnd holds what was sent to the process, SigPnd what was sent to its main thread.
    (pending("ShdPnd:") | pending("SigPnd:")) & (1 << (libc::SIGTERM - 1)) == 0
}

/// macOS gives no way to read another process's pending signals, so the SIGTERM counts as taken
/// after a fixed pause.
#[cfg(target_os = "macos")]
fn drain_taken(_record: &Record, termed_at: Instant) -> bool {
    termed_at.elapsed() >= MACOS_DRAIN_PAUSE
}

/// Deal with the Children an earlier Katabatic left records of, before this one starts anything.
/// A launcher that is gone loses its record, never a signal. One still alive gets the two stop
/// requests a launcher counts, SIGTERM at once and SIGINT once it has taken the SIGTERM or
/// `TAKE_BOUND` has passed, and is waited for, up to `wait`, with its record kept if it outlasts
/// that. The wait runs past `wait` only for a SIGINT still to be sent. Reports each step in the
/// order it happens, and returns the launchers still alive when it ends, with the file each record
/// was read from, in id order.
pub fn settle_leftovers(
    state_root: &Path,
    wait: Duration,
    mut report: impl FnMut(Leftover, &Record),
) -> Vec<(PathBuf, Record)> {
    let mut records = read_all(state_root);
    records.sort_by_key(|(_, r)| r.id);
    for (file, record) in &mut records {
        // Written back to the file it was read from, whatever that is named. A gone launcher's
        // record is removed below, so it keeps the identity in memory only, for its events.
        if record.mint_missing_identity()
            && record.is_alive()
            && let Err(e) = write_to(file, record)
        {
            eprintln!(
                "katabatic: cannot write the identity of Child {} into its record: {e}",
                record.id
            );
        }
    }
    let mut waiting = Vec::new();
    for (file, record) in records {
        if !record.is_alive() {
            forget(&file, &record);
            report(Leftover::Gone, &record);
            continue;
        }
        let asked = signal_if_alive(&record, libc::SIGTERM);
        if asked {
            report(Leftover::Asked, &record);
        }
        waiting.push(Draining {
            file,
            record,
            termed_at: Instant::now(),
            aborted: !asked,
        });
    }
    let deadline = Instant::now() + wait;
    loop {
        waiting.retain_mut(|launcher| {
            let running = launcher.record.is_alive();
            if !running {
                forget(&launcher.file, &launcher.record);
                report(Leftover::Ended, &launcher.record);
            } else if !launcher.aborted
                && (drain_taken(&launcher.record, launcher.termed_at)
                    || launcher.termed_at.elapsed() >= TAKE_BOUND)
            {
                signal_if_alive(&launcher.record, libc::SIGINT);
                launcher.aborted = true;
            }
            running
        });
        let left = deadline.saturating_duration_since(Instant::now());
        if waiting.is_empty() || (left.is_zero() && waiting.iter().all(|l| l.aborted)) {
            return waiting.into_iter().map(|l| (l.file, l.record)).collect();
        }
        thread::sleep(if left.is_zero() { POLL } else { POLL.min(left) });
    }
}

/// Remove the record by the file it was read from, since a file need not carry the name `path`
/// would give its record.
pub fn forget(file: &Path, record: &Record) {
    match fs::remove_file(file) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => eprintln!(
            "katabatic: cannot remove the record of Child {}: {e}",
            record.id
        ),
        _ => {}
    }
}

/// Every readable record with the file it came from. A record that cannot be read or parsed is
/// reported and skipped, so one bad file does not hide the rest.
pub fn read_all(state_root: &Path) -> Vec<(PathBuf, Record)> {
    let mut records = Vec::new();
    let files = record_files(state_root).unwrap_or_else(|e| {
        eprintln!(
            "child record {}: cannot list the records: {e}",
            directory(state_root).display()
        );
        Vec::new()
    });
    for file in files {
        match fs::read_to_string(&file)
            .map_err(|e| e.to_string())
            .and_then(|text| serde_json::from_str::<Record>(&text).map_err(|e| e.to_string()))
        {
            Ok(record) => records.push((file, record)),
            Err(error) => eprintln!("child record {}: {error}", file.display()),
        }
    }
    records
}

/// One message per record file that cannot be read, for Apply to refuse on. Unlike `read_all`
/// nothing is skipped, and nothing is written, created or removed.
pub fn check(state_root: &Path) -> Vec<String> {
    let mut problems = Vec::new();
    let files = record_files(state_root).unwrap_or_else(|e| {
        problems.push(format!(
            "cannot list the Child records in {}: {e}",
            directory(state_root).display()
        ));
        Vec::new()
    });
    for file in files {
        let (error, project) = match fs::read_to_string(&file) {
            Err(e) => (e.to_string(), None),
            Ok(text) => match serde_json::from_str::<Record>(&text) {
                Ok(_) => continue,
                // Valid JSON the new build cannot read as a Record still usually holds its Project.
                Err(e) => (e.to_string(), project_of(&text)),
            },
        };
        let child = child_id(&file);
        let whose = match project {
            // Escaped: Apply splits the check's output into one problem per line.
            Some(project) => format!("Child {child} of Project {}", project.escape_debug()),
            None => format!("Child {child}, whose Project is unknown"),
        };
        problems.push(format!(
            "cannot read the record of {whose} ({}): {error}",
            file.display()
        ));
    }
    problems
}

fn project_of(text: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    Some(value.get("project")?.as_str()?.to_owned())
}

/// The Child id in `{launcher_pid}-{token}-{id}.json`; the one thing a record that cannot be
/// parsed still says about itself.
fn child_id(file: &Path) -> String {
    let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    stem.rsplit('-').next().unwrap_or(stem).to_owned()
}

/// The `*.json` files in `children/`, by path. Only a missing directory holds none: any other
/// failure to list it, or an entry in it, means records may exist that were not seen.
fn record_files(state_root: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(directory(state_root)) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut files = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "json") {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead;
    use std::os::unix::process::ExitStatusExt;
    use std::time::UNIX_EPOCH;

    use crate::child;

    fn record(id: u64) -> Record {
        Record {
            id,
            child_id: None,
            project: "alpha".into(),
            kind: "work".into(),
            slot: 2,
            build: "/builds/one".into(),
            launcher_pid: 4242,
            launcher_token: Token(99),
            started_at: 1_700_000_000,
            claimed: false,
            issue: None,
            source: None,
            log: "/logs/child.log".into(),
            pin: "abc123".into(),
            spindrift_version: "1.2.3".into(),
            model_acct: None,
            configuration_revision: Some("rev".into()),
            crossing: None,
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "katabatic-child-record-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_record_written_before_crossings_still_reads() {
        let old = r#"{"id":1,"project":"alpha","kind":"work","slot":2,"build":"/b",
            "launcher_pid":4242,"launcher_token":99,"started_at":1700000000,
            "log":"/l","pin":"p","spindrift_version":"1"}"#;
        let record: Record = serde_json::from_str(old).unwrap();
        assert_eq!(record.crossing, None);
        assert_eq!(record.model_acct, None);
    }

    #[test]
    fn a_model_account_survives_the_round_trip() {
        let state_root = scratch("model-account");
        let mut written = record(7);
        written.model_acct = Some("team-a".into());
        write(&state_root, &written).unwrap();

        let read = read_all(&state_root);
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].1.model_acct, Some("team-a".into()));
    }

    fn stamp(secs: u64, nanos: u32) -> SystemTime {
        UNIX_EPOCH + Duration::new(secs, nanos)
    }

    fn full_crossing() -> Crossing {
        Crossing {
            owner_pid: 1234,
            owner_token: Token(5678),
            pipe_fd: 7,
            unread: b"{\"partial\":".to_vec(),
            skipping: true,
            start: stamp(1_700_000_000, 123_456_789),
            claim: Some(ClaimRecord {
                subject: SubjectRecord::Issue("187".into()),
                at: stamp(1_700_000_050, 7),
                record_id: Some("r-1".into()),
            }),
            settled: Some(SettledRecord {
                note: Some(NoteClass::LimitGiveUp),
                why: Some("gave up".into()),
                outcome: Some(Outcome::Recoverable),
                pr_url: Some("https://example.test/pr/1".into()),
                record_id: Some("r-2".into()),
                recover: Some(RecoverOutcome::Parked),
                reason: Some("merged".into()),
            }),
            pass_logs: vec!["/logs/pass-1.log".into(), "/logs/pass-2.log".into()],
            requests: 2,
            aborted: Some(stamp(1_700_000_100, 999_999_999)),
            exit: Some(ExitRecord::TimedOut {
                time_limit: Duration::new(3600, 5),
            }),
            waiting: true,
        }
    }

    fn released() -> child::Released {
        child::Released {
            pid: 4242,
            report_pipe: std::fs::File::open("/dev/null").unwrap().into(),
            unread: b"{\"partial\":".to_vec(),
            skipping: true,
            start: stamp(1_700_000_000, 123_456_789),
            child_log: "/logs/child.log".into(),
            claim: Some(child::Claim {
                subject: Subject::Issue("187".into()),
                at: stamp(1_700_000_050, 7),
                record_id: Some("r-1".into()),
            }),
            settled: Some(child::Settled {
                note: Some(NoteClass::BudgetExhausted),
                why: Some("gave up".into()),
                outcome: Some(Outcome::Failed),
                pr_url: None,
                record_id: Some("r-2".into()),
                recover: Some(RecoverOutcome::Landed),
                reason: Some("merged".into()),
            }),
            waiting: true,
            pass_logs: vec!["/logs/pass-1.log".into()],
            requests: 2,
            aborted: Some(stamp(1_700_000_100, 999_999_999)),
            exit: Some(child::Exit::Exited {
                code: None,
                signal: Some(9),
            }),
        }
    }

    #[test]
    fn a_released_child_survives_the_record() {
        let before = released();
        let mut r = record(1);
        r.crossing = Some(Box::new(Crossing::of(&before, 1234, Token(5678))));
        let json = serde_json::to_string(&r).unwrap();
        let mut r: Record = serde_json::from_str(&json).unwrap();
        let fd = std::fs::File::open("/dev/null").unwrap().into();
        let crossing = *r.crossing.take().unwrap();
        assert_eq!(crossing.pipe_fd, before.report_pipe.as_raw_fd());
        let after = r.released(crossing, fd);
        assert_eq!(after.pid, before.pid);
        assert_eq!(after.unread, before.unread);
        assert_eq!(after.skipping, before.skipping);
        assert_eq!(after.start, before.start);
        assert_eq!(after.child_log, before.child_log);
        assert_eq!(format!("{:?}", after.claim), format!("{:?}", before.claim));
        assert_eq!(
            format!("{:?}", after.settled),
            format!("{:?}", before.settled)
        );
        assert_eq!(after.pass_logs, before.pass_logs);
        assert_eq!(after.requests, before.requests);
        assert_eq!(after.aborted, before.aborted);
        assert_eq!(after.exit, before.exit);
        assert!(after.waiting);
    }

    /// The previous build reads `issue` as a required String, so an issue claim keeps this exact shape.
    const ISSUE_CLAIM_JSON: &str = r#"{"issue":"187","at":{"secs_since_epoch":1700000050,"nanos_since_epoch":7},"record_id":"r-1"}"#;

    #[test]
    fn an_issue_claim_record_keeps_its_on_disk_shape() {
        let claim = ClaimRecord {
            subject: SubjectRecord::Issue("187".into()),
            at: stamp(1_700_000_050, 7),
            record_id: Some("r-1".into()),
        };
        assert_eq!(serde_json::to_string(&claim).unwrap(), ISSUE_CLAIM_JSON);
        assert_eq!(
            serde_json::from_str::<ClaimRecord>(ISSUE_CLAIM_JSON).unwrap(),
            claim
        );
        let bare = r#"{"issue":"187","at":{"secs_since_epoch":1700000050,"nanos_since_epoch":7},"record_id":null}"#;
        let no_id = ClaimRecord {
            record_id: None,
            ..claim
        };
        assert_eq!(serde_json::to_string(&no_id).unwrap(), bare);
        assert_eq!(serde_json::from_str::<ClaimRecord>(bare).unwrap(), no_id);
    }

    #[test]
    fn a_source_claim_crosses_a_handoff_as_a_source() {
        let mut before = released();
        before.claim = Some(child::Claim {
            subject: Subject::Source("ci-failures".into()),
            at: stamp(1_700_000_050, 7),
            record_id: None,
        });
        let crossing = Crossing::of(&before, 1234, Token(5678));
        let json = serde_json::to_value(&crossing).unwrap();
        assert_eq!(json["claim"]["source"], "ci-failures");
        assert!(json["claim"].get("issue").is_none());
        let crossing: Crossing = serde_json::from_value(json).unwrap();
        let mut r = record(1);
        r.crossing = Some(Box::new(crossing.clone()));
        let fd = std::fs::File::open("/dev/null").unwrap().into();
        let after = r.released(crossing, fd);
        assert_eq!(
            after.claim.map(|c| c.subject),
            Some(Subject::Source("ci-failures".into()))
        );
    }

    #[test]
    fn a_crossing_is_owned_only_by_the_same_process_start() {
        let own = own_token().unwrap();
        assert_eq!(Some(own), start_token(std::process::id()));
        let mut crossing = full_crossing();
        crossing.owner_pid = std::process::id();
        crossing.owner_token = own;
        assert!(crossing.owned_by(std::process::id(), own));
        assert!(!crossing.owned_by(std::process::id(), Token(own.0 + 1)));
        assert!(!crossing.owned_by(std::process::id() + 1, own));
    }

    #[test]
    fn a_crossing_reads_back_with_every_field() {
        let root = scratch("crossing");
        let mut r = record(1);
        r.crossing = Some(Box::new(full_crossing()));
        write(&root, &r).unwrap();
        let read = read_all(&root);
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].1, r);
    }

    #[test]
    fn a_crossing_written_without_waiting_reads_as_not_waiting() {
        let mut json = serde_json::to_value(full_crossing()).unwrap();
        json.as_object_mut().unwrap().remove("waiting");
        let crossing: Crossing = serde_json::from_value(json).unwrap();
        assert!(!crossing.waiting);
    }

    #[test]
    fn written_records_read_back() {
        let root = scratch("roundtrip");
        let (a, mut b) = (record(1), record(2));
        b.claimed = true;
        b.issue = Some("183".into());
        write(&root, &a).unwrap();
        write(&root, &b).unwrap();
        let mut all: Vec<Record> = read_all(&root).into_iter().map(|(_, r)| r).collect();
        all.sort_by_key(|r| r.id);
        assert_eq!(all, vec![a, b]);
    }

    #[test]
    fn children_of_different_launchers_with_one_id_both_keep_their_records() {
        let root = scratch("same-id");
        let first = record(1);
        let mut second = record(1);
        second.launcher_pid += 1;
        write(&root, &first).unwrap();
        write(&root, &second).unwrap();
        assert_eq!(read_all(&root).len(), 2);
        remove(&root, &second).unwrap();
        let left: Vec<Record> = read_all(&root).into_iter().map(|(_, r)| r).collect();
        assert_eq!(left, vec![first]);
    }

    #[test]
    fn writing_leaves_no_temporary_file() {
        let root = scratch("atomic");
        write(&root, &record(1)).unwrap();
        write(&root, &record(1)).unwrap();
        let names: Vec<_> = fs::read_dir(directory(&root))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("4242-99-1.json")]);
    }

    #[test]
    fn reading_without_a_directory_finds_nothing() {
        assert!(read_all(&scratch("missing")).is_empty());
    }

    #[test]
    fn an_unreadable_record_does_not_hide_the_others() {
        let root = scratch("corrupt");
        write(&root, &record(1)).unwrap();
        fs::write(directory(&root).join("2.json"), "{not json").unwrap();
        assert_eq!(read_all(&root).len(), 1);
    }

    #[test]
    fn a_record_this_build_cannot_parse_names_its_child_and_project() {
        let root = scratch("check-json");
        let mut value = serde_json::to_value(record(3)).unwrap();
        value.as_object_mut().unwrap().remove("slot");
        fs::create_dir_all(directory(&root)).unwrap();
        let file = directory(&root).join("4242-99-3.json");
        fs::write(&file, value.to_string()).unwrap();
        let problems = check(&root);
        assert_eq!(problems.len(), 1);
        let want = format!(
            "cannot read the record of Child 3 of Project alpha ({})",
            file.display()
        );
        assert!(problems[0].starts_with(&want), "{}", problems[0]);
        assert!(problems[0].contains("slot"), "{}", problems[0]);
    }

    #[test]
    fn a_project_holding_a_newline_stays_on_its_problem_line() {
        let root = scratch("check-newline");
        let mut value = serde_json::to_value(record(4)).unwrap();
        let object = value.as_object_mut().unwrap();
        object.remove("slot");
        object.insert("project".into(), "al\npha".into());
        fs::create_dir_all(directory(&root)).unwrap();
        fs::write(directory(&root).join("4242-99-4.json"), value.to_string()).unwrap();
        let problems = check(&root);
        assert_eq!(problems.len(), 1);
        assert!(!problems[0].contains('\n'), "{}", problems[0]);
        assert!(problems[0].contains(r"Project al\npha"), "{}", problems[0]);
    }

    #[test]
    fn a_file_that_is_not_json_or_not_readable_names_its_child_and_no_project() {
        use std::os::unix::fs::PermissionsExt;
        let root = scratch("check-broken");
        fs::create_dir_all(directory(&root)).unwrap();
        let truncated = directory(&root).join("4242-99-1.json");
        let locked = directory(&root).join("4242-99-2.json");
        fs::write(&truncated, "{\"id\": 1, \"proj").unwrap();
        write(&root, &record(2)).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let problems = check(&root);
        // A superuser reads the locked file, so only the truncated one is a problem there.
        let readable_anyway = fs::read(&locked).is_ok();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(problems.len(), if readable_anyway { 1 } else { 2 });
        assert!(
            problems[0].starts_with(&format!(
                "cannot read the record of Child 1, whose Project is unknown ({})",
                truncated.display()
            )),
            "{}",
            problems[0]
        );
        if !readable_anyway {
            assert!(
                problems[1].starts_with(&format!(
                    "cannot read the record of Child 2, whose Project is unknown ({})",
                    locked.display()
                )),
                "{}",
                problems[1]
            );
        }
    }

    #[test]
    fn each_bad_record_gets_its_own_message_in_file_order() {
        let root = scratch("check-two");
        write(&root, &record(1)).unwrap();
        fs::write(directory(&root).join("4242-99-3.json"), "{not json").unwrap();
        fs::write(directory(&root).join("4242-99-2.json"), "").unwrap();
        fs::write(directory(&root).join("4242-99-4.json.tmp"), "{not json").unwrap();
        let problems = check(&root);
        assert_eq!(problems.len(), 2);
        assert!(problems[0].contains("Child 2,"), "{}", problems[0]);
        assert!(problems[1].contains("Child 3,"), "{}", problems[1]);
    }

    #[test]
    fn readable_records_and_a_missing_directory_are_no_problem_and_nothing_is_created() {
        let root = scratch("check-clean");
        assert!(check(&root).is_empty());
        assert!(!directory(&root).exists());
        write(&root, &record(1)).unwrap();
        write(&root, &record(2)).unwrap();
        assert!(check(&root).is_empty());
        assert_eq!(read_all(&root).len(), 2);
    }

    #[test]
    fn a_children_directory_that_cannot_be_listed_is_one_problem_naming_it() {
        let root = scratch("check-unlistable");
        fs::write(directory(&root), "not a directory").unwrap();
        let problems = check(&root);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].contains(&directory(&root).display().to_string()),
            "{problems:?}"
        );
        assert!(read_all(&root).is_empty());
    }

    #[test]
    fn a_record_without_the_optional_fields_still_reads() {
        let root = scratch("older");
        let mut value = serde_json::to_value(record(1)).unwrap();
        for key in ["claimed", "issue", "source", "configuration_revision"] {
            value.as_object_mut().unwrap().remove(key);
        }
        fs::create_dir_all(directory(&root)).unwrap();
        fs::write(directory(&root).join("1.json"), value.to_string()).unwrap();
        let all = read_all(&root);
        assert_eq!(all.len(), 1);
        assert!(!all[0].1.claimed && all[0].1.issue.is_none());
    }

    #[test]
    fn a_records_source_reads_back_and_an_absent_one_writes_no_key() {
        let root = scratch("source");
        let mut security = record(1);
        security.kind = "security".into();
        security.claimed = true;
        security.source = Some("dependabot".into());
        write(&root, &security).unwrap();
        write(&root, &record(2)).unwrap();

        let all = read_all(&root);
        assert_eq!(all[0].1.source.as_deref(), Some("dependabot"));
        assert!(
            serde_json::to_value(record(2))
                .unwrap()
                .get("source")
                .is_none()
        );
    }

    #[test]
    fn removing_a_record_removes_its_file() {
        let root = scratch("remove");
        write(&root, &record(1)).unwrap();
        write(&root, &record(2)).unwrap();
        remove(&root, &record(1)).unwrap();
        remove(&root, &record(1)).unwrap();
        let ids: Vec<u64> = read_all(&root).into_iter().map(|(_, r)| r.id).collect();
        assert_eq!(ids, vec![2]);
    }

    fn wait_until_exited_unreaped(child: &std::process::Child) {
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let status = unsafe {
            libc::waitid(
                libc::P_PID,
                child.id() as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        assert_eq!(status, 0);
    }

    #[test]
    fn our_own_start_token_is_present_and_stable() {
        let first = start_token(std::process::id()).unwrap();
        assert_eq!(start_token(std::process::id()), Some(first));
    }

    #[test]
    fn a_reaped_process_has_no_token() {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        child.wait().unwrap();
        assert_eq!(start_token(child.id()), None);
    }

    #[test]
    fn a_zombie_has_no_token() {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        wait_until_exited_unreaped(&child);
        assert_eq!(start_token(child.id()), None);
        child.wait().unwrap();
    }

    #[test]
    fn alive_as_needs_the_recorded_token() {
        let pid = std::process::id();
        let token = start_token(pid).unwrap();
        assert!(alive_as(pid, token));
        assert!(!alive_as(pid, Token(token.0 + 1)));
    }

    // Linux only: `parse_stat` reads `/proc/<pid>/stat`, which macOS lacks; macOS's
    // `start_token` asks `proc_pidinfo`, which has no command name to trip over.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_command_name_with_parentheses_and_spaces_does_not_shift_the_fields() {
        let stat = "12 (a) b (c) S 1 12 12 0 -1 4194304 1 0 0 0 0 0 0 0 20 0 1 0 777 1 2 3";
        assert_eq!(parse_stat(stat), Some(Token(777)));
        assert_eq!(parse_stat(&stat.replace(") S ", ") Z ")), None);
    }

    /// The token is the kernel's start time in microseconds since the Unix epoch, so a child
    /// spawned now has one between the clock readings taken around the spawn.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_fresh_childs_token_is_its_start_time_in_microseconds_since_the_epoch() {
        let micros = || {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_micros() as u64
        };
        // The kernel's clock and `SystemTime` are read at different moments, hence the slack.
        let slack = 1_000_000;
        let before = micros();
        let mut child = sleeper();
        let after = micros();
        let token = start_token(child.id()).unwrap().0;
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(
            (before - slack..=after + slack).contains(&token),
            "{token} outside {before}..{after}"
        );
    }

    fn sleeper() -> std::process::Child {
        std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap()
    }

    #[test]
    fn a_signal_reaches_the_recorded_process() {
        let mut child = sleeper();
        let mut r = record(1);
        r.launcher_pid = child.id();
        r.launcher_token = start_token(child.id()).unwrap();
        assert!(signal_if_alive(&r, libc::SIGTERM));
        let status = child.wait().unwrap();
        assert_eq!(status.signal(), Some(libc::SIGTERM));
    }

    fn recorded(id: u64, child: &std::process::Child) -> Record {
        let mut r = record(id);
        r.launcher_pid = child.id();
        r.launcher_token = start_token(child.id()).unwrap();
        r
    }

    #[test]
    fn a_leftover_whose_launcher_is_gone_loses_its_record_and_gets_no_signal() {
        let root = scratch("settle-gone");
        // A live process holds the recorded id with another start time, as after the id is reused.
        let mut other = sleeper();
        let mut r = recorded(1, &other);
        r.launcher_token = Token(r.launcher_token.0 + 1);
        r.issue = Some("7".into());
        write(&root, &r).unwrap();
        let mut steps = Vec::new();
        settle_leftovers(&root, Duration::from_secs(5), |step, r| {
            steps.push((step, r.id, r.issue.clone()))
        });
        assert_eq!(steps, vec![(Leftover::Gone, 1, Some("7".to_string()))]);
        assert!(read_all(&root).is_empty());
        assert!(other.try_wait().unwrap().is_none());
        other.kill().unwrap();
        other.wait().unwrap();
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_leftover_record_under_an_unexpected_file_name_is_still_removed() {
        let root = scratch("settle-odd-name");
        let mut gone = sleeper();
        let r = recorded(1, &gone);
        gone.kill().unwrap();
        gone.wait().unwrap();
        fs::create_dir_all(directory(&root)).unwrap();
        let file = directory(&root).join("1.json");
        fs::write(&file, serde_json::to_string(&r).unwrap()).unwrap();
        settle_leftovers(&root, Duration::ZERO, |_, _| {});
        assert!(!file.exists());
        assert!(read_all(&root).is_empty());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_leftover_that_outlasts_the_wait_keeps_its_record() {
        let root = scratch("settle-stubborn");
        let mut stubborn = std::process::Command::new("sh")
            .stdout(std::process::Stdio::piped())
            .args(["-c", "trap '' TERM INT; echo ready; sleep 30 & wait"])
            .spawn()
            .unwrap();
        // The signals are ignored only once the trap is set.
        let mut line = String::new();
        std::io::BufReader::new(stubborn.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        write(&root, &recorded(1, &stubborn)).unwrap();
        let mut steps = Vec::new();
        settle_leftovers(&root, Duration::from_millis(200), |step, r| {
            steps.push((step, r.id))
        });
        assert_eq!(steps, vec![(Leftover::Asked, 1)]);
        assert_eq!(read_all(&root).len(), 1);
        stubborn.kill().unwrap();
        stubborn.wait().unwrap();
    }

    const NAP: Duration = Duration::from_millis(300);

    /// Runs `settle_leftovers` with `wait` against a launcher that holds both requests pending
    /// for `nap`, and returns the signal numbers it took, in order, and how long the settle took.
    fn signals_a_slow_launcher_takes(wait: Duration, nap: Duration) -> (Vec<u8>, Duration) {
        static RUN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        // Tests run in parallel in one process, so each run needs a directory of its own.
        let root = scratch(&format!(
            "settle-order-{}",
            RUN.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let (mut ready, mut order) = ([0; 2], [0; 2]);
        unsafe {
            assert_eq!(libc::pipe(ready.as_mut_ptr()), 0);
            assert_eq!(libc::pipe(order.as_mut_ptr()), 0);
        }
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            // Only async-signal-safe calls: the test process is multithreaded.
            unsafe {
                let mut set: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut set);
                libc::sigaddset(&mut set, libc::SIGTERM);
                libc::sigaddset(&mut set, libc::SIGINT);
                libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
                libc::write(ready[1], b"r".as_ptr().cast(), 1);
                let nap = libc::timespec {
                    tv_sec: nap.as_secs() as libc::time_t,
                    tv_nsec: nap.subsec_nanos() as _,
                };
                libc::nanosleep(&nap, std::ptr::null_mut());
                for _ in 0..2 {
                    let mut got: libc::c_int = 0;
                    // macOS's sigwait can succeed without setting `got`; wait again then.
                    while libc::sigwait(&set, &mut got) != 0 || got == 0 {}
                    let byte = got as u8;
                    libc::write(order[1], (&byte as *const u8).cast(), 1);
                }
                libc::_exit(0);
            }
        }
        assert!(pid > 0);
        // Closed here so that the reads below end if the launcher dies.
        unsafe {
            libc::close(ready[1]);
            libc::close(order[1]);
        }
        let mut byte = 0u8;
        unsafe { libc::read(ready[0], (&mut byte as *mut u8).cast(), 1) };
        let mut r = record(1);
        r.launcher_pid = pid as u32;
        r.launcher_token = start_token(pid as u32).unwrap();
        write(&root, &r).unwrap();
        let started = Instant::now();
        settle_leftovers(&root, wait, |_, _| {});
        let settled_in = started.elapsed();
        let mut received = Vec::new();
        let give_up = Instant::now() + nap + Duration::from_secs(3);
        while received.len() < 2 {
            let left = give_up.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let mut fd = libc::pollfd {
                fd: order[0],
                events: libc::POLLIN,
                revents: 0,
            };
            let ready_fds = unsafe { libc::poll(&mut fd, 1, left.as_millis() as libc::c_int) };
            if ready_fds <= 0 {
                continue;
            }
            let mut got = 0u8;
            if unsafe { libc::read(order[0], (&mut got as *mut u8).cast(), 1) } != 1 {
                break;
            }
            received.push(got);
        }
        let mut status = 0;
        unsafe {
            libc::kill(pid, libc::SIGKILL);
            libc::waitpid(pid, &mut status, 0);
            libc::close(ready[0]);
            libc::close(order[0]);
        }
        fs::remove_dir_all(&root).ok();
        (received, settled_in)
    }

    /// A launcher that holds both requests pending at once is handed the lower-numbered SIGINT
    /// first, so the abort would overtake the drain unless the second request waits.
    #[test]
    fn the_abort_waits_until_the_launcher_has_taken_the_drain() {
        assert_eq!(
            signals_a_slow_launcher_takes(Duration::from_secs(5), NAP).0,
            [libc::SIGTERM as u8, libc::SIGINT as u8]
        );
    }

    #[test]
    fn the_abort_is_sent_even_when_the_wait_ends_before_the_drain_is_taken() {
        assert_eq!(
            signals_a_slow_launcher_takes(Duration::ZERO, NAP).0,
            [libc::SIGTERM as u8, libc::SIGINT as u8]
        );
    }

    /// A launcher that never takes the SIGTERM must not hold the SIGINT back past `TAKE_BOUND`.
    // Linux only: on macOS `MACOS_DRAIN_PAUSE` always ends before `TAKE_BOUND`, so the bound can
    // never be what sends the SIGINT; the macOS test below covers the pause instead.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_abort_is_sent_once_take_bound_passes_without_the_drain_being_taken() {
        let (received, settled_in) =
            signals_a_slow_launcher_takes(Duration::ZERO, Duration::from_secs(4));
        // The launcher is still napping when settle returns, so only the bound can have sent it.
        assert!(
            (TAKE_BOUND..Duration::from_millis(3500)).contains(&settled_in),
            "{settled_in:?}"
        );
        // Both are pending once it wakes, and the lower-numbered SIGINT is handed back first.
        assert_eq!(received, [libc::SIGINT as u8, libc::SIGTERM as u8]);
    }

    /// With no way to see the SIGTERM taken, macOS sends the SIGINT once `MACOS_DRAIN_PAUSE` has
    /// passed, well before `TAKE_BOUND`, so settling ends in between.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_abort_is_sent_once_the_drain_pause_passes_without_the_drain_being_taken() {
        let (received, settled_in) =
            signals_a_slow_launcher_takes(Duration::ZERO, Duration::from_secs(4));
        assert!(
            (MACOS_DRAIN_PAUSE..TAKE_BOUND).contains(&settled_in),
            "{settled_in:?}"
        );
        // Both are pending once it wakes, and the lower-numbered SIGINT is handed back first.
        assert_eq!(received, [libc::SIGINT as u8, libc::SIGTERM as u8]);
    }

    #[test]
    fn a_signal_is_not_sent_to_a_process_that_is_not_the_recorded_one() {
        let mut child = sleeper();
        let mut r = record(1);
        r.launcher_pid = child.id();
        r.launcher_token = Token(start_token(child.id()).unwrap().0 + 1);
        assert!(!signal_if_alive(&r, libc::SIGTERM));
        assert!(child.try_wait().unwrap().is_none());
        child.kill().unwrap();
        child.wait().unwrap();
    }
}
