//! Supervising one Child: a launcher run for a single issue of a Project.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::launch::{self, Credentials, Host, Project, Report, Run};
use crate::report::{self, Record};
pub use crate::report::{Event, NoteClass, Outcome, RecoverOutcome};
use crate::secrets::FileProblem;
use crate::state_root;
use crate::subject::Subject;

/// Keeps names unique when the wall clock repeats a stamp (it can step back).
static SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// How often a watcher that waits for the launcher's exit looks for a release: the exit arrives
/// over a channel, which cannot be waited on together with the wake pipe.
const RELEASE_POLL: Duration = Duration::from_millis(10);

/// How long Katabatic waits for a Child it asked to abort, unless the `Child` says otherwise.
pub const ABORT_WAIT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Research,
    Work,
    Recover,
    Security,
}

impl Kind {
    /// The launcher subcommand for the kind: spindrift's verb for work is
    /// `dispatch`, not the kind's name.
    fn argument(self) -> &'static str {
        match self {
            Kind::Research => "research",
            Kind::Work => "dispatch",
            Kind::Recover => "recover",
            Kind::Security => "security",
        }
    }

    /// Arguments after the shared one-issue flags.
    fn extra_arguments(self) -> &'static [&'static str] {
        match self {
            Kind::Research | Kind::Work | Kind::Security => &[],
            // The Demand probe counts Stranded claims, so the Child must adopt them too.
            Kind::Recover => &["--include-stranded"],
        }
    }
}

pub struct Child {
    pub slot: u32,
    pub kind: Kind,
    pub time_limit: Duration,
    /// How long to wait, after asking the Child to abort, before reporting that it did not stop.
    /// [`ABORT_WAIT`] is the default.
    pub abort_wait: Duration,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Started {
        project: String,
        slot: u32,
        kind: Kind,
        start: SystemTime,
        /// Absolute path of the file that receives the Child's stdout and stderr.
        child_log: PathBuf,
    },
    Ended(End),
    /// The Child was asked to abort and was still running when `abort_wait` passed. Katabatic
    /// stops waiting but does not kill it: `Ended` follows when it ends, by exiting or by the
    /// time limit.
    DidNotStop {
        project: String,
        slot: u32,
        abort_wait: Duration,
    },
    /// Nothing was started: credentials the Project needs are not usable.
    /// Names and paths only, never a value.
    Held {
        project: String,
        slot: u32,
        missing: Vec<Vec<String>>,
        files: Vec<(PathBuf, FileProblem)>,
    },
    /// The Child's first Box record: it has taken an issue or a Security source.
    Claimed {
        project: String,
        slot: u32,
        kind: Kind,
        subject: Subject,
        phase: String,
        at: SystemTime,
        record_id: Option<String>,
        /// Absolute; `None` for a Box that has no pass log.
        pass_log: Option<PathBuf>,
    },
    /// The Child's settled record for its claimed issue gave the reason `merged`; sent for the
    /// first such record only, ahead of `Ended`.
    Merged {
        project: String,
        slot: u32,
        issue: String,
        pr_url: Option<String>,
    },
    /// Something the Child reported that changes neither its claim nor its outcome.
    Event {
        project: String,
        slot: u32,
        event: Event,
    },
    /// The Child began waiting out a limit. `reset_at` is the time it reported, as it reported it:
    /// for display only, and absent when the wait is a transient backoff.
    WaitBegan {
        project: String,
        slot: u32,
        reset_at: Option<String>,
    },
    /// The Child's wait for a limit ended: its next Box began, or it exited. Only ever follows a
    /// `WaitBegan`.
    WaitEnded {
        project: String,
        slot: u32,
    },
    /// Sent by the edge to itself, never by a Child: heard after every message sent before it,
    /// which is how the edge knows it has handled all a released Child's watcher queued.
    Flush,
}

/// Asks a started Child to stop. Inert when nothing was started.
#[derive(Debug, Clone, Default)]
pub struct Stop {
    /// Requests made so far: the launcher counts the signals it gets, so the
    /// kind sent depends on how many came before. Says nothing of what was delivered. Held across
    /// a request's signal and across the release in `Watch::hand_over`, so it sees every request.
    requests: Arc<Mutex<u32>>,
    /// When the abort signal reached a live launcher; see `Signaller::signal_then`.
    aborted: Arc<Mutex<Option<SystemTime>>>,
    launcher: launch::Signaller,
    /// `None` for a Stop that holds no launcher: there is nothing to give up on.
    give_up: Option<GiveUp>,
    /// `None` for a Stop that holds no launcher.
    launched: Option<Launched>,
    /// `None` for a Stop that holds no launcher; emptied by `release`, shared by every clone so
    /// that only one of them releases.
    control: Option<Arc<Mutex<Option<Control>>>>,
}

/// What the edge needs of a started Child before its `Started` message is heard. It repeats
/// what `Started` carries because the core's `ChildStarted` record is printed first.
#[derive(Debug, Clone)]
struct Launched {
    child_log: PathBuf,
    start: SystemTime,
}

/// What the bound's timer needs to report that an aborting Child did not stop.
#[derive(Debug, Clone)]
struct GiveUp {
    messages: Sender<Message>,
    project: String,
    slot: u32,
    abort_wait: Duration,
}

impl GiveUp {
    /// Reports `DidNotStop` if the launcher is still unreaped after `wait`.
    fn arm(self, launcher: &launch::Signaller, wait: Duration) {
        let launcher = launcher.clone();
        // A thread, not a wait here: the caller must not block for the bound.
        thread::spawn(move || {
            // Sent under the pid lock, which the waiter takes to clear the pid before its
            // report: `Ended` can never come before this message. Returns early once the
            // launcher is reaped, so this thread does not keep the channel open.
            launcher.after_unless_reaped(wait, || {
                let _ = self.messages.send(Message::DidNotStop {
                    project: self.project,
                    slot: self.slot,
                    abort_wait: self.abort_wait,
                });
            });
        });
    }
}

fn lock_aborted(aborted: &Mutex<Option<SystemTime>>) -> MutexGuard<'_, Option<SystemTime>> {
    aborted.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Stop {
    /// The Child's log. It exists once `start` has returned: the launcher's output file is
    /// created before the launcher is spawned.
    pub fn child_log(&self) -> Option<&Path> {
        self.launched.as_ref().map(|l| l.child_log.as_path())
    }

    /// The launcher's process id; `None` for a Stop that holds no launcher.
    pub fn launcher_pid(&self) -> Option<u32> {
        self.launcher.id()
    }

    /// The `start` of the Child's `Started` message.
    pub fn start(&self) -> Option<SystemTime> {
        self.launched.as_ref().map(|l| l.start)
    }

    /// The first request lets the Child finish its issue (SIGTERM), the second asks it to abort
    /// (SIGINT); later ones send nothing, as the launcher reads no third signal.
    pub fn request(&self) {
        let mut requests = self.requests.lock().unwrap_or_else(PoisonError::into_inner);
        self.request_locked(&mut requests);
    }

    /// Sends whichever of the two stop signals this Child has not yet had, so one already
    /// draining gets only the abort. Under one lock, so a whole-host stop cannot interleave.
    pub fn abort(&self) {
        let mut requests = self.requests.lock().unwrap_or_else(PoisonError::into_inner);
        while *requests < 2 {
            self.request_locked(&mut requests);
        }
    }

    fn request_locked(&self, requests: &mut u32) {
        // A different signal each time: same-kind deliveries can coalesce into one.
        let before = *requests;
        *requests = before.saturating_add(1);
        match before {
            0 => {
                self.launcher.signal(libc::SIGTERM);
            }
            1 => {
                let aborted = &self.aborted;
                if self.launcher.signal_then(libc::SIGINT, || {
                    *lock_aborted(aborted) = Some(SystemTime::now());
                }) && let Some(give_up) = self.give_up.clone()
                {
                    let wait = give_up.abort_wait;
                    give_up.arm(&self.launcher, wait);
                }
            }
            _ => {}
        }
    }
}

pub fn start(
    host: &Host,
    project: &Project,
    child: Child,
    credentials: Credentials,
    messages: Sender<Message>,
) -> io::Result<Stop> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let output = state_root::log_name("child", nanos, sequence);
    // The launcher runs inside the state directory, so a relative path would mislead its reader.
    // Resolved before anything is sent: a failure after `Started` would leave no `Ended` to follow it.
    let state_dir = std::path::absolute(state_root::project_dir(&host.state_root, &project.name))?;
    let child_log = state_dir.join(&output);
    let (read, write) = launch::report_pipe()?;
    let wake = Wake::new()?;
    let (tx, rx) = mpsc::channel();
    let start = SystemTime::now();
    let launcher = launch::start(
        host,
        project,
        Run {
            args: [
                child.kind.argument(),
                "--max-jobs",
                "1",
                "--max-parallel",
                "1",
                "--continuous-dispatch=0",
                "--no-build",
            ]
            .into_iter()
            .chain(child.kind.extra_arguments().iter().copied())
            .map(String::from)
            .collect(),
            time_limit: child.time_limit,
            output: Some(output),
            env: BTreeMap::from([("SPINDRIFT_SKIP_LATE_MERGE_SWEEP".into(), "1".into())]),
            report_pipe: Some(write),
        },
        credentials,
        tx.clone(),
    )?;
    // Held and the state directory report are sent before launch::start returns; a very fast
    // exit may be here too, and is kept. The Child ignores the state directory report.
    loop {
        match rx.try_recv() {
            Ok(Report::Held { missing, files, .. }) => {
                let _ = messages.send(Message::Held {
                    project: project.name.clone(),
                    slot: child.slot,
                    missing,
                    files,
                });
                return Ok(Stop::default());
            }
            // A start ignores it, so a directory deleted and recreated during the run keeps its
            // earlier stamp in the core; deletion during a run is not handled.
            Ok(Report::StateDirectory { .. }) => {}
            Ok(report) => {
                // Put back for the watcher, which is the one that waits for the exit.
                let _ = tx.send(report);
                break;
            }
            Err(_) => break,
        }
    }
    drop(tx);
    let _ = messages.send(Message::Started {
        project: project.name.clone(),
        slot: child.slot,
        kind: child.kind,
        start,
        child_log: child_log.clone(),
    });
    let state = Released {
        pid: launcher.id().expect("a started launcher has a pid"),
        report_pipe: read.into(),
        unread: Vec::new(),
        skipping: false,
        start,
        child_log,
        claim: None,
        settled: None,
        waiting: false,
        pass_logs: Vec::new(),
        requests: 0,
        aborted: None,
        exit: None,
    };
    Ok(supervise(
        &project.name,
        &child,
        state,
        rx,
        launcher,
        wake,
        messages,
    ))
}

/// Supervises a Child another supervisor released, from what `Stop::release` gave back alone.
/// Its records arrive as `Message`s as for a started Child, its stop requests go on counting, and
/// `Ended` comes once, after the pipe has closed. No `Started` is sent: the first supervisor's
/// recipient has heard it. The time limit still counts from the Child's original start.
pub fn take_up(
    project: &str,
    child: Child,
    released: Released,
    messages: Sender<Message>,
) -> io::Result<Stop> {
    // pid 0 or a wrapped negative one would make waitpid and kill address a process group.
    if !(1..=i32::MAX as u32).contains(&released.pid) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("not a process id to take up: {}", released.pid),
        ));
    }
    let wake = Wake::new()?;
    let (tx, rx) = mpsc::channel();
    let launcher = match &released.exit {
        Some(exit) => {
            let _ = tx.send(exit.report(project));
            launch::Signaller::reaped(released.pid)
        }
        None => launch::resume(project, released.pid, child.time_limit, released.start, tx),
    };
    Ok(supervise(
        project, &child, released, rx, launcher, wake, messages,
    ))
}

fn supervise(
    project: &str,
    child: &Child,
    state: Released,
    reports: Receiver<Report>,
    launcher: launch::Signaller,
    wake: Wake,
    messages: Sender<Message>,
) -> Stop {
    let requests = Arc::new(Mutex::new(state.requests));
    let aborted = Arc::new(Mutex::new(state.aborted));
    let give_up = GiveUp {
        messages: messages.clone(),
        project: project.to_string(),
        slot: child.slot,
        abort_wait: child.abort_wait,
    };
    // The timer of the supervisor that sent the abort stopped at the release, so what is left of
    // the bound runs here. Not when the launcher was reaped: nothing is left to give up on.
    // The rest is counted on the wall clock so it can cross the program replacement; a clock step
    // across a release makes it fire early (forward) or late (back).
    if let (Some(at), None) = (state.aborted, &state.exit) {
        let left = at
            .checked_add(child.abort_wait)
            .map_or(Duration::MAX, |end| {
                end.duration_since(SystemTime::now()).unwrap_or_default()
            });
        give_up.clone().arm(&launcher, left);
    }
    let give_up = Some(give_up);
    let launched = Launched {
        child_log: state.child_log.clone(),
        start: state.start,
    };
    let (handover, released) = mpsc::channel();
    let control = Control {
        wake: Arc::clone(&wake.write),
        released,
    };
    let watch = Watch {
        project: project.to_string(),
        slot: child.slot,
        kind: child.kind,
        state_dir: state
            .child_log
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default(),
        messages,
        pipe: File::from(state.report_pipe),
        wake,
        handover,
        reports,
        launcher: launcher.clone(),
        requests: Arc::clone(&requests),
        aborted: Arc::clone(&aborted),
        buf: state.unread,
        skipping: state.skipping,
        start: state.start,
        child_log: state.child_log,
        pass_logs: state.pass_logs,
        claim: state.claim,
        settled: state.settled,
        waiting: state.waiting,
    };
    thread::spawn(move || watch.run());
    Stop {
        requests,
        aborted,
        launcher,
        give_up,
        launched: Some(launched),
        control: Some(Arc::new(Mutex::new(Some(control)))),
    }
}

/// How a released Child is woken: the watcher polls the read end along with the report pipe.
struct Wake {
    read: File,
    /// Shared with the watcher itself, so the read end never sees a hangup when every `Stop` is
    /// gone: that must not read as a release.
    write: Arc<File>,
}

impl Wake {
    fn new() -> io::Result<Wake> {
        let (read, write) = launch::report_pipe()?;
        Ok(Wake {
            read,
            write: Arc::new(File::from(write)),
        })
    }
}

/// How a `Stop` reaches its watcher to release the Child.
#[derive(Debug)]
struct Control {
    wake: Arc<File>,
    released: Receiver<Released>,
}

enum Fill {
    Data,
    Eof,
    Release,
}

enum Line {
    Record(Vec<u8>),
    /// `MAX_LINE` bytes of a line that goes on; the rest is skipped.
    TooLong(Vec<u8>),
}

enum Wait {
    Report(Report),
    Release,
    Gone,
}

/// Reads the report pipe of one Child, tells what it says, and reports its end.
struct Watch {
    project: String,
    slot: u32,
    kind: Kind,
    state_dir: PathBuf,
    messages: Sender<Message>,
    pipe: File,
    wake: Wake,
    handover: Sender<Released>,
    reports: Receiver<Report>,
    launcher: launch::Signaller,
    requests: Arc<Mutex<u32>>,
    aborted: Arc<Mutex<Option<SystemTime>>>,
    /// Bytes read from the pipe and not yet handled as a record.
    buf: Vec<u8>,
    skipping: bool,
    start: SystemTime,
    child_log: PathBuf,
    pass_logs: Vec<PathBuf>,
    claim: Option<Claim>,
    settled: Option<Settled>,
    /// A `WaitBegan` was sent and its `WaitEnded` not yet.
    waiting: bool,
}

impl Watch {
    fn run(mut self) {
        if let Fill::Release = self.read_records() {
            return self.hand_over();
        }
        let report = match self.next_report() {
            Wait::Report(report) => report,
            Wait::Release => return self.hand_over(),
            Wait::Gone => return,
        };
        let Some(exit) = Exit::of(report) else { return };
        self.end(exit);
    }

    /// Until the pipe closes (`Fill::Eof`) or a release is asked for.
    fn read_records(&mut self) -> Fill {
        loop {
            while let Some(line) = self.next_line() {
                match line {
                    Line::Record(line) => self.handle(&line),
                    Line::TooLong(line) => {
                        // Too long to be a record: drop the rest of the line, as spindrift's
                        // reader does.
                        self.note_undecodable(&line);
                    }
                }
            }
            match self.fill() {
                Fill::Data => {}
                Fill::Eof => {
                    // The last line may lack its newline; it is a record all the same.
                    if !self.skipping && !self.buf.is_empty() {
                        let line = std::mem::take(&mut self.buf);
                        self.handle(&line);
                    }
                    return Fill::Eof;
                }
                Fill::Release => return Fill::Release,
            }
        }
    }

    /// The next complete line in the buffer, if any.
    fn next_line(&mut self) -> Option<Line> {
        if self.skipping {
            let Some(end) = self.buf.iter().position(|&b| b == b'\n') else {
                self.buf.clear();
                return None;
            };
            self.buf.drain(..=end);
            self.skipping = false;
        }
        let window = self.buf.len().min(report::MAX_LINE);
        if let Some(end) = self.buf[..window].iter().position(|&b| b == b'\n') {
            return Some(Line::Record(self.buf.drain(..=end).collect()));
        }
        if self.buf.len() >= report::MAX_LINE {
            self.skipping = true;
            return Some(Line::TooLong(self.buf.drain(..report::MAX_LINE).collect()));
        }
        None
    }

    /// Waits for more bytes. Polls the wake pipe too, so that a release interrupts the wait
    /// without a byte of the report pipe being taken.
    fn fill(&mut self) -> Fill {
        loop {
            let mut fds = [
                libc::pollfd {
                    fd: self.pipe.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: self.wake.read.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // SAFETY: fds is a valid array of two pollfd for the duration of the call.
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
            if ready < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Fill::Eof;
            }
            if fds[1].revents & libc::POLLIN != 0 {
                return Fill::Release;
            }
            if fds[0].revents == 0 {
                continue;
            }
            let mut chunk = [0u8; 4096];
            match self.pipe.read(&mut chunk) {
                Ok(0) => return Fill::Eof,
                Ok(n) => {
                    self.buf.extend_from_slice(&chunk[..n]);
                    return Fill::Data;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return Fill::Eof,
            }
        }
    }

    fn release_asked(&self) -> bool {
        let mut fd = libc::pollfd {
            fd: self.wake.read.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: fd is a valid pollfd for the duration of the call, which does not block.
        unsafe { libc::poll(&mut fd, 1, 0) > 0 && fd.revents & libc::POLLIN != 0 }
    }

    /// The launcher's exit report, once the pipe has closed.
    fn next_report(&self) -> Wait {
        loop {
            if self.release_asked() {
                return Wait::Release;
            }
            match self.reports.recv_timeout(RELEASE_POLL) {
                Ok(Report::StateDirectory { .. }) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                Ok(report) => return Wait::Report(report),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Wait::Gone,
            }
        }
    }

    /// Gives everything back to `Stop::release`, closing nothing.
    fn hand_over(self) {
        // Held across the release, so that a request racing it is either counted with its signal
        // delivered or comes after it; never counted with its signal lost to the cleared pid.
        let requests = self.requests.lock().unwrap_or_else(PoisonError::into_inner);
        // Clears the pid under the lock the waiter reaps with: the launcher is left unreaped, or
        // was reaped already and its report is on the way.
        let unreaped = self.launcher.release();
        let requests = *requests;
        let exit = if unreaped {
            None
        } else {
            let exit = self
                .reports
                .iter()
                .find(|r| !matches!(r, Report::StateDirectory { .. }))
                .and_then(Exit::of);
            if exit.is_none() {
                return;
            }
            exit
        };
        let Some(pid) = self.launcher.id() else {
            return;
        };
        let _ = self.handover.send(Released {
            pid,
            report_pipe: self.pipe.into(),
            unread: self.buf,
            skipping: self.skipping,
            start: self.start,
            child_log: self.child_log,
            claim: self.claim,
            settled: self.settled,
            waiting: self.waiting,
            pass_logs: self.pass_logs,
            requests,
            aborted: *lock_aborted(&self.aborted),
            exit,
        });
    }

    fn note_undecodable(&self, raw: &[u8]) {
        note_undecodable(&self.messages, &self.project, self.slot, raw);
    }

    fn handle(&mut self, line: &[u8]) {
        let decoded = std::str::from_utf8(line)
            .map_err(|_| report::Undecodable)
            .and_then(report::decode);
        let record = match decoded {
            Ok(record) => record,
            Err(report::Undecodable) => {
                self.note_undecodable(line);
                return;
            }
        };
        let (project, slot, kind) = (&self.project, self.slot, self.kind);
        // Whichever arm it falls in, even one that reports nothing: the Child is running again.
        if matches!(record, Some(Record::BoxStarted { .. })) {
            end_wait(&mut self.waiting, &self.messages, project, slot);
        }
        match record {
            // A later Box is a retry or a fix pass of the same Dispatch, not a second claim.
            // A recover Child's claim is spindrift's "recover"-phase record (PhaseRecover),
            // which starts no Box; a Box of another phase before it is no claim.
            Some(Record::BoxStarted {
                subject,
                phase,
                record_id,
                pass_log,
            }) if self.claim.is_none()
                && (kind != Kind::Recover || phase == report::RECOVER_PHASE) =>
            {
                // The launcher wrote it relative to the directory it runs in.
                let pass_log = pass_log.map(|p| self.state_dir.join(p));
                self.pass_logs.extend(pass_log.clone());
                let at = SystemTime::now();
                let _ = self.messages.send(Message::Claimed {
                    project: project.clone(),
                    slot,
                    kind,
                    subject: subject.clone(),
                    phase,
                    at,
                    record_id: record_id.clone(),
                    pass_log,
                });
                self.claim = Some(Claim {
                    subject,
                    at,
                    record_id,
                });
            }
            Some(Record::BoxStarted {
                subject,
                phase,
                pass_log,
                ..
            }) if self.claim.as_ref().is_some_and(|c| c.subject == subject) => {
                let pass_log = pass_log.map(|p| self.state_dir.join(p));
                self.pass_logs.extend(pass_log.clone());
                let _ = self.messages.send(Message::Event {
                    project: project.clone(),
                    slot,
                    event: Event::Box { phase, pass_log },
                });
            }
            // The open wait stays as it began: a second record must not leave a `WaitBegan`
            // with no `WaitEnded` to pair with.
            Some(Record::LimitWait { reset_at }) if !self.waiting => {
                self.waiting = true;
                let _ = self.messages.send(Message::WaitBegan {
                    project: project.clone(),
                    slot,
                    reset_at,
                });
            }
            Some(Record::Event(Event::CiWait {
                issue,
                pr_url,
                run_url,
            })) if self
                .claim
                .as_ref()
                .is_some_and(|c| c.subject.issue() == Some(issue.as_str())) =>
            {
                let _ = self.messages.send(Message::Event {
                    project: project.clone(),
                    slot,
                    event: Event::CiWait {
                        issue,
                        pr_url,
                        run_url,
                    },
                });
            }
            Some(Record::Event(Event::CiWait { .. })) => {}
            Some(Record::Event(event)) => {
                let _ = self.messages.send(Message::Event {
                    project: project.clone(),
                    slot,
                    event,
                });
            }
            Some(Record::Settled {
                subject,
                outcome,
                note,
                why,
                pr_url,
                record_id,
                recover,
                reason,
            }) if self.claim.as_ref().is_some_and(|c| c.subject == subject) => {
                // Only the first `settled` decides `pr-merged`, even if a later one differs: that dedupes
                // a repeat, and a PR left open then merged arrives as the sweep's late `pr-merged`. The
                // reason stays the first's so `settleReason` agrees with it.
                if self.settled.is_none()
                    && reason.as_deref() == Some("merged")
                    && let Subject::Issue(issue) = &subject
                {
                    let _ = self.messages.send(Message::Merged {
                        project: project.clone(),
                        slot,
                        issue: issue.clone(),
                        pr_url: pr_url.clone(),
                    });
                }
                let reason = self.settled.take().map_or(reason, |first| first.reason);
                self.settled = Some(Settled {
                    note,
                    why,
                    outcome,
                    pr_url,
                    record_id,
                    recover,
                    reason,
                });
            }
            _ => {}
        }
    }

    fn end(mut self, exit: Exit) {
        end_wait(&mut self.waiting, &self.messages, &self.project, self.slot);
        let claim = self.claim;
        let settled = self.settled;
        let reason = match (&exit, &claim) {
            (
                Exit::Exited {
                    code: Some(code), ..
                },
                None,
            ) => Some(Reason::from_code(*code)),
            _ => None,
        };
        // Set under the lock the waiter clears the pid with, so before the report this follows:
        // true only if the abort reached a launcher that was still unreaped.
        let stopped_on_request =
            matches!(exit, Exit::Exited { .. }) && lock_aborted(&self.aborted).is_some();
        let record_id = settled
            .as_ref()
            .and_then(|s| s.record_id.clone())
            .or_else(|| claim.as_ref().and_then(|c| c.record_id.clone()));
        let _ = self.messages.send(Message::Ended(End {
            project: self.project,
            slot: self.slot,
            kind: self.kind,
            issue: claim
                .as_ref()
                .and_then(|c| c.subject.issue().map(str::to_owned)),
            source: claim
                .as_ref()
                .and_then(|c| c.subject.source().map(str::to_owned)),
            start: self.start,
            claim: claim.as_ref().map(|c| c.at),
            exit,
            reason,
            stopped_on_request,
            record_id,
            pr_url: settled.as_ref().and_then(|s| s.pr_url.clone()),
            child_log: self.child_log,
            pass_logs: self.pass_logs,
            settle: settled.map(|s| Settle {
                outcome: s.outcome,
                note: s.note,
                why: s.why,
                recover: s.recover,
                settle_reason: s.reason,
            }),
        }));
    }
}

/// What `Stop::release` gives back of a running Child: enough for `take_up` to supervise it as
/// one started in-process, with nothing lost and nothing read twice. Dropping one without passing
/// it to `take_up` closes the pipe and leaves the launcher unreaped (a zombie) until this process
/// exits; `take_up` refuses a `pid` outside `1..=i32::MAX`.
#[derive(Debug)]
pub struct Released {
    /// The launcher, still this process's child and still unreaped unless `exit` is set.
    pub pid: u32,
    /// The read end of the report pipe, left open.
    pub report_pipe: OwnedFd,
    /// Bytes read from the pipe and not yet handled as a record.
    pub unread: Vec<u8>,
    /// Set when `unread` begins inside a line longer than `report::MAX_LINE`, whose rest is
    /// being dropped.
    pub skipping: bool,
    pub start: SystemTime,
    pub child_log: PathBuf,
    pub claim: Option<Claim>,
    /// The Child's settled record for the claimed issue, if one was read already.
    pub settled: Option<Settled>,
    /// A `WaitBegan` was sent and its `WaitEnded` not yet.
    pub waiting: bool,
    pub pass_logs: Vec<PathBuf>,
    /// How many stop requests the Child was sent.
    pub requests: u32,
    /// When the abort reached the launcher, if it did. A wall-clock time, so that whoever takes
    /// the Child up can count the rest of the bound on from it.
    pub aborted: Option<SystemTime>,
    /// Set when the launcher was reaped before the release: nothing is left to wait for.
    pub exit: Option<Exit>,
}

impl Stop {
    /// Takes the Child away from its watcher, which stops without reading another byte or sending
    /// `Ended`. `None` for a Stop that holds no launcher and once the Child has ended or been
    /// released. This Stop is inert afterwards. Blocks while the watcher finishes the record it
    /// is handling.
    pub fn release(&self) -> Option<Released> {
        let control = self
            .control
            .as_ref()?
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()?;
        // A failed write means the watcher is gone, which the receive below reports as `None`.
        let _ = (&*control.wake).write(&[0]);
        control.released.recv().ok()
    }
}

#[derive(Debug, Clone)]
pub struct Claim {
    pub subject: Subject,
    pub at: SystemTime,
    pub record_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Settled {
    pub note: Option<NoteClass>,
    pub why: Option<String>,
    pub outcome: Option<Outcome>,
    pub pr_url: Option<String>,
    pub record_id: Option<String>,
    pub recover: Option<RecoverOutcome>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct End {
    pub project: String,
    pub slot: u32,
    pub kind: Kind,
    /// Known only when the Child claimed one.
    pub issue: Option<String>,
    /// Known only when the Child claimed a Security source, which names no issue.
    pub source: Option<String>,
    pub start: SystemTime,
    pub claim: Option<SystemTime>,
    pub exit: Exit,
    /// Why a Child that exited with a code made no claim; `None` when it
    /// claimed, was killed by a signal, or timed out.
    pub reason: Option<Reason>,
    /// The launcher ended, by exit or by a signal, after the abort (the second stop request)
    /// reached it still running. False after a drain alone, when it was already gone, and for a
    /// timeout; not read from the exit code, which a drained launcher shares.
    pub stopped_on_request: bool,
    pub record_id: Option<String>,
    pub pr_url: Option<String>,
    pub child_log: PathBuf,
    /// Every Pass log the Child's Boxes announced, in order, as absolute paths.
    pub pass_logs: Vec<PathBuf>,
    /// What the Child's own settled record for the claimed issue said; never
    /// inferred from the exit. `None` when no such record arrived.
    pub settle: Option<Settle>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settle {
    /// `None` for a state this reader does not know.
    pub outcome: Option<Outcome>,
    pub note: Option<NoteClass>,
    /// The record's note text as the launcher wrote it; absent when empty.
    pub why: Option<String>,
    /// Read from the settled record's `outcome` field, which the pinned spindrift writes only for a
    /// recover settle; the Child's kind is not consulted.
    pub recover: Option<RecoverOutcome>,
    /// The record's `reason` as the launcher wrote it; absent from a launcher that predates it.
    pub settle_reason: Option<String>,
}

/// Why a Child ended without a claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    NothingToDo,
    NoneDispatchable,
    BoxAbsent,
    ConfigInvalid,
    StoppedOnRequest,
    NothingClaimed,
    Failed,
}

impl Reason {
    /// From spindrift's exit-code table (cmd/launcher/internal/exitcode,
    /// `DispatchTable`). An unknown code reads as `Failed`, as spindrift's
    /// `LookupDispatch` does; so do 4 and 5. Only called for a Child with no
    /// claim, so 0 is a clean exit that claimed nothing.
    fn from_code(code: i32) -> Reason {
        match code {
            0 => Reason::NothingClaimed,
            2 => Reason::NothingToDo,
            3 => Reason::NoneDispatchable,
            6 => Reason::ConfigInvalid,
            7 => Reason::StoppedOnRequest,
            8 => Reason::BoxAbsent,
            _ => Reason::Failed,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Exit {
    Exited {
        code: Option<i32>,
        signal: Option<i32>,
    },
    TimedOut {
        time_limit: Duration,
    },
}

fn note_undecodable(messages: &Sender<Message>, project: &str, slot: u32, raw: &[u8]) {
    let _ = messages.send(Message::Event {
        project: project.to_string(),
        slot,
        event: Event::undecodable(raw),
    });
}

impl Exit {
    /// `None` for a report that is no exit: the launcher was held, which a start has handled.
    fn of(report: Report) -> Option<Exit> {
        match report {
            Report::Exited { code, signal, .. } => Some(Exit::Exited { code, signal }),
            Report::TimedOut { time_limit, .. } => Some(Exit::TimedOut { time_limit }),
            Report::Held { .. } | Report::StateDirectory { .. } => None,
        }
    }

    fn report(&self, project: &str) -> Report {
        let project = project.to_string();
        match *self {
            Exit::Exited { code, signal } => Report::Exited {
                project,
                code,
                signal,
            },
            Exit::TimedOut { time_limit } => Report::TimedOut {
                project,
                time_limit,
            },
        }
    }
}

/// Sends `WaitEnded` if a wait is open, and closes it.
fn end_wait(waiting: &mut bool, messages: &Sender<Message>, project: &str, slot: u32) {
    if std::mem::take(waiting) {
        let _ = messages.send(Message::WaitEnded {
            project: project.to_string(),
            slot,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn requests(stop: &Stop) -> u32 {
        *stop.requests.lock().unwrap()
    }

    #[test]
    fn abort_counts_both_stop_signals_whether_or_not_one_was_already_sent() {
        let fresh = Stop::default();
        fresh.abort();
        assert_eq!(requests(&fresh), 2);

        let draining = Stop::default();
        draining.request();
        draining.abort();
        assert_eq!(requests(&draining), 2);

        fresh.abort();
        assert_eq!(requests(&fresh), 2);
    }
}
