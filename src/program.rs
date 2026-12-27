//! The running program: the edge around the scheduling core. It waits, turns what the launcher
//! modules report and the timers it sets into the core's events, and carries out the core's
//! actions. It decides nothing itself.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::hash::BuildHasher;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::awake::Zone;
use crate::box_build::{self, BoxBuilt};
use crate::child::{self, Child, Message, Stop};
use crate::child_record::{self, Leftover};
use crate::demand::{BlockerState, Cause, Held, Probe, Prober, Reading};
use crate::description::Description;
use crate::events::{self, Writer, rfc3339};
use crate::identity;
use crate::launch::{self, Host, Project};
use crate::lock;
use crate::old_roots;
use crate::pauses;
use crate::removal::Removal;
use crate::report::{self, NoteClass, Outcome, RecoverOutcome, launcher_text};
use crate::requests;
use crate::runtime_check::{self, RuntimeChecked};
use crate::schedule::{
    self, Action, BOX_CAUSE, BoxResult, ChildId, Config, Core, Demand, Event, FOREIGN_CLAIM_CAUSE,
    ForeignClaim, ForeignClaimHistory, Handed, Kind, MODEL_ACCOUNT_CAUSE, ProjectConfig,
    RUNTIME_CAUSE, Record, RuntimeCheckResult, StateDirectory, Timer,
};
use crate::secrets::FileProblem;
use crate::status;
use crate::sweep::{Sweep, Sweeper, Swept};

/// What wakes the loop: everything arrives on one channel so the core sees one event at a time.
enum Input {
    Child(Message),
    Reading(Reading),
    Timer(Timer),
    /// The credentials a start was waiting on have been read, on a thread of their own so a slow
    /// read holds up only that start.
    CredentialsRead {
        start: Pending,
        credentials: launch::Credentials,
    },
    /// A probe yielded no reading, so it is asked again.
    Reprobe(String),
    /// `child::start` failed outright, so no message will ever come for the Child.
    StartFailed(ChildId),
    /// A sweep ended.
    Swept(Swept),
    /// `Sweeper::sweep` failed outright, so no `Swept` will ever come for it.
    SweepNotStarted(String),
    /// A Box build ended.
    BoxBuilt(BoxBuilt),
    /// `box_build::build` failed outright, so no report will ever come for the build.
    BoxBuildNotStarted(String),
    /// A Runtime check ended.
    RuntimeChecked(RuntimeChecked),
    /// `runtime_check::check` failed outright, so no report will ever come for the check.
    RuntimeCheckNotStarted(String),
    /// The program was asked to stop: one SIGTERM or SIGINT.
    Stop,
    /// The Applied-build link now names another build than it last did, the running one at the
    /// start: the build it names, which may be the running build again. Sent by the link watcher
    /// at every such change, with the number of the read of the link it came from.
    LinkMoved {
        named: PathBuf,
        read: u64,
    },
    /// The watcher's tick: the Requests directory is to be looked at. The program, not the
    /// watcher, takes the files up, so none is removed once it is stopping or replacing and
    /// has nobody to answer it.
    RequestsDue,
    /// The edge removed a Project's ended pause file, so the core lifts the pause. Sent only
    /// after the file is gone: the core keeps the Project Paused until then.
    PauseEnded(String),
    /// A Child an earlier Katabatic left running, which was still alive after the abort wait, is
    /// gone: the id the core knows it by, and the record to remove.
    LeftoverEnded {
        child: ChildId,
        file: PathBuf,
        record: child_record::Record,
    },
}

/// A start waiting for its Project's credentials to be read.
enum Pending {
    Child {
        child: ChildId,
        project: String,
        kind: Kind,
        slot: usize,
    },
    Probe(String),
    Sweep(String),
}

/// The core's source of random amounts. `RandomState` carries per-process random
/// keys, so no extra crate is needed (ADR 0003).
struct Drawn {
    keys: std::collections::hash_map::RandomState,
    count: u64,
}

impl Drawn {
    fn new() -> Drawn {
        Drawn {
            keys: std::collections::hash_map::RandomState::new(),
            count: 0,
        }
    }
}

impl schedule::Source for Drawn {
    fn draw(&mut self) -> u32 {
        self.count = self.count.wrapping_add(1);
        (self.keys.hash_one(self.count) >> 32) as u32
    }
}

/// How long a queued event waits for a new one before the queue is tried again. A locked
/// database already costs its busy timeout per attempt, so retries cannot pile up on one.
const QUEUE_RETRY: Duration = Duration::from_secs(1);

/// What the writer thread is asked to do.
enum WriteRequest {
    Write(SystemTime, Box<events::Event>),
    /// Answered, once everything sent before it has been tried, with how many events the
    /// database still has not taken.
    Drain(Sender<usize>),
}

/// The Writer on a thread of its own. SQLite waits out its busy timeout on a locked database,
/// and a Child's start must never wait on that: the Edge only queues, and the one thread writes
/// in order, so the database still comes before stdout for each event. Dropping it writes what
/// is queued, then stops the thread.
struct EventWriter {
    requests: Option<Sender<WriteRequest>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl EventWriter {
    fn spawn(mut writer: Writer<io::Stdout>) -> io::Result<Self> {
        let (requests, queue) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("events".into())
            .spawn(move || {
                // Whether the last write to the Events database and to stdout failed: a target
                // that keeps failing is reported once, not once per event or retry.
                let mut unwritable = (false, false);
                loop {
                    let request = if writer.queued() == 0 {
                        queue
                            .recv()
                            .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
                    } else {
                        queue.recv_timeout(QUEUE_RETRY)
                    };
                    match request {
                        Ok(WriteRequest::Write(at, event)) => {
                            write_reporting(&mut writer, &mut unwritable, at, &event);
                        }
                        Ok(WriteRequest::Drain(done)) => {
                            // The last try: the exec this drain comes before takes the queue.
                            report_failure(
                                &mut unwritable.0,
                                writer.flush().err(),
                                "the Events database",
                            );
                            let _ = done.send(writer.queued());
                        }
                        // A quiet host still catches up: nothing new came to carry the queue.
                        // The same try runs once more as the program lets go of the thread.
                        Err(stop) => {
                            report_failure(
                                &mut unwritable.0,
                                writer.flush().err(),
                                "the Events database",
                            );
                            if stop == mpsc::RecvTimeoutError::Disconnected {
                                break;
                            }
                        }
                    }
                }
            })?;
        Ok(EventWriter {
            requests: Some(requests),
            thread: Some(thread),
        })
    }

    fn send(&self, at: SystemTime, event: events::Event) {
        if let Some(requests) = &self.requests {
            // The send fails only once the events thread has panicked.
            requests
                .send(WriteRequest::Write(at, Box::new(event)))
                .expect("the events thread has stopped");
        }
    }

    /// Returns when every event sent so far has been written, or tried, and the queue tried once
    /// more; the count is what stays queued. Before an `exec`, which would take the thread, and
    /// with it the queue, along. Zero when the thread is gone: nothing is left to lose.
    fn drain(&self) -> usize {
        let (done, wait) = mpsc::channel();
        if let Some(requests) = &self.requests
            && requests.send(WriteRequest::Drain(done)).is_ok()
        {
            return wait.recv().unwrap_or(0);
        }
        0
    }
}

impl Drop for EventWriter {
    fn drop(&mut self) {
        self.requests = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Writes `event` as of `at`. A failure is reported and the program goes on: the Events are
/// a record of what happened, not a condition of it.
fn write_reporting(
    writer: &mut Writer<io::Stdout>,
    unwritable: &mut (bool, bool),
    at: SystemTime,
    event: &events::Event,
) {
    let (database, stdout) = match writer.write(at, event) {
        Ok(()) => (None, None),
        Err(events::WriteError::Unwritable(e)) => {
            eprintln!("katabatic: cannot make an event line: {e}");
            return;
        }
        Err(events::WriteError::Output { database, stdout }) => (database, stdout),
    };
    report_failure(&mut unwritable.0, database, "the Events database");
    report_failure(&mut unwritable.1, stdout, "to stdout");
}

/// Names a failure to write `target` unless the last attempt failed too. `None` is a success,
/// after which the next failure is named again.
fn report_failure(failing: &mut bool, failure: Option<impl std::fmt::Display>, target: &str) {
    if let Some(e) = &failure
        && !*failing
    {
        eprintln!("katabatic: cannot write {target}: {e}");
    }
    *failing = failure.is_some();
}

struct Edge {
    host: Host,
    projects: HashMap<String, Project>,
    /// The Projects whose Runtime check must also find cgroup delegation.
    requires_delegation: HashSet<String>,
    /// What each Project's `child-started` says of the build it runs.
    builds: HashMap<String, Build>,
    /// The Configuration's revision; absent for a dirty build.
    revision: Option<String>,
    /// Every event goes through it, to the Events database and stdout.
    writer: EventWriter,
    /// Mints each Child's identity before it is spawned, apart from the Events database.
    child_ids: identity::Generator,
    prober: Prober,
    abort_wait: Duration,
    base_interval: Duration,
    probe_time_limit: Duration,
    /// A Request made longer ago than this is refused as stale. Decided here, not in the core,
    /// which has no wall clock.
    requests_max_age: Duration,
    origin: Instant,
    /// Each Project's `next_trial` as a stamp, with the core time it was made for. The stamp is
    /// fixed when `next_trial` changes, not recomputed per pass: a stamp from the wall clock
    /// would differ every pass, and the status file would be rewritten every time.
    next_trial_stamps: HashMap<String, (Duration, String)>,
    inputs: Sender<Input>,
    messages: Sender<Message>,
    readings: Sender<Reading>,
    sweeper: Sweeper,
    sweep_time_limit: Duration,
    sweeps: Sender<Swept>,
    nix_dir: PathBuf,
    box_build_time_limit: Duration,
    box_builds: Sender<BoxBuilt>,
    runtime_check_time_limit: Duration,
    runtime_checks: Sender<RuntimeChecked>,
    directories: Sender<(String, StateDirectory)>,
    /// A Child's messages name it by Project and Slot, the core's events by id.
    live: HashMap<(String, u32), Live>,
    /// The Projects the edge has reported Held for "credentials" and not yet ended, with what
    /// that Hold said.
    held: HashMap<String, events::HeldCause>,
    /// The Projects whose probe's (sweep's) credentials are being read. Another probe (sweep)
    /// for one is dropped, as it is while one runs.
    probe_reads: HashSet<String>,
    sweep_reads: HashSet<String>,
    /// The Children whose credentials are being read, each with the records about it (its start,
    /// a turn that expired) that the core asks for at once but that are written only when the
    /// Child is live.
    awaiting_credentials: HashMap<ChildId, Vec<Record>>,
    /// Set by the first request to stop; the core is not called again after it.
    stopping: bool,
    /// Whether the last look at the Requests directory failed, so a lasting failure is told once.
    requests_unreadable: bool,
    /// The core's zero on the wall clock, as time since the epoch: a pause's end is a wall-clock
    /// time and the core counts from `origin`.
    wall_origin: Duration,
    /// The enabled Projects, whose state directories are looked at for a pause.
    pausable: Vec<String>,
    /// The pause file each Project had at the last look, so a pause is told to the core and
    /// recorded when it appears or changes, and its going when it vanishes.
    pauses: HashMap<String, pauses::Found>,
    /// Projects whose ended pause file could not be removed, so the failure is told once.
    pause_stuck: HashSet<String>,
    /// The stops `step` has heard; `stop_unheard` compares it with what the signal handler took.
    stops_heard: u64,
    /// Probes started and not yet read. Each ends within its time limit, and the program
    /// does not leave while one runs.
    probes: usize,
    /// Sweeps started and not yet reported. Each ends within its time limit, and the program
    /// does not leave while one runs: its launcher would outlive the program.
    sweeps_running: usize,
    /// Box builds started and not yet reported. Each ends within its time limit, and the program
    /// does not leave while one runs: its launcher would outlive the program.
    box_builds_running: usize,
    /// Runtime checks started and not yet reported. Each ends within its time limit, and the
    /// program does not leave while one runs: its launcher would outlive the program.
    runtime_checks_running: usize,
    /// Leftover Children handed to the core and not yet gone, by the core's id for each: record
    /// ids restart in every Katabatic, so two can share one. A replacement skips the settle that
    /// finds them again, so the new build would run its Children beside them uncounted. Each comes
    /// with the build its record names.
    leftovers: HashMap<ChildId, (status::LeftoverStatus, PathBuf)>,
    /// The build of each Child this program holds a record file for, by that file: live Children,
    /// those taken up across a Handoff, leftovers being watched, and a Child that did not stop,
    /// whose record stays. Removed only where the record is.
    recorded: HashMap<PathBuf, PathBuf>,
    /// The older builds `roots/` was last brought to, absent before the first time.
    rooted: Option<BTreeSet<PathBuf>>,
    /// When the last attempt at `roots/` left something undone, and what it printed. Tried again
    /// once `roots_retry` has passed, not at every step: each try may run Nix.
    roots_failed: Option<(Instant, Vec<String>)>,
    /// The wait between a failed attempt at `roots/` and the next: the Applied-build check
    /// interval, the pace at which the State root is already looked at.
    roots_retry: Duration,
    /// Whether each build a replacement was aimed at takes up Children, asked once per build. A
    /// build that does not is waited out instead: it would treat a Handoff as one without Children
    /// and lose the ones that crossed.
    takes_up: HashMap<PathBuf, bool>,
    /// When each running probe began. A reading's `at` is the time the edge handles it; this goes
    /// only into `seen`, because a claim made while the probe ran is not in what it saw.
    probe_began: HashMap<String, Duration>,
    /// Projects whose probe failed with no answer since. Only an answer clears this, so a refusal
    /// in the middle of a failing period neither ends it nor starts another.
    failing: HashSet<String>,
    /// Projects whose latest sweep failed, so only a change in how sweeps go is reported.
    sweep_failing: HashSet<String>,
    /// Stamped when the result arrives, so a status pass never recomputes it.
    last_sweeps: HashMap<String, status::LastSweep>,
    /// Projects whose latest probe was refused for the rate limit.
    refused: HashSet<String>,
    /// Each Project's latest counts as (research, work, recover), absent before the first reading.
    /// Demand changed is written only when a reading differs from these.
    demand: HashMap<String, (u64, u64, u64)>,
    /// Each Project's latest External blocker list; absent means empty, so a first empty reading
    /// writes nothing. External blockers changed is written only when a reading differs from this.
    blockers: HashMap<String, Vec<events::BlockedIssue>>,
    /// Every enabled Project's name, tracker, scope and route, which a blocker reference is
    /// matched against.
    owners: Vec<Owner>,
    /// Each Project's latest count of issues held by a blocker on its own route, absent before
    /// the first reading. Only the status file shows it, so a change writes no event.
    held_on_route: HashMap<String, u64>,
    /// When each Project's latest probe began, and whether it has since yielded no reading.
    /// Absent before the Project's first ask.
    asks: HashMap<String, (SystemTime, bool)>,
    /// Where `status.json` goes: absolute, so a later change of working directory cannot move it.
    state_root: PathBuf,
    /// The Applied build this program runs from, which a Child's record names.
    build: PathBuf,
    /// The build the link names, from when the program began waiting to replace itself; while it
    /// is set the edge starts no launcher of the running build. Cleared only once a cancelled
    /// replacement has been handed to the core as `ResumeStarting`.
    replacing: Option<PathBuf>,
    /// Why the build the link named could not be started, with the link read it came from: kept
    /// after `resume` clears `replacing`, and shown only until a later read of the link, so it is
    /// never taken for a failure of the same build Applied again.
    failed: Option<(u64, String)>,
    /// The replacement was cancelled, but probes or sweeps it ended are still out; their results
    /// must not reach the core, so the resume waits for them.
    resuming: bool,
    /// What the link was last read as naming, by the watcher or by `replace`.
    link_read: Arc<Mutex<LinkRead>>,
    spindrift_version: String,
    /// The configured `logRemoval.days`, `None` while log removal is disabled.
    log_removal_days: Option<u64>,
    pool_size: u64,
    /// Every configured Project, enabled or not, in name order.
    project_names: Vec<String>,
    /// The status last written, or tried: the file is rewritten only when this changes.
    last_status: Option<status::Status>,
    /// Whether the last write of the status file failed: a file that keeps failing is reported
    /// once, not once per pass.
    status_unwritable: bool,
}

/// A Child the edge still holds.
struct Live {
    child: ChildId,
    /// Minted before the Child starts; a Child taken up from a Handoff keeps the one its record
    /// holds, or gets one then if an older build left none. `None` only when minting failed.
    child_id: Option<String>,
    stop: Stop,
    kind: Kind,
    /// The issue it claimed, which a later Box event does not repeat.
    issue: Option<String>,
    started: SystemTime,
    claimed: Option<SystemTime>,
    /// The reset the open wait began with; `None` when not waiting or none was reported.
    /// A Child handed across has none, as the handoff carries no reset.
    wait_reset: Option<String>,
    /// What a later Katabatic reads of this Child; `None` when it could not be made.
    record: Option<child_record::Record>,
}

/// The running Child that holds the durable id an abort Request names.
fn aborted_child(live: &HashMap<(String, u32), Live>, target: &str) -> Option<ChildId> {
    live.values()
        .find(|l| l.child_id.as_deref() == Some(target))
        .map(|l| l.child)
}

/// An enabled Project as far as naming a blocker's owner needs it. The description keeps a
/// disabled Project by name alone, so a disabled owner cannot be recognised.
struct Owner {
    name: String,
    tracker: String,
    scope: String,
    route: String,
}

/// The held list as written to the event and the status. Sorted by issue then blocker as text (so
/// `10` comes before `7`), so a probe that lists the same set in another order is not a change.
fn blocked_issues(owners: &[Owner], project: &str, held: Vec<Held>) -> Vec<events::BlockedIssue> {
    let mut blocked: Vec<events::BlockedIssue> = held
        .into_iter()
        .map(|h| events::BlockedIssue {
            project: owning_project(owners, project, &h.blocker),
            issue: launcher_text(&h.issue),
            blocker: launcher_text(&h.blocker),
            state: match h.state {
                BlockerState::Open => "open",
                BlockerState::Unreadable => "unreadable",
            }
            .into(),
            error: h.error.as_deref().map(launcher_text),
        })
        .collect();
    blocked.sort_by(|a, b| (&a.issue, &a.blocker).cmp(&(&b.issue, &b.blocker)));
    blocked
}

/// The Project a blocker reference points at. A reference carries no labels, so only a Project
/// whose route is its whole scope is certain to hold the issue; one with a narrower route is
/// never named. The holder is never named as the owner of its own External blocker. A reference
/// is `owner/repo#N`, `#N`, a bare number, or a Jira key `KEY-N`; any other form names nobody.
/// Scopes compare without letter case, as GitHub and Jira compare them.
fn owning_project(owners: &[Owner], holder: &str, blocker: &str) -> Option<String> {
    if blocker.contains("://") {
        return None;
    }
    let held_by = owners.iter().find(|o| o.name == holder)?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let scope = match blocker.rsplit_once('#') {
        Some((repo, n)) if digits(n) && repo.is_empty() => held_by.scope.as_str(),
        Some((repo, n)) if digits(n) && repo.contains('/') => repo,
        Some(_) => return None,
        None if digits(blocker) => held_by.scope.as_str(),
        None => match blocker.rsplit_once('-') {
            Some((key, n)) if digits(n) && !key.is_empty() => key,
            _ => return None,
        },
    };
    let mut candidates = owners.iter().filter(|o| {
        o.tracker == held_by.tracker
            && o.scope.eq_ignore_ascii_case(scope)
            && o.route.is_empty()
            && o.name != holder
    });
    match (candidates.next(), candidates.next()) {
        (Some(only), None) => Some(only.name.clone()),
        _ => None,
    }
}

/// A Project's pin, the spindrift version it runs, the Model account its Children use, its issue
/// tracker and its own Awake window.
struct Build {
    pin: String,
    spindrift_version: String,
    model_acct: Option<String>,
    tracker: status::TrackerStatus,
    awake_window: Vec<status::AwakeSpan>,
}

/// What a program that replaced itself passes to its successor, which runs in the same process.
pub struct Handoff {
    /// The descriptor of the State root lock, left open across the exec.
    pub lock: RawFd,
    /// The build that handed over.
    pub old: PathBuf,
    /// The Children the old program left running, already taken up from their records: `main`
    /// does that before anything that can fail, so none is left holding a pipe nobody reads.
    pub children: Vec<(child_record::Record, child::Released, bool)>,
}

/// Runs the program on `description` until it is asked to stop and its Children have ended. A
/// start without a `handoff` takes the State root lock and settles what a dead program left; one
/// with it already holds the lock and supervises the Children it was handed. `build` is the build
/// this program runs from, as `main` resolved and checked it: the Applied-build link is not read
/// again for it, since it may have moved since.
pub fn run(
    description: &Description,
    state_root: PathBuf,
    build: PathBuf,
    handoff: Option<Handoff>,
) -> io::Result<()> {
    // Before the lock, so a zone file that cannot be read stops the start with nothing taken.
    let time_zone = match &description.time_zone_file {
        Some(file) => {
            Zone::load_named(file).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
        }
        None => Zone::utc(),
    };
    let state_root = std::path::absolute(&state_root).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("cannot make the state root {state_root:?} absolute: {e}"),
        )
    })?;
    let lock = match &handoff {
        Some(handoff) => lock::Lock::adopt(&state_root, handoff.lock)?,
        None => lock::acquire(&state_root)?,
    };
    let writer = EventWriter::spawn(
        Writer::new(&state_root, io::stdout())?.removing(Removal::of(description)),
    )?;
    let origin = Instant::now();
    let wall_origin = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .saturating_sub(origin.elapsed());
    let (inputs, receiver) = mpsc::channel();
    // Before anything starts, so no signal finds the default disposition and kills the program.
    watch_for_stop(&inputs).expect("cannot watch for SIGTERM and SIGINT");
    let (messages, message_rx) = mpsc::channel();
    let (readings, reading_rx) = mpsc::channel();
    let (sweeps, sweep_rx) = mpsc::channel();
    let (box_builds, box_build_rx) = mpsc::channel();
    let (runtime_checks, runtime_check_rx) = mpsc::channel();
    let (directories, directory_rx) = mpsc::channel();
    forward(message_rx, &inputs, Input::Child);
    forward(reading_rx, &inputs, Input::Reading);
    forward(sweep_rx, &inputs, Input::Swept);
    forward(box_build_rx, &inputs, Input::BoxBuilt);
    forward(runtime_check_rx, &inputs, Input::RuntimeChecked);
    forward(directory_rx, &inputs, |(project, directory)| {
        Input::Reading(Reading::StateDirectory { project, directory })
    });

    let settings = &description.host_settings;
    let mut edge = Edge {
        host: description.launch_host(state_root.clone()),
        projects: description
            .projects
            .iter()
            .map(|p| (p.name.clone(), p.launch_project()))
            .collect(),
        requires_delegation: description
            .projects
            .iter()
            .filter(|p| p.requires_cgroup_delegation)
            .map(|p| p.name.clone())
            .collect(),
        builds: description
            .projects
            .iter()
            .map(|p| {
                let build = Build {
                    pin: p.pin.clone(),
                    spindrift_version: p.spindrift_version.clone(),
                    model_acct: p.model_acct.clone(),
                    tracker: status::TrackerStatus {
                        name: p.issue_tracker.name.clone(),
                        scope: p.issue_tracker.scope.clone(),
                    },
                    awake_window: p.awake_window.iter().map(status::AwakeSpan::from).collect(),
                };
                (p.name.clone(), build)
            })
            .collect(),
        revision: description.revision.clone(),
        writer,
        child_ids: identity::Generator::new(),
        prober: Prober::new(),
        abort_wait: settings.child_abort_wait,
        base_interval: settings.probe_base_interval,
        probe_time_limit: settings.probe_time_limit,
        requests_max_age: settings.requests_max_age,
        origin,
        next_trial_stamps: HashMap::new(),
        inputs,
        messages,
        readings,
        sweeper: Sweeper::new(),
        sweep_time_limit: settings.late_merge_sweep_time_limit,
        sweeps,
        nix_dir: description
            .nix_program
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default(),
        box_build_time_limit: settings.box_build_time_limit,
        box_builds,
        runtime_check_time_limit: settings.runtime_check_time_limit,
        runtime_checks,
        directories,
        live: HashMap::new(),
        held: HashMap::new(),
        probe_reads: HashSet::new(),
        sweep_reads: HashSet::new(),
        awaiting_credentials: HashMap::new(),
        stopping: false,
        requests_unreadable: false,
        wall_origin,
        pausable: description
            .projects
            .iter()
            .filter(|p| p.enabled)
            .map(|p| p.name.clone())
            .collect(),
        pauses: HashMap::new(),
        pause_stuck: HashSet::new(),
        stops_heard: 0,
        probes: 0,
        sweeps_running: 0,
        box_builds_running: 0,
        runtime_checks_running: 0,
        leftovers: HashMap::new(),
        recorded: HashMap::new(),
        rooted: None,
        roots_failed: None,
        roots_retry: settings.applied_build_check_interval,
        takes_up: HashMap::new(),
        probe_began: HashMap::new(),
        failing: HashSet::new(),
        sweep_failing: HashSet::new(),
        last_sweeps: HashMap::new(),
        refused: HashSet::new(),
        demand: HashMap::new(),
        blockers: HashMap::new(),
        owners: description
            .projects
            .iter()
            .map(|p| Owner {
                name: p.name.clone(),
                tracker: p.issue_tracker.name.clone(),
                scope: p.issue_tracker.scope.clone(),
                route: p.issue_tracker.route.clone(),
            })
            .collect(),
        held_on_route: HashMap::new(),
        asks: HashMap::new(),
        link_read: Arc::new(Mutex::new(LinkRead {
            named: build.clone(),
            at: link_modified(&state_root.join(crate::state_root::APPLIED)),
            reads: 0,
        })),
        build,
        replacing: None,
        failed: None,
        resuming: false,
        state_root,
        spindrift_version: description.spindrift_version.clone(),
        log_removal_days: settings.log_removal_age.map(|age| age.as_secs() / 86_400),
        pool_size: description.pool_size,
        project_names: {
            let mut names: Vec<String> = description
                .projects
                .iter()
                .map(|p| p.name.clone())
                .collect();
            names.extend(description.disabled.iter().cloned());
            names.sort();
            names
        },
        last_status: None,
        status_unwritable: false,
    };
    let config = Config {
        pool_size: usize::try_from(description.pool_size).unwrap_or(usize::MAX),
        base_interval: settings.probe_base_interval,
        idle_ceiling: settings.probe_idle_ceiling,
        backing_off_ceiling: settings.backing_off_ceiling,
        turn_bound: settings.child_turn_bound,
        backing_off_threshold: u32::try_from(settings.backing_off_threshold).unwrap_or(u32::MAX),
        backing_off_first_wait: settings.backing_off_first_wait,
        sweep_interval: settings.late_merge_sweep_interval,
        check_interval: settings.check_interval,
        box_builds: usize::try_from(settings.box_build_concurrency).unwrap_or(usize::MAX),
        wall_origin,
        awake_window: description.awake_window.clone(),
        time_zone: Box::new(time_zone),
        projects: description
            .projects
            .iter()
            .map(|p| ProjectConfig {
                name: p.name.clone(),
                enabled: p.enabled,
                scope: p.issue_tracker.scope.clone(),
                tracker: p.issue_tracker.name.clone(),
                has_pull_requests: p.has_pull_requests,
                weight: usize::try_from(p.weight).unwrap_or(usize::MAX),
                cap: p.cap.map(|cap| usize::try_from(cap).unwrap_or(usize::MAX)),
                idle_ceiling: p.probe_idle_ceiling,
                model_acct: p.model_acct.clone(),
                awake_window: p.awake_window.clone(),
            })
            // The description says nothing more of a disabled Project than its name; the core
            // needs the name to tell a Request for one from a Request for no Project at all.
            .chain(description.disabled.iter().map(|name| ProjectConfig {
                name: name.clone(),
                enabled: false,
                scope: String::new(),
                tracker: String::new(),
                has_pull_requests: false,
                weight: 1,
                cap: None,
                idle_ceiling: None,
                model_acct: None,
                awake_window: Vec::new(),
            }))
            .collect(),
    };
    let (survivors, crossed) = match handoff {
        Some(handoff) => {
            let crossed = edge.take_up_crossed(handoff.children)?;
            edge.emit(&events::Event::Replaced {
                old: handoff.old.to_string_lossy().into_owned(),
                new: edge.build.to_string_lossy().into_owned(),
                children: crossed.len() as u64,
            });
            (Vec::new(), crossed)
        }
        None => (edge.settle_leftovers(settings.child_abort_wait), Vec::new()),
    };
    for (file, record) in &survivors {
        edge.recorded.insert(file.clone(), record.build.clone());
    }
    // Unconditional, whatever the set: roots an earlier Katabatic left must not outlive its
    // Children.
    edge.sync_roots();
    // The link may have moved on since this build was chosen. Waiting for the watcher's first look
    // would let this build start probes, box builds and Children of its own meanwhile.
    let link = edge.state_root.join(crate::state_root::APPLIED);
    if let Ok(named) = link.canonicalize()
        && named != edge.build
    {
        locked(&edge.link_read).name(&link, named.clone());
        edge.begin_replacing(named);
    }
    watch_the_link(
        &edge.state_root,
        Arc::clone(&edge.link_read),
        settings.applied_build_check_interval,
        &edge.inputs,
    );
    let mut handed = handed(&survivors);
    for (handed, (file, record)) in handed.iter().zip(survivors) {
        edge.leftovers.insert(
            handed.child,
            (
                status::LeftoverStatus {
                    child: record.id,
                    project: record.project.clone(),
                    slot: handed.slot as u64,
                    issue: record.issue.clone(),
                    state: status::LeftoverState::AskedToStop,
                },
                record.build.clone(),
            ),
        );
        watch_a_leftover(
            handed.child,
            file,
            record,
            settings.child_leftover_check_interval,
            &edge.inputs,
        );
    }
    handed.extend(crossed);
    // The Apply that removed a Project is the one whose build starts here, so what it removed
    // has its pause taken now.
    let declared: Vec<String> = description
        .projects
        .iter()
        .map(|p| p.name.clone())
        .chain(description.disabled.iter().cloned())
        .collect();
    for (project, e) in pauses::remove_undeclared(&edge.state_root, &declared) {
        eprintln!("katabatic: cannot remove the pause of the removed Project {project}: {e}");
    }
    let paused = edge.read_pauses_at_start();
    let (mut core, first) = Core::new_paused(
        config,
        origin.elapsed(),
        Box::new(Drawn::new()),
        handed,
        &paused,
    );
    edge.carry_out(first);
    if edge.replacing.is_some() {
        let actions = core.handle(Event::StopStarting {
            at: edge.origin.elapsed(),
        });
        edge.carry_out(actions);
    }
    edge.write_status(&core);
    loop {
        // Before the first input too: a program with nothing live need not wait for one.
        if let Some(named) = edge.ready_to_replace(&core).map(Path::to_path_buf)
            && let Some(failure) = edge.replace(&mut core, &receiver, &lock, &named)
        {
            return Err(failure);
        }
        if edge.resuming && !edge.stopping && edge.probes == 0 && edge.sweeps_running == 0 {
            edge.resume(&mut core);
            edge.write_status(&core);
        }
        if edge.stopping
            && edge.live.is_empty()
            && edge.probes == 0
            && edge.sweeps_running == 0
            && edge.box_builds_running == 0
            && edge.runtime_checks_running == 0
        {
            break;
        }
        // No input arrives on its own while idle, so a failed root is retried on this timeout.
        let input = match edge.roots_retry_in() {
            Some(wait) => match receiver.recv_timeout(wait) {
                Ok(input) => input,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    edge.sync_roots();
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            },
            None => match receiver.recv() {
                Ok(input) => input,
                Err(_) => break,
            },
        };
        edge.step(&mut core, input);
    }
    Ok(())
}

/// What the link was last read as naming, shared by the watcher and `replace`. The reads are
/// numbered so a `LinkMoved` a later read has overtaken can be told from the current one.
struct LinkRead {
    named: PathBuf,
    /// When the link was first seen naming `named`: its own modification time, so that it tells
    /// when the link moved. Not refreshed by a later read of the same build, since Nix may
    /// re-create the link in place with the same target.
    at: SystemTime,
    reads: u64,
}

impl LinkRead {
    /// Takes `named` as read from `link`; `at` changes only if it is another build.
    fn name(&mut self, link: &Path, named: PathBuf) {
        if named != self.named {
            self.at = link_modified(link);
            self.named = named;
        }
    }
}

/// The link's own modification time, not its target's; now if it cannot be had.
fn link_modified(link: &Path) -> SystemTime {
    std::fs::symlink_metadata(link)
        .and_then(|meta| meta.modified())
        .unwrap_or_else(|_| SystemTime::now())
}

fn locked(read: &Mutex<LinkRead>) -> MutexGuard<'_, LinkRead> {
    read.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Looks at the Applied-build link every `interval` and sends `Input::LinkMoved` each time it
/// names a build other than the one last read, by the watcher or by `replace`: a move back to
/// the running build is seen too, and a build `replace` already resolved is not named again. A
/// link that cannot be resolved is not a move. Each tick also sends `Input::RequestsDue`.
fn watch_the_link(
    state_root: &Path,
    last: Arc<Mutex<LinkRead>>,
    interval: Duration,
    inputs: &Sender<Input>,
) {
    let link = state_root.join(crate::state_root::APPLIED);
    let inputs = inputs.clone();
    thread::spawn(move || {
        loop {
            thread::sleep(interval);
            // Read and sent under the lock, so no read of `replace` falls between them.
            {
                let mut seen = locked(&last);
                if let Ok(named) = link.canonicalize()
                    && named != seen.named
                {
                    seen.name(&link, named.clone());
                    seen.reads += 1;
                    let read = seen.reads;
                    if inputs.send(Input::LinkMoved { named, read }).is_err() {
                        return;
                    }
                }
            }
            if inputs.send(Input::RequestsDue).is_err() {
                return;
            }
        }
    });
}

/// The write end of the pipe the signal handler pokes; -1 until `watch_for_stop` has set it up.
static STOP_PIPE: AtomicI32 = AtomicI32::new(-1);

/// Stop signals the handler has taken, so one still on its way to the Edge can be told from none.
static STOPS_SIGNALLED: AtomicU64 = AtomicU64::new(0);

/// What the Edge does when the link is read as naming a build other than it did before.
#[derive(Debug, PartialEq)]
enum LinkMove {
    /// Stopping: nothing is changed.
    Ignore,
    /// The link names the running build and no wait is on.
    Nothing,
    /// The link is back on the running build while a wait is on.
    Cancel,
    /// A wait is on and not given up: it ends on the build now named.
    Retarget,
    /// A new wait begins, after a given-up one or with none before.
    Begin,
}

fn link_move(stopping: bool, replacing: bool, resuming: bool, to_running: bool) -> LinkMove {
    if stopping {
        return LinkMove::Ignore;
    }
    match (replacing, to_running) {
        (false, true) => LinkMove::Nothing,
        (true, true) => LinkMove::Cancel,
        (true, false) if !resuming => LinkMove::Retarget,
        (true, false) | (false, false) => LinkMove::Begin,
    }
}

/// Whether a first stop request has a wait to cancel, and so writes `replacement-cancelled`:
/// not when the wait was already given up and only waits for what it ended to be reaped.
fn stop_cancels_wait(replacing: bool, resuming: bool) -> bool {
    replacing && !resuming
}

/// Carries a released Child's claim into its record, so a record written for or after a release
/// keeps what the Child had claimed.
fn take_claim(record: &mut child_record::Record, child: &child::Released) {
    if let Some(claim) = &child.claim {
        record.claimed = true;
        record.issue = Some(claim.issue.clone());
    }
}

/// Whether a stop signal has come that the Edge, having heard `heard` stops, has not yet heard.
fn stop_unheard(heard: u64) -> bool {
    STOPS_SIGNALLED.load(Ordering::Acquire) > heard
}

extern "C" fn on_stop_signal(_: libc::c_int) {
    // SAFETY: only async-signal-safe calls. errno is put back so the interrupted code never
    // sees a failure that was the handler's.
    unsafe {
        let errno = *libc::__errno_location();
        STOPS_SIGNALLED.fetch_add(1, Ordering::Release);
        let fd = STOP_PIPE.load(Ordering::Relaxed);
        // A full pipe already holds a request that has not been read, so the failure is dropped.
        libc::write(fd, [0_u8].as_ptr().cast(), 1);
        *libc::__errno_location() = errno;
    }
}

/// Has SIGTERM and SIGINT each send an `Input::Stop`. A handler, not a blocked signal: a caught
/// signal goes back to its default in a launcher, where a blocked one stays blocked.
fn watch_for_stop(inputs: &Sender<Input>) -> io::Result<()> {
    let mut fds = [0; 2];
    // SAFETY: fds has room for the two descriptors pipe2 writes.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both descriptors are open and ours alone.
    let (mut read, write) = unsafe { (File::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    // Non-blocking, so a handler can never wait on a reader that is behind.
    // SAFETY: the descriptor is open.
    unsafe { libc::fcntl(write.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
    STOP_PIPE.store(write.into_raw_fd(), Ordering::Relaxed);
    // SAFETY: an all-zero sigaction is valid; the handler touches only async-signal-safe state.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_stop_signal as extern "C" fn(libc::c_int) as usize;
        action.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&mut action.sa_mask);
        for signal in [libc::SIGTERM, libc::SIGINT] {
            if libc::sigaction(signal, &action, std::ptr::null_mut()) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    let inputs = inputs.clone();
    thread::spawn(move || {
        let mut buf = [0_u8; 16];
        loop {
            match read.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    for _ in 0..n {
                        if inputs.send(Input::Stop).is_err() {
                            return;
                        }
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    });
    Ok(())
}

fn forward<T: Send + 'static>(
    from: mpsc::Receiver<T>,
    to: &Sender<Input>,
    wrap: impl Fn(T) -> Input + Send + 'static,
) {
    let to = to.clone();
    thread::spawn(move || {
        while let Ok(item) = from.recv() {
            if to.send(wrap(item)).is_err() {
                break;
            }
        }
    });
}

impl Edge {
    /// The core's events for one input, stamped with the time the edge saw it.
    fn events(&mut self, input: Input) -> Vec<Event> {
        let at = self.origin.elapsed();
        match input {
            Input::Timer(timer) => vec![Event::TimerFired { timer, at }],
            Input::StartFailed(child) => {
                self.forget(child);
                vec![
                    Event::ChildEnding {
                        child,
                        ending: schedule::Ending::Failed,
                        at,
                    },
                    Event::ChildNotStarted { child, at },
                ]
            }
            Input::Reading(Reading::Counts {
                project,
                work,
                research,
                recover,
                in_progress,
                held,
                held_on_route,
                ..
            }) => {
                let seen = self.probe_began.remove(&project).unwrap_or(at);
                if let Some(ask) = self.asks.get_mut(&project) {
                    ask.1 = false;
                }
                self.refused.remove(&project);
                if self.failing.remove(&project) {
                    self.emit(&events::Event::ProbeRecovered {
                        project: project.clone(),
                    });
                }
                let mut events = Vec::new();
                // Before the reading, so the refill it triggers sees no Hold.
                if self.held.remove(&project).is_some() {
                    self.emit(&events::Event::HoldEnded {
                        project: project.clone(),
                        cause: events::HoldEndedCause::Credentials,
                    });
                    events.push(Event::HoldEnded {
                        project: project.clone(),
                        cause: "credentials".into(),
                        at,
                    });
                }
                // Before the core can drop the reading as stale; a stale one still changes what was seen.
                if self
                    .demand
                    .insert(project.clone(), (research, work, recover))
                    != Some((research, work, recover))
                {
                    self.emit(&events::Event::DemandChanged {
                        project: project.clone(),
                        research,
                        work,
                        recover,
                    });
                }
                let blocked = blocked_issues(&self.owners, &project, held);
                self.held_on_route.insert(project.clone(), held_on_route);
                if self.blockers.get(&project).map_or(&[][..], Vec::as_slice) != blocked {
                    self.emit(&events::Event::ExternalBlockersChanged {
                        project: project.clone(),
                        issues: blocked.clone(),
                    });
                    self.blockers.insert(project.clone(), blocked);
                }
                events.push(Event::Reading {
                    project,
                    at,
                    seen,
                    demand: Demand {
                        recover: usize::try_from(recover).unwrap_or(usize::MAX),
                        research: usize::try_from(research).unwrap_or(usize::MAX),
                        work: usize::try_from(work).unwrap_or(usize::MAX),
                    },
                    in_progress,
                });
                events
            }
            Input::Reading(Reading::StateDirectory { project, directory }) => {
                vec![Event::StateDirectory {
                    project,
                    directory,
                    at,
                }]
            }
            Input::Reading(other) => self.no_reading(other, at),
            Input::CredentialsRead {
                start: Pending::Child { child, .. },
                ..
            } if self.replacing.is_some() => {
                // The Child never ran: its Slot and starting turn go back uncounted, and the records
                // queued for it are never written.
                self.awaiting_credentials.remove(&child);
                vec![Event::ChildNotStarted { child, at }]
            }
            Input::CredentialsRead { start, credentials } => {
                self.credentials_read(start, credentials);
                Vec::new()
            }
            Input::Reprobe(project) => {
                self.read_for_probe(project);
                Vec::new()
            }
            Input::Child(message) => self.child_events(message, at),
            Input::Stop | Input::LinkMoved { .. } | Input::RequestsDue | Input::PauseEnded(_) => {
                Vec::new()
            }
            Input::LeftoverEnded {
                child,
                file,
                record,
            } => {
                self.leftovers.remove(&child);
                child_record::forget(&file, &record);
                self.recorded.remove(&file);
                self.emit(&leftover_event(Leftover::Ended, &record));
                vec![
                    Event::ChildEnding {
                        child,
                        ending: schedule::Ending::Excused,
                        at,
                    },
                    Event::ChildEnded { child, at },
                ]
            }
            Input::Swept(Swept::Swept {
                project,
                skipped_logs,
                late_merges,
            }) => {
                self.record_sweep(&project, true, skipped_logs);
                self.emit_late_merges(&project, late_merges);
                if self.sweep_failing.remove(&project) {
                    self.emit(&events::Event::SweepRecovered {
                        project: project.clone(),
                    });
                }
                vec![Event::Swept { project, at }]
            }
            Input::Swept(Swept::Failed {
                project,
                output,
                skipped_logs,
                late_merges,
                ..
            }) => {
                self.record_sweep(&project, false, skipped_logs);
                self.emit_late_merges(&project, late_merges);
                if self.sweep_failing.insert(project.clone()) {
                    self.emit(&sweep_failed_event(&project, output.as_deref()));
                }
                vec![Event::SweepFailed { project, at }]
            }
            Input::SweepNotStarted(project) => {
                self.record_sweep(&project, false, Vec::new());
                if self.sweep_failing.insert(project.clone()) {
                    self.emit(&sweep_failed_event(&project, None));
                }
                vec![Event::SweepFailed { project, at }]
            }
            Input::BoxBuilt(built) => vec![Self::box_built(built, at)],
            Input::BoxBuildNotStarted(project) => vec![Self::box_build_not_started(project, at)],
            Input::RuntimeChecked(checked) => vec![Self::runtime_checked(checked, at)],
            Input::RuntimeCheckNotStarted(project) => {
                vec![Self::runtime_check_not_started(project, at)]
            }
        }
    }

    fn record_sweep(&mut self, project: &str, succeeded: bool, skipped_logs: Vec<String>) {
        self.last_sweeps.insert(
            project.to_owned(),
            status::LastSweep {
                ended: rfc3339(SystemTime::now()).unwrap_or_default(),
                succeeded,
                skipped_logs,
            },
        );
    }

    /// One `late-merge-recorded` per issue, ahead of the sweep's own outcome: each is a new fact,
    /// so none is held back the way a repeated failure is. Each is paired with a late `pr-merged`
    /// that carries no slot, Child or PR URL: the sweep names only Record IDs.
    fn emit_late_merges(&mut self, project: &str, issues: Vec<String>) {
        for issue in issues {
            self.emit(&events::Event::PrMerged {
                project: project.to_owned(),
                slot: None,
                child: None,
                child_id: None,
                issue: issue.clone(),
                pr_url: None,
                late: true,
            });
            self.emit(&events::Event::LateMergeRecorded {
                project: project.to_owned(),
                issue,
            });
        }
    }

    /// What the core is told of a build that ended. The core decides whether it earns a
    /// `box-built` line and writes it; the build's log is already written either way.
    fn box_built(built: BoxBuilt, at: Duration) -> Event {
        let result = match built.result {
            box_build::Outcome::Passed => BoxResult::Passed,
            box_build::Outcome::Failed { .. } => BoxResult::Failed,
            box_build::Outcome::TimedOut { .. } => BoxResult::TimedOut,
        };
        Event::BoxBuilt {
            project: built.project,
            result,
            output: absolute_text(&built.output),
            seconds: built.elapsed.as_secs(),
            at,
        }
    }

    /// A build that never started counts as failed, with no output file.
    fn box_build_not_started(project: String, at: Duration) -> Event {
        Event::BoxBuilt {
            project,
            result: BoxResult::Failed,
            output: String::new(),
            seconds: 0,
            at,
        }
    }

    /// What the core is told of a Runtime check that ended; a failure carries its words as the
    /// reason, which the core does not read.
    fn runtime_checked(checked: RuntimeChecked, at: Duration) -> Event {
        let result = match checked.result {
            runtime_check::Outcome::Passed => RuntimeCheckResult::Passed,
            runtime_check::Outcome::Failed { rows } => {
                let words = rows
                    .iter()
                    .map(|row| {
                        [row.output.as_str(), row.remedy.as_str()]
                            .into_iter()
                            .filter(|part| !part.is_empty())
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .filter(|text| !text.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                RuntimeCheckResult::Failed {
                    reason: if words.is_empty() {
                        format!(
                            "the check failed with no failing row; its output is in {}",
                            absolute_text(&checked.output)
                        )
                    } else {
                        words
                    },
                }
            }
            runtime_check::Outcome::TimedOut { time_limit } => RuntimeCheckResult::Failed {
                reason: format!(
                    "the check timed out after {}s; its output is in {}",
                    time_limit.as_secs(),
                    absolute_text(&checked.output)
                ),
            },
            runtime_check::Outcome::NoResult => RuntimeCheckResult::Failed {
                reason: format!(
                    "the check gave no result; its output is in {}",
                    absolute_text(&checked.output)
                ),
            },
        };
        Event::RuntimeChecked {
            project: checked.project,
            result,
            at,
        }
    }

    /// A check that never started counts as failed, with no output file to name.
    fn runtime_check_not_started(project: String, at: Duration) -> Event {
        Event::RuntimeChecked {
            project,
            result: RuntimeCheckResult::Failed {
                reason: "the check could not be started".into(),
            },
            at,
        }
    }

    /// Whether `input` is a message of this build's probes, sweeps or timers for them, which the
    /// core must not hear once the program is waiting to replace itself.
    fn of_the_old_build(input: &Input) -> bool {
        match input {
            Input::Reading(_) | Input::Swept(_) | Input::SweepNotStarted(_) | Input::Reprobe(_) => {
                true
            }
            Input::Timer(timer) => !matches!(timer, Timer::Turn(_)),
            _ => false,
        }
    }

    /// The link names `applied`: written, and from then on no launcher of the running build starts
    /// and every probe and sweep still out is ended; each is reaped and its message is discarded.
    fn begin_replacing(&mut self, applied: PathBuf) {
        self.prober.end_all();
        self.sweeper.end_all();
        self.emit(&events::Event::BeganWaitingToReplaceItself {
            running: self.build.to_string_lossy().into_owned(),
            applied: applied.to_string_lossy().into_owned(),
        });
        self.replacing = Some(applied);
    }

    /// Whether nothing of this build is left to wait for: no Child holds the starting turn, no
    /// leftover is held, no probe or sweep runs, and every running Child has a record to cross by.
    /// Gives the build the link named when waiting began.
    fn ready_to_replace(&self, core: &Core) -> Option<&Path> {
        let ready = !self.stopping
            && !self.resuming
            && core.starting_turn().is_none()
            // A Child with no record has nothing for the new program to take it up from.
            && self.live.values().all(|live| live.record.is_some())
            && self.probes == 0
            && self.sweeps_running == 0
            && self.box_builds_running == 0
            && self.runtime_checks_running == 0
            && self.leftovers.is_empty();
        self.replacing.as_deref().filter(|_| ready)
    }

    /// The link was read as naming `named`, which is not what it named before. Not the case any
    /// more when a later read, the watcher's or `replace`'s, has come since: that one decides.
    fn link_moved(&mut self, core: &mut Core, named: PathBuf, read: u64) {
        if read != locked(&self.link_read).reads {
            return;
        }
        let to_running = named == self.build;
        let what = link_move(
            self.stopping,
            self.replacing.is_some(),
            self.resuming,
            to_running,
        );
        if what == LinkMove::Ignore {
            return;
        }
        match what {
            LinkMove::Ignore | LinkMove::Nothing => {}
            LinkMove::Cancel => self.cancel_replacement(),
            // The replacement resolves the link itself, so it ends on the last build named.
            LinkMove::Retarget => self.replacing = Some(named),
            LinkMove::Begin => {
                self.resuming = false;
                self.begin_replacing(named);
                // Harmless when the core is already stopped: it has nothing more to stop.
                let actions = core.handle(Event::StopStarting {
                    at: self.origin.elapsed(),
                });
                self.carry_out(actions);
            }
        }
    }

    /// The link names the running build again. Written at once; the core hears of it in `resume`,
    /// once no probe or sweep that waiting ended is still out.
    fn cancel_replacement(&mut self) {
        let Some(applied) = self.replacing.clone() else {
            return;
        };
        self.give_up_replacement(&events::Event::ReplacementCancelled {
            running: self.build.to_string_lossy().into_owned(),
            applied: applied.to_string_lossy().into_owned(),
        });
    }

    /// The build the link names cannot be started. Written at once, and the wait is given up as
    /// for a cancel; nothing tries again until the link next moves.
    fn replacement_failed(&mut self, applied: &Path, why: &io::Error) {
        eprintln!(
            "katabatic: cannot replace the program with the build at {}: {why}",
            applied.display()
        );
        self.failed = Some((locked(&self.link_read).reads, why.to_string()));
        self.give_up_replacement(&events::Event::ReplacementFailed {
            running: self.build.to_string_lossy().into_owned(),
            applied: applied.to_string_lossy().into_owned(),
            why: why.to_string(),
        });
    }

    fn give_up_replacement(&mut self, event: &events::Event) {
        if self.resuming {
            return;
        }
        self.emit(event);
        self.resuming = true;
    }

    /// Takes back the wait: launchers may start again, and the core starts what is due.
    fn resume(&mut self, core: &mut Core) {
        self.resuming = false;
        self.replacing = None;
        let actions = core.handle(Event::ResumeStarting {
            at: self.origin.elapsed(),
        });
        self.carry_out(actions);
    }

    /// One input, as the loop hears it.
    fn step(&mut self, core: &mut Core, input: Input) {
        if matches!(input, Input::Stop) {
            self.stops_heard += 1;
        }
        let discard = self.replacing.is_some() && Edge::of_the_old_build(&input);
        if let Input::CredentialsRead { start, .. } = &input {
            match start {
                Pending::Probe(project) => {
                    self.probe_reads.remove(project);
                }
                Pending::Sweep(project) => {
                    self.sweep_reads.remove(project);
                }
                Pending::Child { .. } => {}
            }
        }
        // The state directory report is not the probe's answer; the probe still runs after it.
        if let Input::Reading(reading) = &input
            && !matches!(reading, Reading::StateDirectory { .. })
        {
            self.probes = self.probes.saturating_sub(1);
        }
        if matches!(input, Input::Swept(_)) {
            self.sweeps_running = self.sweeps_running.saturating_sub(1);
        }
        if matches!(input, Input::BoxBuilt(_) | Input::BoxBuildNotStarted(_)) {
            self.box_builds_running = self.box_builds_running.saturating_sub(1);
        }
        if matches!(
            input,
            Input::RuntimeChecked(_) | Input::RuntimeCheckNotStarted(_)
        ) {
            self.runtime_checks_running = self.runtime_checks_running.saturating_sub(1);
        }
        if discard {
            // Heard of only to count it out: the build that asked is going.
        } else if let Input::LinkMoved { named, read } = input {
            self.link_moved(core, named, read);
        } else if matches!(input, Input::RequestsDue) {
            self.take_up_requests(core);
            self.scan_pauses(core);
        } else if let Input::PauseEnded(project) = input {
            // A scan between `expire_file` and this took up a newer pause, which is not this
            // one's to lift.
            if !self.pauses.contains_key(&project) {
                let actions = core.handle(Event::Resumed {
                    project,
                    at: self.origin.elapsed(),
                });
                self.carry_out(actions);
            }
        } else if matches!(input, Input::Stop) {
            let first = !self.stopping;
            self.stop();
            if first {
                // Without this the core would start what a passing Box build frees.
                let actions = core.handle(Event::StopStarting {
                    at: self.origin.elapsed(),
                });
                self.carry_out(actions);
            }
        } else if self.stopping {
            for event in self.follow(input) {
                let actions = core.handle(event);
                self.carry_out(actions);
            }
        } else {
            for event in self.events(input) {
                let actions = core.handle(event);
                self.carry_out(actions);
            }
        }
        self.sync_roots();
        self.write_status(core);
    }

    /// A pause's end on the core's clock.
    fn core_time(&self, at: SystemTime) -> Duration {
        at.duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .saturating_sub(self.wall_origin)
    }

    /// Reads every enabled Project's pause before the core exists. One already ended is removed
    /// and recorded with its own end. One in force is handed to the core and not recorded as
    /// `paused`: a running Katabatic recorded it when it saw it, and a restart or Handoff would
    /// otherwise record it again. One made while Katabatic was down, or waiting to replace itself,
    /// is never recorded as `paused`.
    fn read_pauses_at_start(&mut self) -> BTreeMap<String, Duration> {
        let now = SystemTime::now();
        let mut paused = BTreeMap::new();
        for project in self.pausable.clone() {
            let Some(found) = pauses::read(&self.state_root, &project) else {
                continue;
            };
            if found.ends() <= now {
                self.expire_file(&project, found.ends());
            } else {
                paused.insert(project.clone(), self.core_time(found.ends()));
                self.pauses.insert(project, found);
            }
        }
        paused
    }

    /// Takes the pause files to the core as they appear, change and go. A file that cannot be
    /// read is no pause. An ended one is settled here too, not left to the core's timer alone: a
    /// build that stopped and carried on lost its timers.
    fn scan_pauses(&mut self, core: &mut Core) {
        if self.stopping || self.replacing.is_some() {
            return;
        }
        let now = SystemTime::now();
        for project in self.pausable.clone() {
            let found = pauses::read(&self.state_root, &project);
            let seen = self.pauses.get(&project).cloned();
            let at = self.origin.elapsed();
            let event = match (seen, found) {
                (None, None) => {
                    self.pause_stuck.remove(&project);
                    continue;
                }
                (Some(_), None) => {
                    self.pauses.remove(&project);
                    self.emit(&events::Event::Resumed {
                        project: project.clone(),
                    });
                    Event::Resumed { project, at }
                }
                (seen, Some(found)) if found.ends() <= now => {
                    self.expire_file(&project, found.ends());
                    if seen.is_none() {
                        continue;
                    }
                    Event::Resumed { project, at }
                }
                (seen, Some(found)) => {
                    if seen.as_ref() == Some(&found) {
                        continue;
                    }
                    let (made, origin) = match &found {
                        pauses::Found::Known(pause) => {
                            (rfc3339(pause.made), Some(pause.origin.clone()))
                        }
                        pauses::Found::Partial { .. } => (None, None),
                    };
                    self.emit(&events::Event::Paused {
                        project: project.clone(),
                        made,
                        origin,
                        ends: rfc3339(found.ends()).unwrap_or_default(),
                    });
                    let ends = self.core_time(found.ends());
                    self.pauses.insert(project.clone(), found);
                    Event::Paused { project, ends, at }
                }
            };
            let actions = core.handle(event);
            self.carry_out(actions);
        }
    }

    /// The core's timer for a pause fired, or found its end already past. The file is read again:
    /// a pause made over the one that ended, in the meantime, is not this one's to remove.
    fn pause_expired(&mut self, project: &str) {
        let seen = self.pauses.get(project).map(pauses::Found::ends);
        match pauses::read(&self.state_root, project) {
            Some(found) if found.ends() > SystemTime::now() && Some(found.ends()) != seen => {
                // The scan takes it up as a new pause, at once. The old entry is kept, so a resume
                // landing first is still seen as one, and the core stays Paused meanwhile.
                let _ = self.inputs.send(Input::RequestsDue);
            }
            Some(found) => {
                self.expire_file(project, found.ends());
                let _ = self.inputs.send(Input::PauseEnded(project.to_string()));
            }
            // Resumed at the last moment: the scan records that.
            None => {
                let _ = self.inputs.send(Input::RequestsDue);
            }
        }
    }

    /// Removes the ended pause file and records its expiry with its own end. Nothing is recorded
    /// when the file was already gone.
    fn expire_file(&mut self, project: &str, ends: SystemTime) {
        self.pauses.remove(project);
        match pauses::remove(&self.state_root, project) {
            Ok(true) => {
                self.pause_stuck.remove(project);
                self.emit(&events::Event::PauseExpired {
                    project: project.to_string(),
                    ends: rfc3339(ends).unwrap_or_default(),
                });
            }
            Ok(false) => {}
            Err(e) => {
                if self.pause_stuck.insert(project.to_string()) {
                    eprintln!("katabatic: cannot remove the ended pause of {project}: {e}");
                }
            }
        }
    }

    /// Passes each Request in the Requests directory to the core. Not while stopping or waiting
    /// to replace: nobody here would answer it, and the build that runs next takes it up.
    fn take_up_requests(&mut self, core: &mut Core) {
        if self.stopping || self.replacing.is_some() {
            return;
        }
        let taken = match requests::take_up(&self.state_root) {
            Ok(taken) => taken,
            Err(e) => {
                if !self.requests_unreadable {
                    eprintln!("katabatic: cannot take up Requests: {e}");
                }
                self.requests_unreadable = true;
                return;
            }
        };
        match taken.stuck.first() {
            Some((file, e)) if !self.requests_unreadable => {
                eprintln!("katabatic: cannot remove {}: {e}", file.display());
                self.requests_unreadable = true;
            }
            Some(_) => {}
            None => self.requests_unreadable = false,
        }
        for request in taken.unreadable {
            self.emit(&events::Event::RequestRefused {
                request,
                kind: None,
                target: None,
                origin: None,
                reason: requests::Refusal::Unreadable,
            });
        }
        for request in taken.requests {
            // A `made` in the future is not stale.
            let age = SystemTime::now()
                .duration_since(request.made)
                .unwrap_or_default();
            if age > self.requests_max_age {
                self.emit(&events::Event::RequestRefused {
                    request: request.id,
                    kind: Some(request.kind),
                    target: Some(request.target),
                    origin: Some(request.origin),
                    reason: requests::Refusal::Stale,
                });
                continue;
            }
            let at = self.origin.elapsed();
            let child = match request.kind {
                requests::Kind::Abort => aborted_child(&self.live, &request.target),
                _ => None,
            };
            let actions = core.handle(Event::Request { request, child, at });
            self.carry_out(actions);
        }
    }

    /// Takes every Child's record up to date with what releasing it gives back, keeps each report
    /// pipe open, and replaces this program with the build the link names (see `replace_itself`).
    /// Comes back, having replaced nothing, when it must wait: a Child had ended, a stop request
    /// came, its records could not be written, or the build takes up no Children and one still
    /// runs. The Children are then supervised here again, and the next input tries once more.
    /// A build that cannot be started is given up on (`replacement_failed`), the Children again
    /// supervised here. Otherwise comes back only with the failure to supervise a Child again or
    /// to undo the exec's preparation, which ends the program.
    fn replace(
        &mut self,
        core: &mut Core,
        receiver: &mpsc::Receiver<Input>,
        lock: &lock::Lock,
        named: &Path,
    ) -> Option<io::Error> {
        // Resolved once: the build probed below is the build executed, whatever the link does next.
        // The watcher's next look must compare with this read, not an older one, and a `LinkMoved`
        // still queued is made stale by it.
        let build = {
            let mut read = locked(&self.link_read);
            let build = self
                .state_root
                .join(crate::state_root::APPLIED)
                .canonicalize()
                .unwrap_or_else(|_| named.to_path_buf());
            read.name(
                &self.state_root.join(crate::state_root::APPLIED),
                build.clone(),
            );
            read.reads += 1;
            build
        };
        // Moved back before the watcher's next look: nothing to be replaced by.
        if build == self.build {
            self.cancel_replacement();
            return None;
        }
        self.replacing = Some(build.clone());
        if !self.live.is_empty() {
            match self.takes_up_children(&build) {
                Ok(true) => {}
                Ok(false) => return None,
                Err(e) => {
                    self.replacement_failed(&build, &e);
                    return None;
                }
            }
        }
        let keys: Vec<_> = self.live.keys().cloned().collect();
        let mut released = Vec::new();
        let mut ended = false;
        for key in keys {
            match self.live.get(&key).and_then(|live| live.stop.release()) {
                Some(child) => released.push((key, child)),
                // Its `Ended` is on the way; handled, it leaves nothing to release.
                None => ended = true,
            }
        }
        if ended {
            return self.take_back(released).err();
        }
        if !released.is_empty() {
            // Every watcher has stopped, so what they sent is all ahead of this. An exec would
            // lose it, and `Claimed` is sent before the watcher's claim is set.
            let _ = self.messages.send(Message::Flush);
            let mut stops = 0;
            while let Ok(input) = receiver.recv() {
                match input {
                    Input::Child(Message::Flush) => break,
                    // Its requests would reach no launcher, the Children being released.
                    Input::Stop => stops += 1,
                    input => self.step(core, input),
                }
            }
            if stops > 0 || self.ready_to_replace(core).is_none() {
                if let Err(e) = self.take_back(released) {
                    return Some(e);
                }
                for _ in 0..stops {
                    let _ = self.inputs.send(Input::Stop);
                }
                return None;
            }
            if let Err(e) = self.write_crossings(&released) {
                eprintln!("katabatic: cannot hand the Children over, not replacing yet: {e}");
                return self.take_back(released).err();
            }
        }
        // `released` stays open past the exec: its pipes are what the new program takes up.
        let failure = self.replace_itself(lock, &build);
        // Only an exec that failed, or none made for a stop yet to be heard, gets here, and the
        // Children are still ours.
        if let Err(e) = lock.close_on_exec() {
            return Some(e);
        }
        if let Err(e) = self.clear_crossings(&released) {
            return Some(e);
        }
        if let Err(e) = self.take_back(released) {
            return Some(e);
        }
        // The stop's own input follows; `stop` cancels the replacement and the drain begins.
        if let Some(failure) = failure {
            self.replacement_failed(&build, &failure);
        }
        None
    }

    /// Writes each released Child's record again without the crossing, which names this process
    /// as the one handing the Child over.
    fn clear_crossings(&mut self, released: &[((String, u32), child::Released)]) -> io::Result<()> {
        for (key, child) in released {
            let Some(record) = self.live.get_mut(key).and_then(|live| live.record.as_mut()) else {
                continue;
            };
            take_claim(record, child);
            record.crossing = None;
            child_record::write(&self.state_root, record)?;
        }
        Ok(())
    }

    /// Whether `build` takes up Children, asked of it once. Says once, when it does not, that the
    /// replacement waits for the Children to end instead. An unanswered probe counts as no for this
    /// call only, so a later input asks again. Fails when the build's program cannot be started to
    /// ask it, which means it cannot replace this one either; that is not remembered, as the build
    /// may be mended before the link next moves.
    fn takes_up_children(&mut self, build: &Path) -> io::Result<bool> {
        if let Some(&answer) = self.takes_up.get(build) {
            return Ok(answer);
        }
        let Some(answer) = crate::state_root::ask_takes_up_children(build)? else {
            return Ok(false);
        };
        if !answer {
            eprintln!(
                "katabatic: the build at {} takes up no Children, so the replacement waits for \
                 them to end",
                build.display()
            );
        }
        self.takes_up.insert(build.to_path_buf(), answer);
        Ok(answer)
    }

    /// Writes each Child's record with its crossing, then lets the pipes through an exec.
    fn write_crossings(&self, released: &[((String, u32), child::Released)]) -> io::Result<()> {
        let pid = std::process::id();
        let token = child_record::own_token()
            .ok_or_else(|| io::Error::other("cannot read this process's start time"))?;
        for (key, child) in released {
            let mut record = self
                .live
                .get(key)
                .and_then(|live| live.record.clone())
                .ok_or_else(|| io::Error::other("a Child has no record"))?;
            take_claim(&mut record, child);
            record.crossing = Some(Box::new(child_record::Crossing::of(child, pid, token)));
            child_record::write(&self.state_root, &record)?;
        }
        for (_, child) in released {
            child_record::close_on_exec(child.report_pipe.as_raw_fd(), false)?;
        }
        Ok(())
    }

    /// Supervises Children released for a replacement that did not happen, as before. Fails on the
    /// first Child it cannot supervise again: that Child's old `Stop` is spent and its pipe has
    /// gone with the `Released`, so nothing here could end it or report it. The program then
    /// exits, and the next start finds its record as a leftover and asks it to abort.
    fn take_back(&mut self, released: Vec<((String, u32), child::Released)>) -> io::Result<()> {
        for (key, child) in released {
            child_record::close_on_exec(child.report_pipe.as_raw_fd(), true).map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!(
                        "cannot take the report pipe of a Child of {} back: {e}",
                        key.0
                    ),
                )
            })?;
            let Some(live) = self.live.get_mut(&key) else {
                continue;
            };
            let launch = Child {
                slot: key.1,
                kind: launch_kind(live.kind),
                time_limit: Duration::MAX,
                abort_wait: self.abort_wait,
            };
            live.stop =
                child::take_up(&key.0, launch, child, self.messages.clone()).map_err(|e| {
                    io::Error::new(
                        e.kind(),
                        format!("cannot supervise a Child of {} again: {e}", key.0),
                    )
                })?;
        }
        Ok(())
    }

    /// Supervises the Children a Handoff carried over, and gives the core what it holds of each.
    /// Fails on the first it cannot supervise: its record no longer has the crossing, so it would
    /// run unsupervised while the core thought its Slot free. The next start without a Handoff
    /// finds it as a leftover and asks it to abort.
    fn take_up_crossed(
        &mut self,
        crossed: Vec<(child_record::Record, child::Released, bool)>,
    ) -> io::Result<Vec<Handed>> {
        let mut handed = Vec::new();
        for (record, released, minted) in crossed {
            let kind = kind_from_name(&record.kind);
            let claim = released.claim.as_ref().map(|c| c.at);
            let issue = released.claim.as_ref().map(|c| c.issue.clone());
            let waiting = released.waiting;
            let launch = Child {
                slot: record.slot,
                kind: launch_kind(kind),
                time_limit: Duration::MAX,
                abort_wait: self.abort_wait,
            };
            let stop = child::take_up(&record.project, launch, released, self.messages.clone())
                .map_err(|e| {
                    io::Error::new(
                        e.kind(),
                        format!("cannot supervise the handed Child {} again: {e}", record.id),
                    )
                })?;
            if minted && let Some(child_id) = record.child_id.clone() {
                self.emit(&events::Event::ChildAdopted {
                    project: record.project.clone(),
                    slot: record.slot,
                    child: record.id,
                    child_id,
                    kind: record.kind.clone(),
                    child_log: record.log.to_string_lossy().into_owned(),
                    pin: record.pin.clone(),
                    spindrift_version: record.spindrift_version.clone(),
                    configuration_revision: record.configuration_revision.clone(),
                    model_account: record.model_acct.clone(),
                    issue: record.issue.clone(),
                    started_at: events::rfc3339(
                        UNIX_EPOCH + Duration::from_secs(record.started_at),
                    ),
                });
            }
            let child = ChildId(record.id);
            handed.push(Handed {
                child,
                project: record.project.clone(),
                kind,
                slot: record.slot as usize,
                claimed: claim.is_some(),
                issue,
                waiting,
                acct: record.model_acct.clone(),
            });
            let started = stop
                .start()
                .unwrap_or(UNIX_EPOCH + Duration::from_secs(record.started_at));
            self.recorded.insert(
                child_record::path(&self.state_root, &record),
                record.build.clone(),
            );
            self.live.insert(
                (record.project.clone(), record.slot),
                Live {
                    child,
                    child_id: record.child_id.clone(),
                    stop,
                    kind,
                    issue: record.issue.clone(),
                    started,
                    claimed: claim,
                    wait_reset: None,
                    record: Some(record),
                },
            );
        }
        Ok(handed)
    }

    /// Replaces this program, in the same process, with the one of `build`, the lock held
    /// throughout. Returns only the failure to do so, or `None` when it did not try, a stop
    /// signal having come that the Edge has not yet heard: the new build would never stop.
    fn replace_itself(&self, lock: &lock::Lock, build: &Path) -> Option<io::Error> {
        if let Err(e) = lock.keep_across_exec() {
            return Some(e);
        }
        let mut command = std::process::Command::new(build.join("bin").join("katabatic"));
        command
            .arg("run")
            .arg("--state-root")
            .arg(&self.state_root)
            .arg("--handoff")
            .arg(lock.descriptor().to_string())
            .arg(&self.build);
        // The exec ends the writer thread with the process: what it has not written is lost. The
        // drain can take long, so it comes first: a stop signal arriving during it is caught by
        // the check below.
        let lost = self.writer.drain();
        // A signal landing after this check, before the new program installs its handler, is
        // still lost; the window is the exec itself.
        if stop_unheard(self.stops_heard) {
            return None;
        }
        // If the exec fails the program carries on and keeps the queue; the line then claims a
        // loss that did not happen, which beats claiming none for one that did.
        if lost > 0 {
            let events = if lost == 1 { "event" } else { "events" };
            eprintln!(
                "katabatic: {lost} {events} not yet in the Events database, lost to the Handoff"
            );
        }
        Some(exec_or_carry_on(&mut command))
    }

    /// A request to stop. The first has Children finish their issues, the second has them abort;
    /// `Stop::request` itself sends nothing after that.
    fn stop(&mut self) {
        if !self.stopping {
            // Stopping always means stopping: a wait to replace ends, and the next start runs
            // the Applied build.
            if stop_cancels_wait(self.replacing.is_some(), self.resuming) {
                self.cancel_replacement();
            }
            self.stopping = true;
            self.emit(&events::Event::Stopping);
        }
        for live in self.live.values() {
            live.stop.request();
        }
    }

    /// What is heard once stopping: only the ends of what is already running are followed. The core
    /// is told of a recover settle and a build end, so it can write the outcome; nothing starts.
    fn follow(&mut self, input: Input) -> Vec<Event> {
        let at = self.origin.elapsed();
        let mut told = Vec::new();
        match input {
            Input::Child(Message::Ended(end)) => {
                self.ended(&end);
                let key = (end.project.clone(), end.slot);
                told.extend(
                    self.live
                        .get(&key)
                        .and_then(|live| recover_settled(live.child, &end, at)),
                );
                self.finish(&key);
            }
            Input::Child(Message::Held { project, slot, .. }) => {
                self.finish(&(project, slot));
            }
            Input::Child(Message::DidNotStop {
                project,
                slot,
                abort_wait,
            }) => {
                eprintln!(
                    "katabatic: the Child of {project} in Slot {slot} did not stop within {abort_wait:?}; not waiting for it"
                );
                // The record stays: the Child may still be running, and the next start must find it.
                self.live.remove(&(project, slot));
            }
            Input::Child(Message::Claimed {
                project,
                slot,
                issue,
                phase,
                at,
                record_id,
                pass_log,
                ..
            }) => {
                self.claim_made(&project, slot, at);
                self.claimed(
                    &project,
                    slot,
                    &issue,
                    phase,
                    record_id,
                    pass_log.as_deref(),
                );
            }
            Input::Child(Message::Merged {
                project,
                slot,
                issue,
                pr_url,
            }) => self.pr_merged(&project, slot, issue, pr_url),
            Input::Child(Message::Event {
                project,
                slot,
                event,
            }) => self.reported(&project, slot, event),
            Input::StartFailed(child) => self.forget(child),
            // Nothing starts once stopping, so a Child waiting on its read is as one that failed to
            // start.
            Input::CredentialsRead {
                start: Pending::Child { child, .. },
                ..
            } => {
                self.awaiting_credentials.remove(&child);
                self.forget(child);
            }
            // The core is told so the status file shows the build's end; it asks for no build now.
            Input::BoxBuilt(built) => {
                told.push(Self::box_built(built, at));
            }
            Input::BoxBuildNotStarted(project) => {
                told.push(Self::box_build_not_started(project, at));
            }
            Input::RuntimeChecked(checked) => {
                told.push(Self::runtime_checked(checked, at));
            }
            Input::RuntimeCheckNotStarted(project) => {
                told.push(Self::runtime_check_not_started(project, at));
            }
            // Stopping does not wait for a leftover; one that ends meanwhile is still no longer
            // there for the next start to find, and the core has nothing to start.
            Input::LeftoverEnded {
                child,
                file,
                record,
            } => {
                self.leftovers.remove(&child);
                child_record::forget(&file, &record);
                self.recorded.remove(&file);
                self.emit(&leftover_event(Leftover::Ended, &record));
            }
            _ => {}
        }
        told
    }

    /// When a Child the edge still holds made its claim.
    fn claim_made(&mut self, project: &str, slot: u32, at: SystemTime) {
        if let Some(live) = self.live.get_mut(&(project.to_string(), slot)) {
            live.claimed = Some(at);
        }
    }

    /// A claim by a Child the edge still holds: the claim, then the Box it started with.
    fn claimed(
        &mut self,
        project: &str,
        slot: u32,
        issue: &str,
        phase: String,
        record_id: Option<String>,
        pass_log: Option<&Path>,
    ) {
        let Some(live) = self.live.get_mut(&(project.to_string(), slot)) else {
            return;
        };
        live.issue = Some(issue.to_string());
        if let Some(record) = &mut live.record {
            record.claimed = true;
            record.issue = Some(issue.to_string());
            if let Err(e) = child_record::write(&self.state_root, record) {
                eprintln!(
                    "katabatic: cannot rewrite the record of Child {}: {e}",
                    record.id
                );
            }
        }
        let (child, child_id) = (live.child.0, live.child_id.clone());
        self.emit(&events::Event::ChildClaimed {
            project: project.to_string(),
            slot,
            child,
            child_id,
            issue: issue.to_string(),
            record_id,
        });
        self.box_started(project, slot, Some(phase), pass_log);
    }

    /// A Box of the claimed issue; a Child that has claimed nothing has no issue to name.
    fn box_started(
        &mut self,
        project: &str,
        slot: u32,
        phase: Option<String>,
        pass_log: Option<&Path>,
    ) {
        let Some(live) = self.live.get(&(project.to_string(), slot)) else {
            return;
        };
        let Some(issue) = live.issue.clone() else {
            return;
        };
        let (child, child_id) = (live.child.0, live.child_id.clone());
        self.emit(&events::Event::BoxStarted {
            project: project.to_string(),
            slot,
            child,
            child_id,
            issue,
            phase,
            pass_log: pass_log.map(|p| p.to_string_lossy().into_owned()),
        });
    }

    fn wait_began(&mut self, project: &str, slot: u32, reset: Option<String>) {
        if let Some(live) = self.live.get_mut(&(project.to_string(), slot)) {
            live.wait_reset = reset.clone();
        }
        let Some((child, child_id, issue)) = self.claimed_child(project, slot) else {
            return;
        };
        self.emit(&events::Event::WaitingOutALimit {
            project: project.to_string(),
            slot,
            child,
            child_id,
            issue,
            reset,
        });
    }

    fn wait_ended(&mut self, project: &str, slot: u32) {
        let reset = self
            .live
            .get_mut(&(project.to_string(), slot))
            .and_then(|live| live.wait_reset.take());
        let Some((child, child_id, issue)) = self.claimed_child(project, slot) else {
            return;
        };
        self.emit(&events::Event::WaitingOutALimitEnded {
            project: project.to_string(),
            slot,
            child,
            child_id,
            issue,
            reset,
        });
    }

    /// The number, identity and issue of the live Child in `slot`; one that has claimed nothing has no issue.
    fn claimed_child(&self, project: &str, slot: u32) -> Option<(u64, Option<String>, String)> {
        let live = self.live.get(&(project.to_string(), slot))?;
        Some((live.child.0, live.child_id.clone(), live.issue.clone()?))
    }

    /// What a Child reported that changes neither its claim nor its outcome.
    fn reported(&mut self, project: &str, slot: u32, event: report::Event) {
        match event {
            report::Event::Box { phase, pass_log } => {
                self.box_started(project, slot, Some(phase), pass_log.as_deref());
            }
            report::Event::Undecodable { line } => {
                let Some(live) = self.live.get(&(project.to_string(), slot)) else {
                    return;
                };
                let (child, child_id) = (live.child.0, live.child_id.clone());
                self.emit(&events::Event::ReportLineUndecodable {
                    project: project.to_string(),
                    slot,
                    child,
                    child_id,
                    line,
                });
            }
            _ => {}
        }
    }

    /// A Child's settle said its PR merged; a Child the edge no longer holds is skipped, its event dropped.
    fn pr_merged(&mut self, project: &str, slot: u32, issue: String, pr_url: Option<String>) {
        let Some(live) = self.live.get(&(project.to_string(), slot)) else {
            return;
        };
        let (child, child_id) = (live.child.0, live.child_id.clone());
        self.emit(&events::Event::PrMerged {
            project: project.to_string(),
            slot: Some(slot),
            child: Some(child),
            child_id,
            issue,
            pr_url,
            late: false,
        });
    }

    /// The end of a Child the edge still holds; one without an id has nothing to name it by.
    fn ended(&mut self, end: &child::End) {
        let Some(live) = self.live.get(&(end.project.clone(), end.slot)) else {
            return;
        };
        let event = end_event(live.child.0, live.child_id.clone(), end);
        self.emit(&event);
    }

    /// A probe that yielded no counts: a Hold, a failure or a rate limit is printed. A failure or
    /// a rate limit goes to the core, which times the next probe; a Hold is asked again at the base.
    fn no_reading(&mut self, reading: Reading, at: Duration) -> Vec<Event> {
        let (Reading::Counts { project, .. }
        | Reading::CouldNotAsk { project, .. }
        | Reading::RateLimited { project, .. }) = &reading
        else {
            return Vec::new();
        };
        let project = project.clone();
        // A probe whose thread dies sends no reading, so its entry stays until the next probe of
        // the Project starts and overwrites it; nothing reads it before then.
        let seen = self.probe_began.remove(&project).unwrap_or(at);
        if let Some(ask) = self.asks.get_mut(&project) {
            ask.1 = true;
        }
        match reading {
            Reading::CouldNotAsk {
                cause: Cause::Held { missing, files },
                ..
            } => {
                // A Held Project is not failing, so the core is not told and cannot retry it.
                self.reprobe_later(&project);
                self.hold(project, &missing, &files, at)
                    .into_iter()
                    .collect()
            }
            Reading::CouldNotAsk { cause, output, .. } => {
                self.refused.remove(&project);
                if self.failing.insert(project.clone()) {
                    self.emit(&probe_failed_event(&project, &cause, output.as_deref()));
                }
                vec![Event::ProbeFailed {
                    project,
                    at,
                    seen,
                    reset: None,
                    rate_limited: false,
                }]
            }
            Reading::RateLimited { reset, output, .. } => {
                if self.refused.insert(project.clone()) {
                    self.emit(&probe_rate_limited_event(&project, reset, &output));
                }
                vec![Event::ProbeFailed {
                    project,
                    at,
                    seen,
                    reset: reset.and_then(|reset| on_core_clock(reset, at, SystemTime::now())),
                    rate_limited: true,
                }]
            }
            Reading::Counts { .. } | Reading::StateDirectory { .. } => Vec::new(),
        }
    }

    /// The Held event for `project`, unless it is already held for credentials.
    fn hold(
        &mut self,
        project: String,
        missing: &[Vec<String>],
        files: &[(PathBuf, FileProblem)],
        at: Duration,
    ) -> Option<Event> {
        if self.held.contains_key(&project) {
            return None;
        }
        let cause = credentials_cause(missing, files);
        self.held.insert(project.clone(), cause.clone());
        self.emit(&events::Event::Held {
            project: project.clone(),
            cause,
        });
        Some(Event::Held {
            project,
            cause: "credentials".into(),
            at,
        })
    }

    /// Asks again after one base interval, for a probe the core cannot retry: a Held Project,
    /// which is not failing, and a probe that would not spawn, which sends no reading.
    fn reprobe_later(&self, project: &str) {
        let inputs = self.inputs.clone();
        let project = project.to_string();
        let wait = self.base_interval;
        thread::spawn(move || {
            thread::sleep(wait);
            let _ = inputs.send(Input::Reprobe(project));
        });
    }

    fn child_events(&mut self, message: Message, at: Duration) -> Vec<Event> {
        let id = |edge: &Edge, project: &str, slot: u32| {
            edge.live
                .get(&(project.to_string(), slot))
                .map(|live| live.child)
        };
        match message {
            Message::Started { project, slot, .. } => id(self, &project, slot)
                .map(|child| Event::ChildStarted { child, at })
                .into_iter()
                .collect(),
            Message::Claimed {
                project,
                slot,
                issue,
                phase,
                at: claimed_at,
                record_id,
                pass_log,
                ..
            } => {
                self.claim_made(&project, slot, claimed_at);
                self.claimed(
                    &project,
                    slot,
                    &issue,
                    phase,
                    record_id,
                    pass_log.as_deref(),
                );
                id(self, &project, slot)
                    .map(|child| Event::ChildClaimed {
                        child,
                        at,
                        issue: issue.clone(),
                    })
                    .into_iter()
                    .collect()
            }
            Message::Ended(end) => {
                self.ended(&end);
                let Some(child) = id(self, &end.project, end.slot) else {
                    return Vec::new();
                };
                self.forget(child);
                let found_nothing = matches!(
                    end.reason,
                    Some(child::Reason::NothingToDo | child::Reason::NoneDispatchable)
                )
                .then_some(Event::ChildFoundNothing { child, at });
                let box_absent = (end.reason == Some(child::Reason::BoxAbsent))
                    .then_some(Event::ChildBoxAbsent { child, at });
                recover_settled(child, &end, at)
                    .into_iter()
                    .chain(found_nothing)
                    .chain(box_absent)
                    .chain(ending(&end).map(|ending| Event::ChildEnding { child, ending, at }))
                    .chain([Event::ChildEnded { child, at }])
                    .collect()
            }
            // Held first, so the core's refill after the Child is given back sees the hold.
            Message::Held {
                project,
                slot,
                missing,
                files,
            } => {
                let Some((child, child_id, kind)) = self
                    .live
                    .get(&(project.clone(), slot))
                    .map(|live| (live.child, live.child_id.clone(), live.kind))
                else {
                    return Vec::new();
                };
                self.forget(child);
                let held = self.hold(project.clone(), &missing, &files, at);
                self.emit(&events::Event::ChildNotStarted {
                    project,
                    slot,
                    child: child.0,
                    child_id,
                    kind: kind_name(&kind).into(),
                    why: "held".into(),
                    error: None,
                });
                held.into_iter()
                    .chain([Event::ChildNotStarted { child, at }])
                    .collect()
            }
            Message::DidNotStop {
                project,
                slot,
                abort_wait,
            } => {
                eprintln!(
                    "katabatic: the Child of {project} in Slot {slot} did not stop within {abort_wait:?}"
                );
                Vec::new()
            }
            Message::Flush => Vec::new(),
            Message::WaitBegan {
                project,
                slot,
                reset_at,
            } => {
                // Told to the core even when nothing is claimed yet: a Child that has not claimed
                // still draws on the Model account.
                self.wait_began(&project, slot, reset_at.clone());
                id(self, &project, slot)
                    .map(|child| Event::WaitingOutALimit {
                        child,
                        at,
                        reset: reset_at,
                    })
                    .into_iter()
                    .collect()
            }
            Message::WaitEnded { project, slot } => {
                self.wait_ended(&project, slot);
                id(self, &project, slot)
                    .map(|child| Event::WaitingOutALimitEnded { child, at })
                    .into_iter()
                    .collect()
            }
            Message::Merged {
                project,
                slot,
                issue,
                pr_url,
            } => {
                self.pr_merged(&project, slot, issue, pr_url);
                Vec::new()
            }
            Message::Event {
                project,
                slot,
                event,
            } => {
                self.reported(&project, slot, event);
                Vec::new()
            }
        }
    }

    fn forget(&mut self, child: ChildId) {
        let keys: Vec<_> = self
            .live
            .iter()
            .filter(|(_, live)| live.child == child)
            .map(|(key, _)| key.clone())
            .collect();
        for key in keys {
            self.finish(&key);
        }
    }

    /// Brings `roots/` to the builds other than the Applied one that a Child still has a record
    /// for. Does nothing while that is what it already holds, unless something failed and
    /// `roots_retry` has passed since; a failure is printed only when it differs from the last.
    fn sync_roots(&mut self) {
        // As Apply resolves it; unreadable, nothing is Applied and every Child's build is held.
        let applied = self
            .state_root
            .join(crate::state_root::APPLIED)
            .canonicalize()
            .ok();
        let wanted = old_roots::wanted(
            applied.as_deref(),
            self.recorded.values().map(PathBuf::as_path),
        );
        let retry_due = self.roots_retry_in() == Some(Duration::ZERO);
        if self.rooted.as_ref() == Some(&wanted) && !retry_due {
            return;
        }
        let failures = old_roots::hold(&self.state_root, &wanted);
        let printed = self.roots_failed.take().map(|(_, printed)| printed);
        if printed.as_ref() != Some(&failures) {
            for failure in &failures {
                eprintln!("katabatic: {failure}");
            }
        }
        if !failures.is_empty() {
            self.roots_failed = Some((Instant::now(), failures));
        }
        self.rooted = Some(wanted);
    }

    /// How long until a failed attempt at `roots/` is due again; none when nothing failed.
    fn roots_retry_in(&self) -> Option<Duration> {
        let (at, _) = self.roots_failed.as_ref()?;
        Some((*at + self.roots_retry).saturating_duration_since(Instant::now()))
    }

    /// Drops a Child whose launcher has ended, and its record with it.
    fn finish(&mut self, key: &(String, u32)) {
        let Some(live) = self.live.remove(key) else {
            return;
        };
        if let Some(record) = &live.record {
            match child_record::remove(&self.state_root, record) {
                Ok(()) => {
                    self.recorded
                        .remove(&child_record::path(&self.state_root, record));
                }
                Err(e) => eprintln!(
                    "katabatic: cannot remove the record of Child {}: {e}",
                    record.id
                ),
            }
        }
    }

    fn carry_out(&mut self, actions: Vec<Action>) {
        for action in actions {
            match action {
                Action::WriteEvent(record) => {
                    let (Record::ChildStarted { child, .. } | Record::TurnExpired { child }) =
                        &record
                    else {
                        self.write_record(&record);
                        continue;
                    };
                    // Written once the Child is live, as their events report the Child's log and slot.
                    if let Some(queue) = self.awaiting_credentials.get_mut(child) {
                        queue.push(record);
                    } else {
                        self.write_record(&record);
                    }
                }
                Action::StartChild {
                    child,
                    project,
                    kind,
                    slot,
                } => self.read_for_child(child, project, kind, slot),
                Action::Probe { project } => self.read_for_probe(project),
                Action::BuildBox { project } => self.build_box(&project),
                Action::Sweep { project } => self.read_for_sweep(project),
                Action::CheckRuntime { project } => self.check_runtime(&project),
                Action::SetTimer { timer, at } => self.set_timer(timer, at),
                // None when the Child ended between take-up and now.
                Action::AbortChild { child } => {
                    if let Some(live) = self.live.values().find(|l| l.child == child) {
                        live.stop.abort();
                    }
                }
                Action::PauseExpired { project } => self.pause_expired(&project),
            }
        }
    }

    fn read_for_child(&mut self, child: ChildId, project: String, kind: Kind, slot: usize) {
        if self.replacing.is_some() {
            return;
        }
        let Some(launch_project) = self.projects.get(&project).cloned() else {
            let _ = self.inputs.send(Input::StartFailed(child));
            return;
        };
        self.awaiting_credentials.insert(child, Vec::new());
        self.read_credentials_of(
            Pending::Child {
                child,
                project,
                kind,
                slot,
            },
            launch_project,
        );
    }

    fn read_for_probe(&mut self, project: String) {
        if self.replacing.is_some() {
            return;
        }
        let Some(launch_project) = self.projects.get(&project).cloned() else {
            return;
        };
        if self.probe_reads.insert(project.clone()) {
            self.read_credentials_of(Pending::Probe(project), launch_project);
        }
    }

    fn read_for_sweep(&mut self, project: String) {
        if self.replacing.is_some() {
            return;
        }
        let Some(launch_project) = self.projects.get(&project).cloned() else {
            let _ = self.inputs.send(Input::SweepNotStarted(project));
            return;
        };
        if self.sweep_reads.insert(project.clone()) {
            self.read_credentials_of(Pending::Sweep(project), launch_project);
        }
    }

    /// Reads the Project's credentials on a thread of its own, since the read may be slow, and
    /// hands them back as `Input::CredentialsRead`.
    fn read_credentials_of(&self, start: Pending, launch_project: Project) {
        let host = self.host.clone();
        let inputs = self.inputs.clone();
        thread::spawn(move || {
            let credentials = launch::read_credentials(&host, &launch_project);
            let _ = inputs.send(Input::CredentialsRead { start, credentials });
        });
    }

    /// Starts what waited for its credentials, as it would have started without the wait.
    fn credentials_read(&mut self, start: Pending, credentials: launch::Credentials) {
        match start {
            Pending::Child {
                child,
                project,
                kind,
                slot,
            } => {
                let queued = self.awaiting_credentials.remove(&child).unwrap_or_default();
                self.start_child(child, &project, kind, slot, credentials);
                if self.live.values().any(|live| live.child == child) {
                    for record in &queued {
                        self.write_record(record);
                    }
                }
            }
            Pending::Probe(project) => self.probe(&project, credentials),
            Pending::Sweep(project) => self.sweep(&project, credentials),
        }
    }

    fn start_child(
        &mut self,
        child: ChildId,
        project: &str,
        kind: Kind,
        slot: usize,
        credentials: launch::Credentials,
    ) {
        if self.replacing.is_some() {
            return;
        }
        let Some(launch_project) = self.projects.get(project) else {
            let _ = self.inputs.send(Input::StartFailed(child));
            return;
        };
        let Ok(slot) = u32::try_from(slot) else {
            let _ = self.inputs.send(Input::StartFailed(child));
            return;
        };
        let child_id = match self.child_ids.next(SystemTime::now()) {
            Ok(id) => id,
            Err(e) => {
                eprintln!("katabatic: cannot start a Child of {project}: {e}");
                let _ = self.inputs.send(Input::StartFailed(child));
                return;
            }
        };
        let started = child::start(
            &self.host,
            launch_project,
            Child {
                slot,
                kind: launch_kind(kind),
                // No setting bounds a Child's whole run.
                time_limit: Duration::MAX,
                abort_wait: self.abort_wait,
            },
            credentials,
            self.messages.clone(),
        );
        match started {
            Ok(stop) => {
                let started = SystemTime::now();
                let record =
                    self.child_record(&stop, (child, &child_id), project, kind, slot, started);
                if let Some(record) = &record {
                    self.recorded.insert(
                        child_record::path(&self.state_root, record),
                        record.build.clone(),
                    );
                }
                let live = Live {
                    child,
                    child_id: Some(child_id),
                    stop,
                    kind,
                    issue: None,
                    started,
                    claimed: None,
                    wait_reset: None,
                    record,
                };
                self.live.insert((project.to_string(), slot), live);
            }
            Err(e) => {
                // Pacing a repeatedly failing start belongs to #92 / #99, not this edge.
                eprintln!("katabatic: cannot start a Child of {project}: {e}");
                self.emit(&events::Event::ChildNotStarted {
                    project: project.to_string(),
                    slot,
                    child: child.0,
                    child_id: Some(child_id),
                    kind: kind_name(&kind).into(),
                    why: "launch-failed".into(),
                    error: Some(launcher_text(&e.to_string())),
                });
                let _ = self.inputs.send(Input::StartFailed(child));
            }
        }
    }

    /// The record of a Child just started, written at once (a failed write is reported and the
    /// record still returned). `None` when its launcher has already gone, its start token cannot
    /// be read, it has no Child log, or the Project has no build: nothing a later Katabatic could
    /// find or take up.
    fn child_record(
        &self,
        stop: &Stop,
        (child, child_id): (ChildId, &str),
        project: &str,
        kind: Kind,
        slot: u32,
        started: SystemTime,
    ) -> Option<child_record::Record> {
        let pid = stop.launcher_pid()?;
        let build = self.builds.get(project)?;
        let record = child_record::Record {
            id: child.0,
            child_id: Some(child_id.to_string()),
            project: project.to_string(),
            kind: kind_name(&kind).into(),
            slot,
            build: self.build.clone(),
            launcher_pid: pid,
            launcher_token: child_record::start_token(pid)?,
            started_at: started
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
            claimed: false,
            issue: None,
            log: stop.child_log()?.to_path_buf(),
            pin: build.pin.clone(),
            spindrift_version: build.spindrift_version.clone(),
            model_acct: build.model_acct.clone(),
            configuration_revision: self.revision.clone(),
            crossing: None,
        };
        if let Err(e) = child_record::write(&self.state_root, &record) {
            eprintln!(
                "katabatic: cannot write the record of Child {}: {e}",
                record.id
            );
        }
        Some(record)
    }

    /// Before anything is started: the Children an earlier Katabatic left running are asked to
    /// stop and waited for, up to the abort wait. Returns those still running after it.
    fn settle_leftovers(&mut self, abort_wait: Duration) -> Vec<(PathBuf, child_record::Record)> {
        let state_root = self.state_root.clone();
        child_record::settle_leftovers(&state_root, abort_wait, |step, record| {
            self.emit(&leftover_event(step, record));
        })
    }

    fn probe(&mut self, project: &str, credentials: launch::Credentials) {
        if self.replacing.is_some() {
            return;
        }
        let Some(launch_project) = self.projects.get(project) else {
            return;
        };
        let began = self.origin.elapsed();
        match self.prober.probe(
            &self.host,
            launch_project,
            self.probe_time_limit,
            credentials,
            self.readings.clone(),
        ) {
            Ok(Probe::Started) => {
                self.probes += 1;
                self.probe_began.insert(project.to_string(), began);
                self.asks
                    .insert(project.to_string(), (SystemTime::now(), false));
            }
            Ok(Probe::AlreadyRunning) => {}
            Err(e) => {
                eprintln!("katabatic: cannot probe {project}: {e}");
                self.reprobe_later(project);
            }
        }
    }

    fn sweep(&mut self, project: &str, credentials: launch::Credentials) {
        if self.replacing.is_some() {
            return;
        }
        let Some(launch_project) = self.projects.get(project) else {
            let _ = self
                .inputs
                .send(Input::SweepNotStarted(project.to_string()));
            return;
        };
        match self.sweeper.sweep(
            &self.host,
            launch_project,
            self.sweep_time_limit,
            credentials,
            self.sweeps.clone(),
        ) {
            Ok(Sweep::Started) => self.sweeps_running += 1,
            // The sweep already running reports for itself.
            Ok(Sweep::AlreadyRunning) => {}
            Err(e) => {
                eprintln!("katabatic: cannot sweep {project}: {e}");
                let _ = self
                    .inputs
                    .send(Input::SweepNotStarted(project.to_string()));
            }
        }
    }

    fn build_box(&mut self, project: &str) {
        if self.replacing.is_some() {
            return;
        }
        // Counted either way, so the decrement on the fed-back input balances.
        self.box_builds_running += 1;
        let started =
            self.projects.get(project).is_some_and(|launch_project| {
                match box_build::build(
                    &self.host,
                    launch_project,
                    &self.nix_dir,
                    self.box_build_time_limit,
                    self.box_builds.clone(),
                    self.directories.clone(),
                ) {
                    Ok(()) => true,
                    Err(e) => {
                        eprintln!("katabatic: cannot build the Box of {project}: {e}");
                        false
                    }
                }
            });
        if !started {
            let _ = self
                .inputs
                .send(Input::BoxBuildNotStarted(project.to_string()));
        }
    }

    fn check_runtime(&mut self, project: &str) {
        if self.replacing.is_some() {
            return;
        }
        // Counted either way, so the decrement on the fed-back input balances.
        self.runtime_checks_running += 1;
        let started = self.projects.get(project).is_some_and(|launch_project| {
            match runtime_check::check(
                &self.host,
                launch_project,
                self.requires_delegation.contains(project),
                self.runtime_check_time_limit,
                self.runtime_checks.clone(),
                self.directories.clone(),
            ) {
                Ok(()) => true,
                Err(e) => {
                    eprintln!("katabatic: cannot check the Runtime of {project}: {e}");
                    false
                }
            }
        });
        if !started {
            let _ = self
                .inputs
                .send(Input::RuntimeCheckNotStarted(project.to_string()));
        }
    }

    fn set_timer(&self, timer: Timer, at: Duration) {
        let Some(due) = self.origin.checked_add(at) else {
            return;
        };
        let inputs = self.inputs.clone();
        thread::spawn(move || {
            thread::sleep(due.saturating_duration_since(Instant::now()));
            let _ = inputs.send(Input::Timer(timer));
        });
    }
}

impl Edge {
    /// The program as it is now.
    fn status(&self, core: &Core) -> status::Status {
        let mut children: Vec<(&(String, u32), &Live)> = self.live.iter().collect();
        children.sort_by_key(|(_, live)| live.child.0);
        let rfc = |at| rfc3339(at).unwrap_or_default();
        let starting_turn = core.starting_turn().and_then(|id| {
            let live = self.live.values().find(|live| live.child == id)?;
            Some(status::StartingTurn {
                child: id.0,
                since: rfc(live.started),
            })
        });
        let slots = (0..self.pool_size)
            .map(|slot| {
                let busy = self
                    .live
                    .iter()
                    .find(|((_, held), _)| u64::from(*held) == slot)
                    .map(|((project, _), live)| (project, live.child.0))
                    .or_else(|| {
                        let (left, _) = self
                            .leftovers
                            .values()
                            .find(|(left, _)| left.slot == slot)?;
                        Some((&left.project, left.child))
                    });
                status::Slot {
                    slot,
                    state: if busy.is_some() {
                        status::SlotState::Busy
                    } else {
                        status::SlotState::Idle
                    },
                    project: busy.map(|(project, _)| project.clone()),
                    child: busy.map(|(_, child)| child),
                }
            })
            .collect();
        let (applied, replacement) = {
            let read = locked(&self.link_read);
            let replacement = match &self.failed {
                Some((reads, why)) if *reads == read.reads => {
                    Some(status::Replacement::Failed { why: why.clone() })
                }
                _ if self.replacing.is_some() && !self.resuming => {
                    Some(if core.starting_turn().is_some() {
                        status::Replacement::WaitingForTurn
                    } else {
                        status::Replacement::Waiting
                    })
                }
                _ => None,
            };
            let applied = status::Applied {
                build: read.named.to_string_lossy().into_owned(),
                at: rfc(read.at),
            };
            (applied, replacement)
        };
        let applied_build = PathBuf::from(&applied.build);
        status::Status {
            katabatic: status::Katabatic {
                spindrift_version: self.spindrift_version.clone(),
                configuration_revision: self.revision.clone(),
                build: self.build.to_string_lossy().into_owned(),
                applied,
                replacement,
                log_removal: self
                    .log_removal_days
                    .map(|days| status::LogRemoval { days }),
            },
            pool: status::Pool {
                size: self.pool_size,
                slots,
                starting_turn,
            },
            children: children
                .into_iter()
                .filter_map(|((project, slot), live)| {
                    let build = self.builds.get(project)?;
                    Some(status::ChildStatus {
                        child: live.child.0,
                        project: project.clone(),
                        slot: u64::from(*slot),
                        kind: kind_name(&live.kind).into(),
                        issue: live.issue.clone(),
                        started: rfc(live.started),
                        claimed: live.claimed.map(rfc),
                        pin: build.pin.clone(),
                        spindrift_version: build.spindrift_version.clone(),
                        configuration_revision: self.revision.clone(),
                        waiting: core
                            .status(project)
                            .and_then(|s| s.waiting.into_iter().find(|w| w.child == live.child))
                            .map(|w| status::WaitingStatus { reset: w.reset }),
                    })
                })
                .collect(),
            leftovers: {
                let mut left: Vec<_> = self
                    .leftovers
                    .values()
                    .map(|(left, _)| left.clone())
                    .collect();
                left.sort_by_key(|left| (left.slot, left.child));
                left
            },
            projects: self
                .project_names
                .iter()
                .map(|name| {
                    let build = self.builds.get(name);
                    let scheduled = core.status(name);
                    let running = self.live.keys().filter(|(p, _)| p == name).count();
                    status::ProjectStatus {
                        name: name.clone(),
                        enabled: build.is_some(),
                        tracker: build.map(|b| b.tracker.clone()),
                        asleep: scheduled.as_ref().is_some_and(|s| s.asleep),
                        awake_window: build.map(|b| b.awake_window.clone()),
                        weight: scheduled.as_ref().and_then(|s| s.weight).map(|w| w as u64),
                        cap: scheduled.as_ref().and_then(|s| s.cap).map(|c| c as u64),
                        held: self.held_causes(core, name),
                        probe_failed: self.failing.contains(name),
                        probe_interval_seconds: scheduled
                            .as_ref()
                            .and_then(|s| s.probe_interval.map(|i| i.as_secs())),
                        sweep_failing: scheduled.as_ref().is_some_and(|s| s.sweep_failing),
                        last_sweep: self.last_sweeps.get(name).cloned(),
                        backing_off: scheduled.and_then(|s| {
                            s.backing_off.then(|| status::BackingOffStatus {
                                failures: s.failures,
                                next_trial: s
                                    .next_trial
                                    .and_then(|_| self.next_trial_stamps.get(name))
                                    .map(|(_, stamp)| stamp.clone()),
                            })
                        }),
                        pause: self.pauses.get(name).map(|found| match found {
                            pauses::Found::Known(pause) => status::PauseStatus {
                                made: rfc3339(pause.made),
                                origin: Some(pause.origin.clone()),
                                ends: rfc3339(pause.ends).unwrap_or_default(),
                            },
                            pauses::Found::Partial { ends } => status::PauseStatus {
                                made: None,
                                origin: None,
                                ends: rfc3339(*ends).unwrap_or_default(),
                            },
                        }),
                        running: running as u64,
                        older_build_children: self.older_build_children(name, &applied_build),
                        demand: self.demand_readings(name),
                        external_blockers: self.blockers.get(name).cloned().unwrap_or_default(),
                        held_on_route: self.held_on_route.get(name).copied().unwrap_or(0),
                        pin: build.map(|b| b.pin.clone()),
                        spindrift_version: build.map(|b| b.spindrift_version.clone()),
                    }
                })
                .collect(),
        }
    }

    /// The Project's Children, live or leftover, whose record names a build other than
    /// `applied`, by Slot and then id. Both are in the form `main` gives `Record.build`.
    fn older_build_children(&self, name: &str, applied: &Path) -> Vec<status::OlderBuildChild> {
        let live = self
            .live
            .iter()
            .filter(|((project, _), _)| project == name)
            .map(|((_, slot), live)| {
                // Without a record the Child was started by this build.
                let build = live.record.as_ref().map_or(&self.build, |r| &r.build);
                (live.child.0, u64::from(*slot), build)
            });
        let left = self
            .leftovers
            .values()
            .filter(|(left, _)| left.project == name)
            .map(|(left, build)| (left.child, left.slot, build));
        let mut older: Vec<_> = live
            .chain(left)
            .filter(|(_, _, build)| build.as_path() != applied)
            .map(|(child, slot, build)| status::OlderBuildChild {
                child,
                slot,
                build: build.to_string_lossy().into_owned(),
            })
            .collect();
        older.sort_by_key(|older| (older.slot, older.child));
        older
    }

    /// What the Project's latest ask and the counts of its last answer say, per kind; empty
    /// before the first ask.
    fn demand_readings(&self, name: &str) -> BTreeMap<String, status::DemandReading> {
        let Some(&(asked, failed)) = self.asks.get(name) else {
            return BTreeMap::new();
        };
        let counts = self.demand.get(name);
        let reading = |count: Option<u64>| status::DemandReading {
            count,
            asked: rfc3339(asked).unwrap_or_default(),
            failed,
        };
        BTreeMap::from([
            ("recover".into(), reading(counts.map(|c| c.2))),
            ("research".into(), reading(counts.map(|c| c.0))),
            ("work".into(), reading(counts.map(|c| c.1))),
        ])
    }

    /// The causes `name` is Held for, in the core's order. The core says which causes there are;
    /// the edge supplies the credentials detail it reported, if any.
    fn held_causes(&self, core: &Core, name: &str) -> Vec<events::HeldCause> {
        let Some(status) = core.status(name) else {
            return Vec::new();
        };
        status
            .held
            .iter()
            .filter_map(|cause| match cause.as_str() {
                "credentials" => Some(self.held.get(name).cloned().unwrap_or_else(|| {
                    events::HeldCause::Credentials {
                        need: Vec::new(),
                        files: Vec::new(),
                    }
                })),
                FOREIGN_CLAIM_CAUSE => Some(foreign_claim_cause(
                    &status.foreign_claims,
                    status.foreign_claim_hold?,
                )),
                BOX_CAUSE => Some(events::HeldCause::Box),
                RUNTIME_CAUSE => Some(events::HeldCause::Runtime {
                    reason: launcher_text(status.runtime_hold.as_deref()?),
                }),
                MODEL_ACCOUNT_CAUSE => Some(events::HeldCause::ModelAccount),
                _ => None,
            })
            .collect()
    }

    /// Stamps each `next_trial` once, when it appears or changes, and drops the stamp of a
    /// Project that has none.
    fn refresh_next_trial_stamps(&mut self, core: &Core) {
        let at = self.origin.elapsed();
        let now = SystemTime::now();
        let mut old = std::mem::take(&mut self.next_trial_stamps);
        for name in &self.project_names {
            let Some(due) = core.status(name).and_then(|s| s.next_trial) else {
                continue;
            };
            let stamp = match old.remove(name) {
                Some((stamped, stamp)) if stamped == due => stamp,
                _ => rfc3339(on_wall_clock(due, at, now)).unwrap_or_default(),
            };
            self.next_trial_stamps.insert(name.clone(), (due, stamp));
        }
    }

    /// Replaces the status file if what it shows has changed; a failure is reported and the
    /// program goes on, as for the Events.
    fn write_status(&mut self, core: &Core) {
        self.refresh_next_trial_stamps(core);
        let status = self.status(core);
        if self.last_status.as_ref() == Some(&status) {
            return;
        }
        match status::write(&self.state_root, SystemTime::now(), &status) {
            Ok(()) => {
                self.status_unwritable = false;
                self.last_status = Some(status);
            }
            Err(e) => {
                if !self.status_unwritable {
                    eprintln!("katabatic: cannot write the status file: {e}");
                }
                self.status_unwritable = true;
            }
        }
    }

    /// Queues `event` as of now for the writer thread.
    fn emit(&mut self, event: &events::Event) {
        self.writer.send(SystemTime::now(), event.clone());
    }

    fn write_record(&mut self, record: &Record) {
        if let Some(event) = hold_event(record) {
            self.emit(&event);
            return;
        }
        match record {
            Record::ChildStarted {
                child,
                project,
                kind: k,
                slot,
            } => {
                // `live` holds the Child, as `credentials_read` writes this only once it is live;
                // unless the launcher could not be started: then nothing started.
                let Ok(slot) = u32::try_from(*slot) else {
                    return;
                };
                let Some((child_log, child_id)) =
                    self.live.get(&(project.clone(), slot)).and_then(|live| {
                        let log = live.stop.child_log()?.to_string_lossy().into_owned();
                        Some((log, live.child_id.clone()))
                    })
                else {
                    return;
                };
                let Some(build) = self.builds.get(project) else {
                    return;
                };
                let event = events::Event::ChildStarted {
                    project: project.clone(),
                    slot,
                    child: child.0,
                    child_id,
                    kind: kind_name(k).into(),
                    child_log,
                    pin: build.pin.clone(),
                    spindrift_version: build.spindrift_version.clone(),
                    configuration_revision: self.revision.clone(),
                    model_account: build.model_acct.clone(),
                };
                self.emit(&event);
            }
            Record::TurnExpired { child } => {
                let Some(((project, slot), live)) =
                    self.live.iter().find(|(_, live)| live.child == *child)
                else {
                    return;
                };
                let event = events::Event::TurnExpired {
                    project: project.clone(),
                    slot: *slot,
                    child: child.0,
                    child_id: live.child_id.clone(),
                };
                self.emit(&event);
            }
            Record::PoolResized { from, to } => {
                self.emit(&events::Event::PoolResized {
                    from: u64::try_from(*from).unwrap_or(u64::MAX),
                    to: u64::try_from(*to).unwrap_or(u64::MAX),
                });
            }
            // Reported through `hold_event` above.
            Record::ForeignClaimHeld { .. }
            | Record::ForeignClaimsChanged { .. }
            | Record::ForeignClaimEnded { .. }
            | Record::BoxBuilt { .. }
            | Record::BoxHeld { .. }
            | Record::BoxHoldEnded { .. }
            | Record::RuntimeHeld { .. }
            | Record::RuntimeHoldEnded { .. }
            | Record::ClaimsMatched { .. } => {}
            Record::ModelAccountLimited { acct } => {
                self.emit(&events::Event::ModelAccountLimited { acct: acct.clone() });
            }
            Record::ProjectAsleep { project } => self.emit(&events::Event::ProjectAsleep {
                project: project.clone(),
            }),
            Record::ProjectAwake { project } => self.emit(&events::Event::ProjectAwake {
                project: project.clone(),
            }),
            Record::RequestAccepted { request } => self.emit(&events::Event::RequestAccepted {
                request: request.id.clone(),
                kind: request.kind,
                target: request.target.clone(),
                origin: request.origin.clone(),
            }),
            Record::TrialBroughtForward { project, request } => {
                self.emit(&events::Event::TrialBroughtForward {
                    project: project.clone(),
                    request: request.clone(),
                })
            }
            Record::RequestRefused { request, reason } => {
                self.emit(&events::Event::RequestRefused {
                    request: request.id.clone(),
                    kind: Some(request.kind),
                    target: Some(request.target.clone()),
                    origin: Some(request.origin.clone()),
                    reason: *reason,
                });
            }
            Record::ModelAccountReleased { acct } => {
                self.emit(&events::Event::ModelAccountReleased { acct: acct.clone() });
            }
            Record::BackingOff { project } => self.emit(&events::Event::BackingOff {
                project: project.clone(),
            }),
            Record::BackingOffEnded { project } => self.emit(&events::Event::BackingOffEnded {
                project: project.clone(),
            }),
            Record::RecoverOutcome {
                project,
                issue,
                outcome,
            } => self.emit(&events::Event::RecoverOutcome {
                project: project.clone(),
                issue: issue.clone(),
                outcome: core_recover_name(*outcome).into(),
            }),
        }
    }
}

fn leftover_event(step: Leftover, record: &child_record::Record) -> events::Event {
    let (project, slot, child, child_id, child_log, issue) = (
        record.project.clone(),
        record.slot,
        record.id,
        record.child_id.clone(),
        record.log.to_string_lossy().into_owned(),
        record.issue.clone(),
    );
    match step {
        Leftover::Gone => events::Event::LeftoverChildGone {
            project,
            slot,
            child,
            child_id,
            child_log,
            issue,
        },
        Leftover::Asked => events::Event::LeftoverChildAskedToStop {
            project,
            slot,
            child,
            child_id,
            child_log,
            issue,
        },
        Leftover::Ended => events::Event::LeftoverChildEnded {
            project,
            slot,
            child,
            child_id,
            child_log,
            issue,
        },
    }
}

/// The core's view of the Children left running past the abort wait, in id order. Ids and Slots
/// are the core's own: record ids restart at 1 in every Katabatic, so two leftovers can share
/// one, and a Slot is kept only when no other leftover holds it. A Slot taken twice is given one
/// past every record's, so the core's Slots stay unique and none lands in a free one.
fn handed(survivors: &[(PathBuf, child_record::Record)]) -> Vec<Handed> {
    let mut taken = HashSet::new();
    let mut spare = survivors
        .iter()
        .map(|(_, r)| r.slot as usize + 1)
        .max()
        .unwrap_or(0);
    survivors
        .iter()
        .enumerate()
        .map(|(i, (_, record))| {
            let mut slot = record.slot as usize;
            if !taken.insert(slot) {
                slot = spare;
                spare += 1;
                taken.insert(slot);
            }
            Handed {
                child: ChildId(i as u64),
                project: record.project.clone(),
                kind: kind_from_name(&record.kind),
                slot,
                claimed: record.claimed,
                issue: record.issue.clone(),
                // A leftover is only asked to stop, never supervised, so no `WaitEnded` would follow.
                waiting: false,
                acct: record.model_acct.clone(),
            }
        })
        .collect()
}

/// Looks at a leftover Child's launcher every `interval` and sends `Input::LeftoverEnded` once,
/// when it is gone. The Child is not this process's own, so only its absence can be seen.
fn watch_a_leftover(
    child: ChildId,
    file: PathBuf,
    record: child_record::Record,
    interval: Duration,
    inputs: &Sender<Input>,
) {
    let inputs = inputs.clone();
    thread::spawn(move || {
        while record.is_alive() {
            thread::sleep(interval);
        }
        let _ = inputs.send(Input::LeftoverEnded {
            child,
            file,
            record,
        });
    });
}

fn kind_name(kind: &Kind) -> &'static str {
    match kind {
        Kind::Recover => "recover",
        Kind::Research => "research",
        Kind::Work => "work",
    }
}

fn launch_kind(kind: Kind) -> child::Kind {
    match kind {
        Kind::Recover => child::Kind::Recover,
        Kind::Research => child::Kind::Research,
        Kind::Work => child::Kind::Work,
    }
}

fn kind_from_name(name: &str) -> Kind {
    // A kind this build does not know holds its Slot all the same.
    match name {
        "recover" => Kind::Recover,
        "research" => Kind::Research,
        _ => Kind::Work,
    }
}

fn claimed_issues(claims: &[ForeignClaim]) -> Vec<events::ClaimedIssue> {
    claims
        .iter()
        .map(|c| events::ClaimedIssue {
            kind: kind_name(&c.kind).into(),
            issue: c.issue.clone(),
        })
        .collect()
}

fn foreign_claim_cause(claims: &[ForeignClaim], history: ForeignClaimHistory) -> events::HeldCause {
    let (history, stamped_at) = match history {
        ForeignClaimHistory::AlreadyInProgress => ("already-in-progress", None),
        ForeignClaimHistory::Other { stamped_at_unix } => (
            "not-katabatic",
            stamped_at_unix.and_then(|at| rfc3339(UNIX_EPOCH + Duration::from_secs(at))),
        ),
    };
    events::HeldCause::ForeignClaim {
        issues: claimed_issues(claims),
        history: history.into(),
        stamped_at,
    }
}

/// The event a Hold record, foreign claim, Box or Runtime, is reported as; `None` for any other.
fn hold_event(record: &Record) -> Option<events::Event> {
    Some(match record {
        Record::ForeignClaimHeld {
            project,
            claims,
            history,
        } => events::Event::Held {
            project: project.clone(),
            cause: foreign_claim_cause(claims, *history),
        },
        Record::ForeignClaimsChanged { project, claims } => events::Event::ForeignClaimsChanged {
            project: project.clone(),
            issues: claimed_issues(claims),
        },
        Record::ForeignClaimEnded { project, claims } => events::Event::HoldEnded {
            project: project.clone(),
            cause: events::HoldEndedCause::ForeignClaim {
                issues: claimed_issues(claims),
            },
        },
        Record::BoxBuilt {
            project,
            result,
            output,
            seconds,
        } => events::Event::BoxBuilt {
            project: project.clone(),
            result: match result {
                BoxResult::Passed => "passed",
                BoxResult::Failed => "failed",
                BoxResult::TimedOut => "timed-out",
            }
            .into(),
            output: output.clone(),
            seconds: *seconds,
        },
        Record::BoxHeld { project } => events::Event::Held {
            project: project.clone(),
            cause: events::HeldCause::Box,
        },
        Record::RuntimeHeld { project, reason } => events::Event::Held {
            project: project.clone(),
            cause: events::HeldCause::Runtime {
                reason: launcher_text(reason),
            },
        },
        Record::RuntimeHoldEnded { project, reason } => events::Event::HoldEnded {
            project: project.clone(),
            cause: events::HoldEndedCause::Runtime {
                reason: launcher_text(reason),
            },
        },
        Record::BoxHoldEnded { project, output } => events::Event::HoldEnded {
            project: project.clone(),
            cause: events::HoldEndedCause::Box {
                output: output.clone(),
            },
        },
        _ => return None,
    })
}

/// A path as the Events name it: absolute, so it still leads somewhere from any directory.
fn absolute_text(path: &Path) -> String {
    std::path::absolute(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

/// Replaces this process with `command`, returning only the failure to. `exec` puts SIGPIPE back
/// to its default before it tries, even when it then fails, and the program carries on after a
/// failed one: a write to a closed pipe must stay an error, not end the process.
fn exec_or_carry_on(command: &mut std::process::Command) -> io::Error {
    let failure = command.exec();
    // SAFETY: `signal` with SIG_IGN installs no handler code.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
    failure
}

/// `reset` on the core's clock, where `at` is `now`; `None` once it has passed, as a past reset
/// is no wait at all.
fn on_core_clock(reset: SystemTime, at: Duration, now: SystemTime) -> Option<Duration> {
    reset
        .duration_since(now)
        .ok()
        .and_then(|ahead| at.checked_add(ahead))
}

/// `due` on the wall clock, where `at` on the core's clock is `now`; behind `now` when `due` has
/// passed.
fn on_wall_clock(due: Duration, at: Duration, now: SystemTime) -> SystemTime {
    match due.checked_sub(at) {
        Some(ahead) => now + ahead,
        None => now - (at - due),
    }
}

fn probe_failed_event(project: &str, cause: &Cause, output: Option<&Path>) -> events::Event {
    let (cause, code, signal, class, message, time_limit_seconds) = match cause {
        Cause::Exited {
            code,
            signal,
            error,
        } => (
            "exited",
            *code,
            *signal,
            error.as_ref().map(|e| launcher_text(&e.class)),
            error.as_ref().map(|e| launcher_text(&e.message)),
            None,
        ),
        Cause::TimedOut { time_limit } => (
            "timed-out",
            None,
            None,
            None,
            None,
            Some(time_limit.as_secs()),
        ),
        Cause::Undecodable => ("undecodable", None, None, None, None, None),
        Cause::Held { .. } => unreachable!("a Hold is taken before a failed probe is reported"),
    };
    events::Event::ProbeFailed {
        project: project.into(),
        cause: cause.into(),
        code,
        signal,
        class,
        message,
        time_limit_seconds,
        output: output.map(absolute_text),
    }
}

fn sweep_failed_event(project: &str, output: Option<&Path>) -> events::Event {
    events::Event::SweepFailed {
        project: project.into(),
        output: output.map(absolute_text),
    }
}

fn probe_rate_limited_event(
    project: &str,
    reset: Option<SystemTime>,
    output: &Path,
) -> events::Event {
    events::Event::ProbeRateLimited {
        project: project.into(),
        reset: reset.and_then(rfc3339),
        output: absolute_text(output),
    }
}

/// Names, paths and line numbers only; a credential value never reaches it.
fn credentials_cause(
    missing: &[Vec<String>],
    files: &[(PathBuf, FileProblem)],
) -> events::HeldCause {
    let files = files
        .iter()
        .map(|(path, problem)| {
            let (problem, line) = match problem {
                FileProblem::Absent => ("absent", None),
                FileProblem::Unreadable => ("unreadable", None),
                FileProblem::ReadableByOther => ("readable-by-other", None),
                FileProblem::Malformed { line } => ("malformed", u64::try_from(*line).ok()),
                FileProblem::CommandFailed { line } => {
                    ("command-failed", u64::try_from(*line).ok())
                }
                FileProblem::CommandEmpty { line } => ("command-empty", u64::try_from(*line).ok()),
                FileProblem::CommandTimedOut { line } => {
                    ("command-timed-out", u64::try_from(*line).ok())
                }
            };
            events::CredentialFile {
                path: absolute_text(path),
                problem: problem.into(),
                line,
            }
        })
        .collect();
    events::HeldCause::Credentials {
        need: missing.to_vec(),
        files,
    }
}

fn end_event(child: u64, child_id: Option<String>, end: &child::End) -> events::Event {
    let (exit, code, signal, reason, time_limit_seconds) = match end.exit {
        child::Exit::Exited { code, signal } => (
            "exited",
            code,
            signal,
            end.reason.map(|r| reason_name(r).to_string()),
            None,
        ),
        child::Exit::TimedOut { time_limit } => {
            ("timed-out", None, None, None, Some(time_limit.as_secs()))
        }
    };
    let settle = end.settle.as_ref();
    events::Event::ChildEnded {
        project: end.project.clone(),
        slot: end.slot,
        child,
        child_id,
        issue: end.issue.clone(),
        exit: exit.into(),
        code,
        signal,
        reason,
        time_limit_seconds,
        outcome: settle
            .and_then(|s| s.outcome)
            .map(|o| outcome_name(o).into()),
        recover: settle
            .and_then(|s| s.recover)
            .map(|r| core_recover_name(core_recover(r)).into()),
        note: settle.and_then(|s| s.note).map(|n| note_name(n).into()),
        why: settle.and_then(|s| s.why.as_deref()).map(launcher_text),
        settle_reason: settle
            .and_then(|s| s.settle_reason.as_deref())
            .map(launcher_text),
        pr_url: end.pr_url.clone(),
        child_log: end.child_log.to_string_lossy().into_owned(),
        pass_logs: end
            .pass_logs
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
        stopped_on_request: end.stopped_on_request,
    }
}

fn reason_name(reason: child::Reason) -> &'static str {
    match reason {
        child::Reason::NothingToDo => "nothing-to-do",
        child::Reason::NoneDispatchable => "none-dispatchable",
        child::Reason::BoxAbsent => "box-absent",
        child::Reason::ConfigInvalid => "config-invalid",
        child::Reason::StoppedOnRequest => "stopped-on-request",
        child::Reason::NothingClaimed => "nothing-claimed",
        child::Reason::Failed => "failed",
    }
}

fn recover_settled(child: ChildId, end: &child::End, at: Duration) -> Option<Event> {
    // Any kind's settle is sent; the core's own kind decides whether it is a recover.
    let outcome = end.settle.as_ref()?.recover?;
    Some(Event::RecoverSettled {
        child,
        issue: end.issue.clone()?,
        outcome: core_recover(outcome),
        at,
    })
}

/// What a Child's end tells the core about its Project's failure count. `None` for a Child that
/// found nothing: the core's found-nothing rule decides whether that counts.
fn ending(end: &child::End) -> Option<schedule::Ending> {
    use schedule::Ending;
    let Some(settle) = end.settle.as_ref() else {
        return match end.reason {
            _ if end.stopped_on_request => Some(Ending::Excused),
            Some(child::Reason::StoppedOnRequest | child::Reason::BoxAbsent) => {
                Some(Ending::Excused)
            }
            Some(child::Reason::NothingToDo | child::Reason::NoneDispatchable) => None,
            // A clean exit with no claim: the claim was lost or already in flight.
            _ if end.claim.is_none()
                && matches!(end.exit, child::Exit::Exited { code: Some(0), .. }) =>
            {
                Some(Ending::Excused)
            }
            _ => Some(Ending::Failed),
        };
    };
    Some(if settle.outcome == Some(Outcome::Complete) {
        Ending::Complete
    } else if end.stopped_on_request {
        Ending::Excused
    } else if settle.note.is_some() {
        Ending::SettledSpent
    } else {
        Ending::SettledFailing
    })
}

fn core_recover(recover: RecoverOutcome) -> schedule::RecoverOutcome {
    match recover {
        RecoverOutcome::Landed => schedule::RecoverOutcome::Landed,
        RecoverOutcome::Released => schedule::RecoverOutcome::Released,
        RecoverOutcome::Parked => schedule::RecoverOutcome::Parked,
    }
}

fn core_recover_name(recover: schedule::RecoverOutcome) -> &'static str {
    match recover {
        schedule::RecoverOutcome::Landed => "landed",
        schedule::RecoverOutcome::Released => "released",
        schedule::RecoverOutcome::Parked => "parked",
    }
}

fn outcome_name(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Complete => "complete",
        Outcome::Failed => "failed",
        Outcome::Ambiguous => "ambiguous",
        Outcome::Recoverable => "recoverable",
    }
}

fn note_name(note: NoteClass) -> &'static str {
    match note {
        NoteClass::BudgetExhausted => "budget-exhausted",
        NoteClass::LimitGiveUp => "limit-give-up",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live(child: u64, child_id: Option<&str>) -> Live {
        Live {
            child: ChildId(child),
            child_id: child_id.map(String::from),
            stop: Stop::default(),
            kind: Kind::Work,
            issue: None,
            started: SystemTime::UNIX_EPOCH,
            claimed: None,
            wait_reset: None,
            record: None,
        }
    }

    #[test]
    fn an_abort_target_names_the_live_child_holding_that_durable_id() {
        let children = HashMap::from([
            (("api".to_string(), 0), live(1, Some("aaa"))),
            (("api".to_string(), 1), live(2, Some("bbb"))),
            (("web".to_string(), 0), live(3, None)),
        ]);

        assert_eq!(aborted_child(&children, "bbb"), Some(ChildId(2)));
        assert_eq!(aborted_child(&children, "ccc"), None);
    }

    fn failed_runtime_check(rows: Vec<runtime_check::FailingRow>) -> RuntimeChecked {
        RuntimeChecked {
            project: "api".into(),
            output: PathBuf::from("/var/log/api/runtime-check.log"),
            result: runtime_check::Outcome::Failed { rows },
        }
    }

    fn runtime_check_reason(checked: RuntimeChecked) -> String {
        match Edge::runtime_checked(checked, Duration::ZERO) {
            Event::RuntimeChecked {
                result: RuntimeCheckResult::Failed { reason },
                ..
            } => reason,
            _ => panic!("expected a failed Runtime check"),
        }
    }

    #[test]
    fn a_failing_row_with_no_output_gives_its_remedy_alone() {
        let row = runtime_check::FailingRow {
            name: "cgroup".into(),
            output: String::new(),
            remedy: "enable delegation".into(),
        };

        let reason = runtime_check_reason(failed_runtime_check(vec![row]));

        assert_eq!(reason, "enable delegation");
    }

    #[test]
    fn a_failed_runtime_check_with_no_failing_row_names_its_output_file() {
        let reason = runtime_check_reason(failed_runtime_check(vec![]));

        assert_eq!(
            reason,
            "the check failed with no failing row; its output is in /var/log/api/runtime-check.log"
        );
    }

    #[test]
    fn a_stop_signal_is_unheard_until_the_edge_has_heard_it() {
        let heard = STOPS_SIGNALLED.load(Ordering::Acquire);
        assert!(!stop_unheard(heard));

        on_stop_signal(libc::SIGTERM);

        assert!(stop_unheard(heard));
        assert!(!stop_unheard(heard + 1));
    }

    #[test]
    fn a_failed_exec_leaves_sigpipe_ignored() {
        // SAFETY: the zeroed `sigaction` is only written by the call that reads it.
        let disposition = || unsafe {
            let mut old: libc::sigaction = std::mem::zeroed();
            assert_eq!(
                libc::sigaction(libc::SIGPIPE, std::ptr::null(), &mut old),
                0
            );
            old.sa_sigaction
        };
        assert_eq!(disposition(), libc::SIG_IGN);

        let failure = exec_or_carry_on(&mut std::process::Command::new("/nonexistent/katabatic"));

        assert_eq!(failure.kind(), io::ErrorKind::NotFound);
        assert_eq!(disposition(), libc::SIG_IGN);
    }

    #[test]
    fn a_move_while_a_wait_is_on_but_not_given_up_retargets_it() {
        assert_eq!(link_move(false, true, false, false), LinkMove::Retarget);
    }

    #[test]
    fn a_move_to_another_build_while_resuming_begins_a_new_wait() {
        assert_eq!(link_move(false, true, true, false), LinkMove::Begin);
    }

    #[test]
    fn a_move_to_another_build_with_no_wait_begins_one() {
        assert_eq!(link_move(false, false, false, false), LinkMove::Begin);
    }

    #[test]
    fn a_move_back_to_the_running_build_cancels_a_wait_and_otherwise_does_nothing() {
        assert_eq!(link_move(false, true, false, true), LinkMove::Cancel);
        assert_eq!(link_move(false, true, true, true), LinkMove::Cancel);
        assert_eq!(link_move(false, false, false, true), LinkMove::Nothing);
    }

    #[test]
    fn a_move_while_stopping_is_ignored() {
        for replacing in [false, true] {
            for resuming in [false, true] {
                for to_running in [false, true] {
                    assert_eq!(
                        link_move(true, replacing, resuming, to_running),
                        LinkMove::Ignore
                    );
                }
            }
        }
    }

    #[test]
    fn a_stop_writes_a_cancel_only_for_a_wait_not_already_given_up() {
        assert!(stop_cancels_wait(true, false));
        assert!(!stop_cancels_wait(true, true));
        assert!(!stop_cancels_wait(false, false));
        assert!(!stop_cancels_wait(false, true));
    }

    #[test]
    fn a_reset_ahead_is_the_same_distance_ahead_on_the_core_clock() {
        let now = UNIX_EPOCH + Duration::from_secs(1_000);
        let at = Duration::from_secs(7);
        assert_eq!(
            on_core_clock(now + Duration::from_secs(30), at, now),
            Some(Duration::from_secs(37))
        );
    }

    #[test]
    fn a_reset_that_has_passed_is_no_time_on_the_core_clock() {
        let now = UNIX_EPOCH + Duration::from_secs(1_000);
        assert_eq!(
            on_core_clock(now - Duration::from_secs(1), Duration::from_secs(7), now),
            None
        );
    }

    #[test]
    fn a_due_moment_ahead_is_the_same_distance_ahead_on_the_wall_clock() {
        let now = UNIX_EPOCH + Duration::from_secs(1_000);
        assert_eq!(
            on_wall_clock(Duration::from_secs(37), Duration::from_secs(7), now),
            now + Duration::from_secs(30)
        );
    }

    #[test]
    fn a_due_moment_that_has_passed_is_the_same_distance_behind_on_the_wall_clock() {
        let now = UNIX_EPOCH + Duration::from_secs(1_000);
        assert_eq!(
            on_wall_clock(Duration::from_secs(5), Duration::from_secs(7), now),
            now - Duration::from_secs(2)
        );
    }

    fn owner(name: &str, scope: &str) -> Owner {
        owner_on(name, scope, "")
    }

    fn owner_on(name: &str, scope: &str, route: &str) -> Owner {
        Owner {
            name: name.into(),
            tracker: "github".into(),
            scope: scope.into(),
            route: route.into(),
        }
    }

    #[test]
    fn a_project_with_a_narrower_route_is_never_named() {
        let owners = [
            owner_on("a", "example/shared", "label=a"),
            owner_on("b", "example/shared", "label=b"),
        ];
        assert_eq!(owning_project(&owners, "a", "12"), None);
    }

    #[test]
    fn a_same_repo_short_reference_is_the_holders_own_scope() {
        let owners = [
            owner_on("api", "example/app", "label=api"),
            owner("all", "example/app"),
        ];
        assert_eq!(owning_project(&owners, "api", "#9"), Some("all".into()));
        assert_eq!(owning_project(&owners, "api", "#"), None);
        assert_eq!(owning_project(&owners, "api", "#x"), None);
    }

    #[test]
    fn a_jira_key_is_owned_by_the_one_other_project_on_its_key_prefix() {
        let jira = |name: &str, scope: &str, route: &str| Owner {
            name: name.into(),
            tracker: "jira".into(),
            scope: scope.into(),
            route: route.into(),
        };
        let owners = [
            jira("billing", "ENG", "component=billing"),
            jira("eng", "ENG", ""),
            jira("ops", "OPS", ""),
        ];
        assert_eq!(
            owning_project(&owners, "billing", "OPS-5"),
            Some("ops".into())
        );
        assert_eq!(
            owning_project(&owners, "billing", "ENG-12"),
            Some("eng".into())
        );
        assert_eq!(owning_project(&owners, "billing", "OPS-"), None);
        assert_eq!(owning_project(&owners, "billing", "-5"), None);
        assert_eq!(owning_project(&owners, "billing", "OPS-x"), None);
    }

    #[test]
    fn an_unrecognised_reference_names_no_project() {
        let owners = [
            owner_on("a", "example/app", "label=a"),
            owner("b", "example/app"),
        ];
        assert_eq!(owning_project(&owners, "a", "9"), Some("b".into()));
        assert_eq!(owning_project(&owners, "a", "ENG"), None);
        assert_eq!(owning_project(&owners, "a", "foo#9"), None);
        assert_eq!(owning_project(&owners, "a", "example/app#x"), None);
    }

    #[test]
    fn a_same_tracker_blocker_is_owned_by_the_one_other_project_sharing_the_scope() {
        let owners = [
            owner("a", "example/shared"),
            owner("b", "example/shared"),
            owner("c", "example/elsewhere"),
        ];
        assert_eq!(owning_project(&owners, "a", "12"), Some("b".into()));
    }

    #[test]
    fn a_blocker_two_other_projects_could_own_names_neither() {
        let owners = [
            owner("a", "example/shared"),
            owner("b", "example/shared"),
            owner("c", "example/shared"),
        ];
        assert_eq!(owning_project(&owners, "a", "12"), None);
        let owners = [
            owner("a", "example/a"),
            owner("b", "example/b"),
            owner("c", "example/b"),
        ];
        assert_eq!(owning_project(&owners, "a", "example/b#4"), None);
    }

    #[test]
    fn a_reference_into_the_holders_own_scope_names_no_project() {
        let owners = [owner("a", "example/a"), owner("b", "example/b")];
        assert_eq!(owning_project(&owners, "a", "example/a#9"), None);
    }

    #[test]
    fn a_whole_scope_project_in_another_scope_is_named() {
        let owners = [
            owner_on("a", "example/a", "label=a"),
            owner("b", "example/b"),
        ];
        assert_eq!(
            owning_project(&owners, "a", "example/b#4"),
            Some("b".into())
        );
    }

    #[test]
    fn a_scope_in_another_letter_case_is_the_same_scope() {
        let owners = [
            owner_on("a", "example/a", "label=a"),
            owner("b", "example/b"),
        ];
        assert_eq!(
            owning_project(&owners, "a", "Example/B#4"),
            Some("b".into())
        );
    }

    #[test]
    fn a_blocker_on_another_host_is_owned_by_no_project() {
        let owners = [owner("a", "example/a"), owner("b", "example/b")];
        assert_eq!(
            owning_project(&owners, "a", "https://git.example/example/b#4"),
            None
        );
    }

    fn held(issue: &str, blocker: &str) -> Held {
        Held {
            issue: issue.into(),
            blocker: blocker.into(),
            state: BlockerState::Open,
            error: None,
        }
    }

    #[test]
    fn a_blocker_and_an_issue_from_the_launcher_are_escaped_and_clipped() {
        let long = "x".repeat(10_000);
        let blocked = blocked_issues(&[], "demo", vec![held(&long, "other/repo#5\u{202e}")]);
        assert_eq!(blocked[0].blocker, r"other/repo#5\u{202e}");
        assert!(blocked[0].issue.len() < long.len());
    }

    #[test]
    fn the_held_list_is_in_issue_order_whatever_order_the_probe_gave() {
        let forward = blocked_issues(&[], "demo", vec![held("7", "o/r#5"), held("8", "o/r#6")]);
        let reversed = blocked_issues(&[], "demo", vec![held("8", "o/r#6"), held("7", "o/r#5")]);
        assert_eq!(forward, reversed);
    }

    fn json_of(event: &events::Event) -> String {
        serde_json::to_string(event).unwrap()
    }

    fn held_with(history: ForeignClaimHistory) -> Option<events::Event> {
        hold_event(&Record::ForeignClaimHeld {
            project: "demo".into(),
            claims: vec![ForeignClaim {
                issue: "8".into(),
                kind: Kind::Work,
            }],
            history,
        })
    }

    #[test]
    fn a_hold_with_another_history_and_no_stamp_has_no_stamp_time() {
        assert_eq!(
            json_of(
                &held_with(ForeignClaimHistory::Other {
                    stamped_at_unix: None
                })
                .unwrap()
            ),
            r#"{"event":"held","project":"demo","cause":"foreign-claim","issues":[{"kind":"work","issue":"8"}],"history":"not-katabatic"}"#
        );
    }

    #[test]
    fn a_hold_with_another_history_gives_the_stamp_time_when_there_is_one() {
        assert_eq!(
            json_of(
                &held_with(ForeignClaimHistory::Other {
                    stamped_at_unix: Some(1_700_000_000)
                })
                .unwrap()
            ),
            r#"{"event":"held","project":"demo","cause":"foreign-claim","issues":[{"kind":"work","issue":"8"}],"history":"not-katabatic","stampedAt":"2023-11-14T22:13:20Z"}"#
        );
    }

    #[test]
    fn a_hold_begun_in_a_fresh_state_directory_says_it_was_already_in_progress() {
        assert_eq!(
            json_of(&held_with(ForeignClaimHistory::AlreadyInProgress).unwrap()),
            r#"{"event":"held","project":"demo","cause":"foreign-claim","issues":[{"kind":"work","issue":"8"}],"history":"already-in-progress"}"#
        );
    }

    #[test]
    fn a_foreign_claim_change_and_end_name_every_issue_with_its_kind() {
        let claims = vec![
            ForeignClaim {
                issue: "7".into(),
                kind: Kind::Research,
            },
            ForeignClaim {
                issue: "9".into(),
                kind: Kind::Work,
            },
        ];
        let changed = Record::ForeignClaimsChanged {
            project: "demo".into(),
            claims: claims.clone(),
        };
        let ended = Record::ForeignClaimEnded {
            project: "demo".into(),
            claims,
        };
        assert_eq!(
            json_of(&hold_event(&changed).unwrap()),
            r#"{"event":"foreign-claims-changed","project":"demo","issues":[{"kind":"research","issue":"7"},{"kind":"work","issue":"9"}]}"#
        );
        assert_eq!(
            json_of(&hold_event(&ended).unwrap()),
            r#"{"event":"hold-ended","project":"demo","cause":"foreign-claim","issues":[{"kind":"research","issue":"7"},{"kind":"work","issue":"9"}]}"#
        );
        assert_eq!(hold_event(&Record::TurnExpired { child: ChildId(1) }), None);
    }

    #[test]
    fn a_credential_hold_names_rules_files_and_a_line_number_only() {
        let event = events::Event::Held {
            project: "demo".into(),
            cause: credentials_cause(
                &[vec!["A".into(), "B".into()], vec!["C".into()]],
                &[
                    (
                        PathBuf::from("/s/secrets"),
                        FileProblem::Malformed { line: 2 },
                    ),
                    (PathBuf::from("/s/other"), FileProblem::Absent),
                ],
            ),
        };
        assert_eq!(
            json_of(&event),
            r#"{"event":"held","project":"demo","cause":"credentials","need":[["A","B"],["C"]],"files":[{"path":"/s/secrets","problem":"malformed","line":2},{"path":"/s/other","problem":"absent"}]}"#
        );
    }

    #[test]
    fn a_probe_that_timed_out_names_its_time_limit() {
        let event = probe_failed_event(
            "demo",
            &Cause::TimedOut {
                time_limit: Duration::from_secs(90),
            },
            None,
        );
        assert_eq!(
            json_of(&event),
            r#"{"event":"probe-failed","project":"demo","cause":"timed-out","timeLimitSeconds":90}"#
        );
    }

    #[test]
    fn a_probe_with_an_undecodable_answer_names_no_code_or_limit() {
        assert_eq!(
            json_of(&probe_failed_event("demo", &Cause::Undecodable, None)),
            r#"{"event":"probe-failed","project":"demo","cause":"undecodable"}"#
        );
    }

    #[test]
    fn a_probe_killed_by_a_signal_names_the_signal_and_the_output() {
        let event = probe_failed_event(
            "demo",
            &Cause::Exited {
                code: None,
                signal: Some(9),
                error: None,
            },
            Some(Path::new("/state/demo/probe.log")),
        );
        assert_eq!(
            json_of(&event),
            r#"{"event":"probe-failed","project":"demo","cause":"exited","signal":9,"output":"/state/demo/probe.log"}"#
        );
    }

    #[test]
    fn a_failed_sweep_names_the_project_and_the_kept_output() {
        assert_eq!(
            json_of(&sweep_failed_event(
                "demo",
                Some(Path::new("/state/demo/katabatic-late-merge-sweep-1-0.log"))
            )),
            r#"{"event":"sweep-failed","project":"demo","output":"/state/demo/katabatic-late-merge-sweep-1-0.log"}"#
        );
    }

    #[test]
    fn a_rate_limit_without_a_reset_names_only_the_output() {
        let event = probe_rate_limited_event("demo", None, Path::new("/state/demo/probe.log"));
        assert_eq!(
            json_of(&event),
            r#"{"event":"probe-rate-limited","project":"demo","output":"/state/demo/probe.log"}"#
        );
    }

    #[test]
    fn a_rate_limit_with_a_reset_names_it_before_the_output() {
        let reset = UNIX_EPOCH + Duration::from_secs(1_782_036_000);
        let event =
            probe_rate_limited_event("demo", Some(reset), Path::new("/state/demo/probe.log"));
        assert_eq!(
            json_of(&event),
            r#"{"event":"probe-rate-limited","project":"demo","reset":"2026-06-21T10:00:00Z","output":"/state/demo/probe.log"}"#
        );
    }

    fn an_end(exit: child::Exit) -> child::End {
        child::End {
            project: "demo".into(),
            slot: 0,
            kind: child::Kind::Work,
            issue: None,
            start: UNIX_EPOCH,
            claim: None,
            exit,
            reason: None,
            stopped_on_request: false,
            record_id: None,
            pr_url: None,
            child_log: PathBuf::from("/state/demo/child.log"),
            pass_logs: Vec::new(),
            settle: None,
        }
    }

    fn settled(outcome: Option<Outcome>, note: Option<NoteClass>) -> child::Settle {
        child::Settle {
            outcome,
            note,
            why: None,
            recover: None,
            settle_reason: None,
        }
    }

    fn exited(code: i32) -> child::Exit {
        child::Exit::Exited {
            code: Some(code),
            signal: None,
        }
    }

    #[test]
    fn a_child_whose_settle_is_complete_ends_complete() {
        let mut end = an_end(exited(0));
        end.settle = Some(settled(Some(Outcome::Complete), None));
        assert_eq!(ending(&end), Some(schedule::Ending::Complete));
    }

    #[test]
    fn a_settled_failure_is_a_settled_failing_ending() {
        let mut end = an_end(exited(1));
        end.settle = Some(settled(Some(Outcome::Failed), None));
        assert_eq!(ending(&end), Some(schedule::Ending::SettledFailing));
    }

    #[test]
    fn a_settle_with_a_note_class_is_a_settled_spent_ending() {
        let mut end = an_end(exited(1));
        end.settle = Some(settled(
            Some(Outcome::Failed),
            Some(NoteClass::BudgetExhausted),
        ));
        assert_eq!(ending(&end), Some(schedule::Ending::SettledSpent));
    }

    #[test]
    fn a_settled_child_stopped_on_request_is_excused_unless_it_completed() {
        let mut end = an_end(exited(7));
        end.stopped_on_request = true;
        end.settle = Some(settled(
            Some(Outcome::Failed),
            Some(NoteClass::BudgetExhausted),
        ));
        assert_eq!(ending(&end), Some(schedule::Ending::Excused));
        end.settle = Some(settled(Some(Outcome::Complete), None));
        assert_eq!(ending(&end), Some(schedule::Ending::Complete));
    }

    #[test]
    fn a_child_that_claimed_and_exited_unsettled_failed() {
        let mut end = an_end(exited(1));
        end.reason = Some(child::Reason::Failed);
        assert_eq!(ending(&end), Some(schedule::Ending::Failed));
    }

    #[test]
    fn a_child_with_an_invalid_config_and_no_settle_failed() {
        let mut end = an_end(exited(6));
        end.reason = Some(child::Reason::ConfigInvalid);
        assert_eq!(ending(&end), Some(schedule::Ending::Failed));
    }

    #[test]
    fn a_child_killed_by_a_signal_or_timed_out_without_a_settle_failed() {
        let killed = child::Exit::Exited {
            code: None,
            signal: Some(9),
        };
        let timed_out = child::Exit::TimedOut {
            time_limit: Duration::from_secs(60),
        };
        for exit in [killed, timed_out] {
            let end = an_end(exit);
            assert_eq!(ending(&end), Some(schedule::Ending::Failed));
        }
    }

    #[test]
    fn a_settle_with_no_outcome_and_no_note_is_a_settled_failing_ending() {
        let mut end = an_end(exited(1));
        end.settle = Some(settled(None, None));
        assert_eq!(ending(&end), Some(schedule::Ending::SettledFailing));
    }

    #[test]
    fn a_child_that_exited_cleanly_with_no_claim_is_excused() {
        let mut end = an_end(exited(0));
        end.reason = Some(child::Reason::NothingClaimed);
        assert_eq!(ending(&end), Some(schedule::Ending::Excused));
    }

    #[test]
    fn a_child_that_claimed_and_exited_zero_unsettled_failed() {
        let mut end = an_end(exited(0));
        end.claim = Some(UNIX_EPOCH);
        assert_eq!(ending(&end), Some(schedule::Ending::Failed));
    }

    #[test]
    fn a_child_that_found_nothing_has_no_ending_for_the_core_to_count() {
        for (code, reason) in [
            (2, child::Reason::NothingToDo),
            (3, child::Reason::NoneDispatchable),
        ] {
            let mut end = an_end(exited(code));
            end.reason = Some(reason);
            assert_eq!(ending(&end), None, "{reason:?}");
        }
    }

    #[test]
    fn a_child_stopped_on_request_or_with_no_box_is_excused_without_a_settle() {
        let mut stopped = an_end(exited(1));
        stopped.stopped_on_request = true;
        stopped.reason = Some(child::Reason::Failed);
        let mut asked = an_end(exited(7));
        asked.reason = Some(child::Reason::StoppedOnRequest);
        let mut no_box = an_end(exited(8));
        no_box.reason = Some(child::Reason::BoxAbsent);
        for end in [stopped, asked, no_box] {
            assert_eq!(ending(&end), Some(schedule::Ending::Excused), "{end:?}");
        }
    }

    fn ended_as_json(end: &child::End) -> String {
        serde_json::to_string(&end_event(7, None, end)).unwrap()
    }

    #[test]
    fn a_child_that_timed_out_names_its_time_limit_and_no_code() {
        let end = an_end(child::Exit::TimedOut {
            time_limit: Duration::from_secs(3600),
        });
        assert_eq!(
            ended_as_json(&end),
            r#"{"event":"child-ended","project":"demo","slot":0,"child":7,"exit":"timed-out","timeLimitSeconds":3600,"childLog":"/state/demo/child.log","passLogs":[],"stoppedOnRequest":false}"#
        );
    }

    #[test]
    fn a_child_killed_by_a_signal_names_the_signal_and_no_code() {
        let end = an_end(child::Exit::Exited {
            code: None,
            signal: Some(15),
        });
        assert_eq!(
            ended_as_json(&end),
            r#"{"event":"child-ended","project":"demo","slot":0,"child":7,"exit":"exited","signal":15,"childLog":"/state/demo/child.log","passLogs":[],"stoppedOnRequest":false}"#
        );
    }

    #[test]
    fn a_settled_child_names_issue_outcome_note_why_pr_and_every_pass_log() {
        let mut end = an_end(child::Exit::Exited {
            code: Some(0),
            signal: None,
        });
        end.issue = Some("42".into());
        end.settle = Some(child::Settle {
            outcome: Some(Outcome::Failed),
            note: Some(NoteClass::BudgetExhausted),
            why: Some("spent 12 of 10\npasses".into()),
            recover: Some(RecoverOutcome::Landed),
            settle_reason: None,
        });
        end.pr_url = Some("https://example.test/pr/9".into());
        end.pass_logs = vec![
            PathBuf::from("/state/demo/pass-1.log"),
            PathBuf::from("/state/demo/pass-2.log"),
        ];
        assert_eq!(
            ended_as_json(&end),
            r#"{"event":"child-ended","project":"demo","slot":0,"child":7,"issue":"42","exit":"exited","code":0,"outcome":"failed","recover":"landed","note":"budget-exhausted","why":"spent 12 of 10\\npasses","prUrl":"https://example.test/pr/9","childLog":"/state/demo/child.log","passLogs":["/state/demo/pass-1.log","/state/demo/pass-2.log"],"stoppedOnRequest":false}"#
        );
    }

    #[test]
    fn a_child_that_exited_without_a_claim_names_its_reason() {
        let mut end = an_end(child::Exit::Exited {
            code: Some(2),
            signal: None,
        });
        end.reason = Some(child::Reason::NothingToDo);
        assert_eq!(
            ended_as_json(&end),
            r#"{"event":"child-ended","project":"demo","slot":0,"child":7,"exit":"exited","code":2,"reason":"nothing-to-do","childLog":"/state/demo/child.log","passLogs":[],"stoppedOnRequest":false}"#
        );
    }

    #[test]
    fn a_child_that_exited_cleanly_without_a_claim_names_nothing_claimed() {
        let mut end = an_end(exited(0));
        end.reason = Some(child::Reason::NothingClaimed);
        assert_eq!(
            ended_as_json(&end),
            r#"{"event":"child-ended","project":"demo","slot":0,"child":7,"exit":"exited","code":0,"reason":"nothing-claimed","childLog":"/state/demo/child.log","passLogs":[],"stoppedOnRequest":false}"#
        );
    }

    fn leftover(
        id: u64,
        project: &str,
        kind: &str,
        slot: u32,
        claimed: bool,
    ) -> (PathBuf, child_record::Record) {
        let record = child_record::Record {
            id,
            child_id: None,
            project: project.into(),
            kind: kind.into(),
            slot,
            build: "/builds/one".into(),
            launcher_pid: 4242,
            launcher_token: child_record::Token(99),
            started_at: 1_700_000_000,
            claimed,
            issue: claimed.then(|| format!("issue-{id}")),
            log: "/logs/child.log".into(),
            pin: "abc123".into(),
            spindrift_version: "1.2.3".into(),
            model_acct: None,
            configuration_revision: None,
            crossing: None,
        };
        (PathBuf::from(format!("/state/child-{id}.json")), record)
    }

    #[test]
    fn a_leftover_sharing_a_slot_moves_past_every_slot_and_ids_are_the_cores_own() {
        let survivors = [
            leftover(1, "alpha", "work", 0, false),
            leftover(1, "beta", "work", 0, false),
            leftover(2, "gamma", "work", 3, false),
        ];
        let handed = handed(&survivors);
        let ids: Vec<_> = handed.iter().map(|h| h.child).collect();
        assert_eq!(ids, [ChildId(0), ChildId(1), ChildId(2)]);
        let slots: Vec<_> = handed.iter().map(|h| h.slot).collect();
        assert_eq!(slots, [0, 4, 3]);
    }

    #[test]
    fn leftovers_with_distinct_slots_keep_their_own() {
        let survivors = [
            leftover(1, "alpha", "work", 2, false),
            leftover(2, "beta", "work", 0, false),
            leftover(3, "gamma", "work", 5, false),
        ];
        let slots: Vec<_> = handed(&survivors).iter().map(|h| h.slot).collect();
        assert_eq!(slots, [2, 0, 5]);
    }

    #[test]
    fn several_leftovers_on_one_slot_each_get_a_slot_of_their_own() {
        let survivors = [
            leftover(1, "alpha", "work", 1, false),
            leftover(1, "beta", "work", 1, false),
            leftover(1, "gamma", "work", 1, false),
        ];
        let slots: Vec<_> = handed(&survivors).iter().map(|h| h.slot).collect();
        assert_eq!(slots, [1, 2, 3]);
    }

    #[test]
    fn a_leftover_carries_its_kind_project_claim_and_issue_and_an_unknown_kind_is_work() {
        let survivors = [
            leftover(1, "alpha", "recover", 0, true),
            leftover(2, "beta", "research", 1, false),
            leftover(3, "gamma", "work", 2, true),
            leftover(4, "delta", "from-a-later-build", 3, false),
        ];
        let handed = handed(&survivors);
        let kinds: Vec<_> = handed.iter().map(|h| h.kind).collect();
        assert_eq!(
            kinds,
            [Kind::Recover, Kind::Research, Kind::Work, Kind::Work]
        );
        let projects: Vec<_> = handed.iter().map(|h| h.project.as_str()).collect();
        assert_eq!(projects, ["alpha", "beta", "gamma", "delta"]);
        let claimed: Vec<_> = handed.iter().map(|h| h.claimed).collect();
        assert_eq!(claimed, [true, false, true, false]);
        let issues: Vec<_> = handed.iter().map(|h| h.issue.as_deref()).collect();
        assert_eq!(issues, [Some("issue-1"), None, Some("issue-3"), None]);
        assert!(handed.iter().all(|h| !h.waiting));
    }

    fn queued_writer(name: &str) -> (EventWriter, PathBuf) {
        let root = std::env::temp_dir().join(format!("katabatic-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // A directory where the database should be: every open fails until it is removed.
        std::fs::create_dir_all(root.join(crate::events_database::FILE_NAME)).unwrap();
        let writer = EventWriter::spawn(Writer::new(&root, io::stdout()).unwrap()).unwrap();
        for child in 0..3 {
            writer.send(
                SystemTime::now(),
                events::Event::LeftoverChildGone {
                    project: "api".into(),
                    slot: 1,
                    child,
                    child_id: None,
                    child_log: "child.log".into(),
                    issue: None,
                },
            );
        }
        writer.drain();
        (writer, root)
    }

    fn rows_in(root: &Path) -> i64 {
        let db =
            crate::events_database::open(&root.join(crate::events_database::FILE_NAME)).unwrap();
        db.query_row("SELECT count(*) FROM events_v1", [], |row| row.get(0))
            .unwrap()
    }

    #[test]
    fn a_drain_writes_the_queue_when_the_database_can_be_written_by_then() {
        let (writer, root) = queued_writer("drain-writes");
        let database = root.join(crate::events_database::FILE_NAME);
        std::fs::remove_dir(&database).unwrap();

        assert_eq!(writer.drain(), 0);

        assert_eq!(rows_in(&root), 3);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_drain_counts_the_events_the_database_still_refuses() {
        let (writer, root) = queued_writer("drain-counts");

        assert_eq!(writer.drain(), 3);
        let _ = std::fs::remove_dir_all(&root);
    }
}
