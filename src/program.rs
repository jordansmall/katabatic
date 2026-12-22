//! The running program: the edge around the scheduling core. It waits, turns what the launcher
//! modules report and the timers it sets into the core's events, and carries out the core's
//! actions. It decides nothing itself.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use crate::child::{self, Child, Message, Stop};
use crate::demand::{Cause, Probe, Prober, Reading};
use crate::description::Description;
use crate::events::{self, Writer, rfc3339};
use crate::launch::{Host, Project};
use crate::report::{self, NoteClass, Outcome, RecoverOutcome, launcher_text};
use crate::schedule::{
    Action, ChildId, Config, Core, Demand, Event, FOREIGN_CLAIM_CAUSE, ForeignClaim,
    ForeignClaimHistory, Kind, ProjectConfig, Record, Timer,
};
use crate::secrets::FileProblem;

/// What wakes the loop: everything arrives on one channel so the core sees one event at a time.
enum Input {
    Child(Message),
    Reading(Reading),
    Timer(Timer),
    /// A probe yielded no reading, so it is asked again.
    Reprobe(String),
    /// `child::start` failed outright, so no message will ever come for the Child.
    StartFailed(ChildId),
    /// The program was asked to stop: one SIGTERM or SIGINT.
    Stop,
}

struct Edge {
    host: Host,
    projects: HashMap<String, Project>,
    /// What each Project's `child-started` says of the build it runs.
    builds: HashMap<String, Build>,
    /// The Configuration's revision; absent for a dirty build.
    revision: Option<String>,
    /// Every event goes through it, to the Events file and to stdout.
    writer: Writer<io::Stdout>,
    prober: Prober,
    abort_wait: Duration,
    base_interval: Duration,
    probe_time_limit: Duration,
    origin: Instant,
    inputs: Sender<Input>,
    messages: Sender<Message>,
    readings: Sender<Reading>,
    /// A Child's messages name it by Project and Slot, the core's events by id.
    live: HashMap<(String, u32), Live>,
    /// The Projects the edge has reported Held for "credentials" and not yet ended.
    held: HashSet<String>,
    /// Set by the first request to stop; the core is not called again after it.
    stopping: bool,
    /// Probes started and not yet read. Each ends within its time limit, and the program
    /// does not leave while one runs.
    probes: usize,
    /// When each running probe began. A reading's `at` is the time the edge handles it; this goes
    /// only into `seen`, because a claim made while the probe ran is not in what it saw.
    probe_began: HashMap<String, Duration>,
}

/// A Child the edge still holds.
struct Live {
    child: ChildId,
    stop: Stop,
    kind: Kind,
    /// The issue it claimed, which a later Box event does not repeat.
    issue: Option<String>,
}

/// A Project's pin and the spindrift version it runs.
struct Build {
    pin: String,
    spindrift_version: String,
}

/// Runs the program on `description` until it is asked to stop and its Children have ended.
pub fn run(description: &Description, state_root: PathBuf) {
    let origin = Instant::now();
    let (inputs, receiver) = mpsc::channel();
    // Before anything starts, so no signal finds the default disposition and kills the program.
    watch_for_stop(&inputs).expect("cannot watch for SIGTERM and SIGINT");
    let (messages, message_rx) = mpsc::channel();
    let (readings, reading_rx) = mpsc::channel();
    forward(message_rx, &inputs, Input::Child);
    forward(reading_rx, &inputs, Input::Reading);

    let settings = &description.host_settings;
    let writer =
        Writer::new(&state_root, io::stdout()).expect("cannot make the state root absolute");
    let mut edge = Edge {
        host: description.launch_host(state_root),
        projects: description
            .projects
            .iter()
            .map(|p| (p.name.clone(), p.launch_project()))
            .collect(),
        builds: description
            .projects
            .iter()
            .map(|p| {
                let build = Build {
                    pin: p.pin.clone(),
                    spindrift_version: p.spindrift_version.clone(),
                };
                (p.name.clone(), build)
            })
            .collect(),
        revision: description.revision.clone(),
        writer,
        prober: Prober::new(),
        abort_wait: settings.child_abort_wait,
        base_interval: settings.probe_base_interval,
        probe_time_limit: settings.probe_time_limit,
        origin,
        inputs,
        messages,
        readings,
        live: HashMap::new(),
        held: HashSet::new(),
        stopping: false,
        probes: 0,
        probe_began: HashMap::new(),
    };
    let config = Config {
        pool_size: usize::try_from(description.pool_size).unwrap_or(usize::MAX),
        base_interval: settings.probe_base_interval,
        turn_bound: settings.child_turn_bound,
        projects: description
            .projects
            .iter()
            .map(|p| ProjectConfig {
                name: p.name.clone(),
                enabled: p.enabled,
                // The default Code Forge has pull requests; #149 reads this from the build.
                has_pull_requests: true,
                weight: 1,
            })
            .collect(),
    };
    let (mut core, first) = Core::new(config, origin.elapsed());
    edge.carry_out(first);
    while let Ok(input) = receiver.recv() {
        // The state directory report is not the probe's answer; the probe still runs after it.
        if let Input::Reading(reading) = &input
            && !matches!(reading, Reading::StateDirectory { .. })
        {
            edge.probes = edge.probes.saturating_sub(1);
        }
        if matches!(input, Input::Stop) {
            edge.stop();
        } else if edge.stopping {
            edge.follow(input);
        } else {
            for event in edge.events(input) {
                let actions = core.handle(event);
                edge.carry_out(actions);
            }
        }
        if edge.stopping && edge.live.is_empty() && edge.probes == 0 {
            break;
        }
    }
}

/// The write end of the pipe the signal handler pokes; -1 until `watch_for_stop` has set it up.
static STOP_PIPE: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_stop_signal(_: libc::c_int) {
    // SAFETY: only async-signal-safe calls. errno is put back so the interrupted code never
    // sees a failure that was the handler's.
    unsafe {
        let errno = *libc::__errno_location();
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
                vec![Event::ChildNotStarted { child, at }]
            }
            Input::Reading(Reading::Counts {
                project,
                work,
                research,
                recover,
                in_progress,
                ..
            }) => {
                let seen = self.probe_began.remove(&project).unwrap_or(at);
                let mut events = Vec::new();
                // Before the reading, so the refill it triggers sees no Hold.
                if self.held.remove(&project) {
                    print_line(&format!(
                        "hold-ended project={} cause=credentials",
                        value(&project)
                    ));
                    events.push(Event::HoldEnded {
                        project: project.clone(),
                        cause: "credentials".into(),
                        at,
                    });
                }
                // Every reading, before the core can drop it as stale.
                print_line(&format!(
                    "demand project={} research={research} work={work} recover={recover}",
                    value(&project)
                ));
                events.push(Event::Reading {
                    project,
                    at,
                    seen,
                    demand: Demand {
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
            Input::Reprobe(project) => {
                self.probe(&project);
                Vec::new()
            }
            Input::Child(message) => self.child_events(message, at),
            Input::Stop => Vec::new(),
        }
    }

    /// A request to stop. The first has Children finish their issues, the second has them abort;
    /// `Stop::request` itself sends nothing after that.
    fn stop(&mut self) {
        if !self.stopping {
            self.stopping = true;
            self.emit(&events::Event::Stopping);
        }
        for live in self.live.values() {
            live.stop.request();
        }
    }

    /// What is heard once stopping: the core is not asked, so nothing starts, and only the ends
    /// of what is already running are followed.
    fn follow(&mut self, input: Input) {
        match input {
            Input::Child(Message::Ended(end)) => {
                self.ended(&end);
                self.live.remove(&(end.project, end.slot));
            }
            Input::Child(Message::Held { project, slot, .. }) => {
                self.live.remove(&(project, slot));
            }
            Input::Child(Message::DidNotStop {
                project,
                slot,
                abort_wait,
            }) => {
                eprintln!(
                    "katabatic: the Child of {project} in Slot {slot} did not stop within {abort_wait:?}; not waiting for it"
                );
                self.live.remove(&(project, slot));
            }
            Input::Child(Message::Claimed {
                project,
                slot,
                issue,
                record_id,
                pass_log,
                ..
            }) => self.claimed(&project, slot, &issue, record_id, pass_log.as_deref()),
            Input::Child(Message::Event {
                project,
                slot,
                event,
            }) => self.reported(&project, slot, event),
            Input::StartFailed(child) => self.forget(child),
            _ => {}
        }
    }

    /// A claim by a Child the edge still holds: the claim, then the Box it started with.
    fn claimed(
        &mut self,
        project: &str,
        slot: u32,
        issue: &str,
        record_id: Option<String>,
        pass_log: Option<&Path>,
    ) {
        let Some(live) = self.live.get_mut(&(project.to_string(), slot)) else {
            return;
        };
        live.issue = Some(issue.to_string());
        let child = live.child.0;
        self.emit(&events::Event::ChildClaimed {
            project: project.to_string(),
            slot,
            child,
            issue: issue.to_string(),
            record_id,
        });
        self.box_started(project, slot, None, pass_log);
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
        let child = live.child.0;
        self.emit(&events::Event::BoxStarted {
            project: project.to_string(),
            slot,
            child,
            issue,
            phase,
            pass_log: pass_log.map(|p| p.to_string_lossy().into_owned()),
        });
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
                let child = live.child.0;
                self.emit(&events::Event::ReportLineUndecodable {
                    project: project.to_string(),
                    slot,
                    child,
                    line,
                });
            }
            _ => {}
        }
    }

    /// The end of a Child the edge still holds; one without an id has nothing to name it by.
    fn ended(&mut self, end: &child::End) {
        let Some(live) = self.live.get(&(end.project.clone(), end.slot)) else {
            return;
        };
        let event = end_event(live.child.0, end);
        self.emit(&event);
    }

    /// A probe that yielded no reading: a Hold, a failure or a rate limit is printed, and the
    /// probe is asked again either way.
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
        self.probe_began.remove(&project);
        self.reprobe_later(&project);
        match reading {
            Reading::CouldNotAsk {
                cause: Cause::Held { missing, files },
                ..
            } => self
                .hold(project, &missing, &files, at)
                .into_iter()
                .collect(),
            Reading::CouldNotAsk { cause, output, .. } => {
                print_line(&probe_failed_line(&project, &cause, output.as_deref()));
                Vec::new()
            }
            Reading::RateLimited { reset, output, .. } => {
                print_line(&rate_limited_line(&project, reset, &output));
                Vec::new()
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
        if !self.held.insert(project.clone()) {
            return None;
        }
        print_line(&held_line(&project, missing, files));
        Some(Event::Held {
            project,
            cause: "credentials".into(),
            at,
        })
    }

    /// Stands in for the core retrying a probe that never returned a reading (#90); no backoff.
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
                record_id,
                pass_log,
                ..
            } => {
                self.claimed(&project, slot, &issue, record_id, pass_log.as_deref());
                id(self, &project, slot)
                    .map(|child| Event::ChildClaimed { child, at })
                    .into_iter()
                    .collect()
            }
            Message::Ended(end) => {
                self.ended(&end);
                let Some(child) = id(self, &end.project, end.slot) else {
                    return Vec::new();
                };
                self.forget(child);
                vec![Event::ChildEnded { child, at }]
            }
            // Held first, so the core's refill after the Child is given back sees the hold.
            Message::Held {
                project,
                slot,
                missing,
                files,
            } => {
                let Some((child, kind)) = self
                    .live
                    .get(&(project.clone(), slot))
                    .map(|live| (live.child, live.kind))
                else {
                    return Vec::new();
                };
                self.forget(child);
                let held = self.hold(project.clone(), &missing, &files, at);
                self.emit(&events::Event::ChildNotStarted {
                    project,
                    slot,
                    child: child.0,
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
        self.live.retain(|_, live| live.child != child);
    }

    fn carry_out(&mut self, actions: Vec<Action>) {
        for action in actions {
            match action {
                Action::WriteEvent(record) => self.write_record(&record),
                Action::StartChild {
                    child,
                    project,
                    kind,
                    slot,
                } => self.start_child(child, &project, kind, slot),
                Action::Probe { project } => self.probe(&project),
                Action::SetTimer { timer, at } => self.set_timer(timer, at),
            }
        }
    }

    fn start_child(&mut self, child: ChildId, project: &str, kind: Kind, slot: usize) {
        let Some(launch_project) = self.projects.get(project) else {
            let _ = self.inputs.send(Input::StartFailed(child));
            return;
        };
        let Ok(slot) = u32::try_from(slot) else {
            let _ = self.inputs.send(Input::StartFailed(child));
            return;
        };
        let started = child::start(
            &self.host,
            launch_project,
            Child {
                slot,
                kind: match kind {
                    Kind::Research => child::Kind::Research,
                    Kind::Work => child::Kind::Work,
                },
                // No setting bounds a Child's whole run.
                time_limit: Duration::MAX,
                abort_wait: self.abort_wait,
            },
            self.messages.clone(),
        );
        match started {
            Ok(stop) => {
                let live = Live {
                    child,
                    stop,
                    kind,
                    issue: None,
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
                    kind: kind_name(&kind).into(),
                    why: "launch-failed".into(),
                    error: Some(launcher_text(&e.to_string())),
                });
                let _ = self.inputs.send(Input::StartFailed(child));
            }
        }
    }

    fn probe(&mut self, project: &str) {
        let Some(launch_project) = self.projects.get(project) else {
            return;
        };
        let began = self.origin.elapsed();
        match self.prober.probe(
            &self.host,
            launch_project,
            self.probe_time_limit,
            self.readings.clone(),
        ) {
            Ok(Probe::Started) => {
                self.probes += 1;
                self.probe_began.insert(project.to_string(), began);
            }
            Ok(Probe::AlreadyRunning) => {}
            Err(e) => {
                eprintln!("katabatic: cannot probe {project}: {e}");
                self.reprobe_later(project);
            }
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
    /// Writes `event` as of now. A failure is reported and the program goes on: the Events file
    /// is a record of what happened, not a condition of it.
    fn emit(&mut self, event: &events::Event) {
        if let Err(e) = self.writer.write(SystemTime::now(), event) {
            eprintln!("katabatic: cannot write the Events file: {e}");
        }
    }

    fn write_record(&mut self, record: &Record) {
        if let Some(line) = foreign_claim_line(record) {
            print_line(&line);
            return;
        }
        match record {
            Record::ChildStarted {
                child,
                project,
                kind: k,
                slot,
            } => {
                // The core records a start right after asking for it, so `live` holds the Child,
                // unless the launcher could not be started: then nothing started.
                let Ok(slot) = u32::try_from(*slot) else {
                    return;
                };
                let Some(child_log) = self
                    .live
                    .get(&(project.clone(), slot))
                    .and_then(|live| live.stop.child_log())
                    .map(|path| path.to_string_lossy().into_owned())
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
                    kind: kind_name(k).into(),
                    child_log,
                    pin: build.pin.clone(),
                    spindrift_version: build.spindrift_version.clone(),
                    configuration_revision: self.revision.clone(),
                };
                self.emit(&event);
            }
            Record::TurnExpired { child } => {
                let Some(((project, slot), _)) =
                    self.live.iter().find(|(_, live)| live.child == *child)
                else {
                    return;
                };
                let event = events::Event::TurnExpired {
                    project: project.clone(),
                    slot: *slot,
                    child: child.0,
                };
                self.emit(&event);
            }
            Record::PoolResized { from, to } => {
                self.emit(&events::Event::PoolResized {
                    from: u64::try_from(*from).unwrap_or(u64::MAX),
                    to: u64::try_from(*to).unwrap_or(u64::MAX),
                });
            }
            Record::ForeignClaimHeld { .. }
            | Record::ForeignClaimsChanged { .. }
            | Record::ForeignClaimEnded { .. } => {}
        }
    }
}

fn kind_name(kind: &Kind) -> &'static str {
    match kind {
        Kind::Research => "research",
        Kind::Work => "work",
    }
}

fn history_words(history: &ForeignClaimHistory) -> String {
    match history {
        ForeignClaimHistory::AlreadyInProgress => "already-in-progress".into(),
        ForeignClaimHistory::Other {
            stamped_at_unix: None,
        } => "not-katabatic".into(),
        ForeignClaimHistory::Other {
            stamped_at_unix: Some(at),
        } => format!("not-katabatic stamped-at={at}"),
    }
}

fn foreign_claim_line(record: &Record) -> Option<String> {
    let issues = |claims: &[ForeignClaim]| {
        let list: Vec<String> = claims
            .iter()
            .map(|c| format!("{}:{}", kind_name(&c.kind), c.issue))
            .collect();
        value(&list.join(","))
    };
    Some(match record {
        Record::ForeignClaimHeld {
            project,
            claims,
            history,
        } => format!(
            "held project={} cause={FOREIGN_CLAIM_CAUSE} issues={} history={}",
            value(project),
            issues(claims),
            history_words(history)
        ),
        Record::ForeignClaimsChanged { project, claims } => format!(
            "foreign-claims-changed project={} issues={}",
            value(project),
            issues(claims)
        ),
        Record::ForeignClaimEnded { project, claims } => format!(
            "hold-ended project={} cause={FOREIGN_CLAIM_CAUSE} issues={}",
            value(project),
            issues(claims)
        ),
        _ => return None,
    })
}

fn print_line(line: &str) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn probe_failed_line(project: &str, cause: &Cause, output: Option<&Path>) -> String {
    let mut line = format!("probe-failed project={}", value(project));
    match cause {
        Cause::Exited {
            code,
            signal,
            error,
        } => {
            line.push_str(" cause=exited");
            if let Some(code) = code {
                line.push_str(&format!(" code={code}"));
            }
            if let Some(signal) = signal {
                line.push_str(&format!(" signal={signal}"));
            }
            if let Some(error) = error {
                for (key, text) in [("class", &error.class), ("message", &error.message)] {
                    line.push_str(&format!(" {key}={}", value(&launcher_text(text))));
                }
            }
        }
        Cause::TimedOut { time_limit } => {
            line.push_str(&format!(
                " cause=timed-out time-limit={}s",
                time_limit.as_secs()
            ));
        }
        Cause::Undecodable => line.push_str(" cause=undecodable"),
        Cause::Held { .. } => unreachable!("a Hold is taken before a failed probe is reported"),
    }
    if let Some(output) = output {
        line.push_str(&format!(" output={}", value(&output.to_string_lossy())));
    }
    line
}

fn rate_limited_line(project: &str, reset: Option<SystemTime>, output: &Path) -> String {
    let mut line = format!("rate-limited project={}", value(project));
    if let Some(reset) = reset.and_then(rfc3339) {
        line.push_str(&format!(" reset={reset}"));
    }
    line.push_str(&format!(" output={}", value(&output.to_string_lossy())));
    line
}

fn end_event(child: u64, end: &child::End) -> events::Event {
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
            .map(|r| recover_name(r).into()),
        note: settle.and_then(|s| s.note).map(|n| note_name(n).into()),
        why: settle.and_then(|s| s.why.as_deref()).map(launcher_text),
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
        child::Reason::Failed => "failed",
    }
}

fn recover_name(recover: RecoverOutcome) -> &'static str {
    match recover {
        RecoverOutcome::Landed => "landed",
        RecoverOutcome::Released => "released",
        RecoverOutcome::Parked => "parked",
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

/// The `held` line: each unmet rule as one `need=` with its alternatives joined by `|`, then each
/// unusable file with its problem. Names, paths and line numbers only; a value never reaches it.
fn held_line(project: &str, missing: &[Vec<String>], files: &[(PathBuf, FileProblem)]) -> String {
    let mut line = format!("held project={} cause=credentials", value(project));
    for rule in missing {
        let names: Vec<String> = rule.iter().map(|name| value(name)).collect();
        line.push_str(&format!(" need={}", names.join("|")));
    }
    for (path, problem) in files {
        line.push_str(&format!(
            " file={} problem=",
            value(&path.to_string_lossy())
        ));
        match problem {
            FileProblem::Absent => line.push_str("absent"),
            FileProblem::Unreadable => line.push_str("unreadable"),
            FileProblem::ReadableByOther => line.push_str("readable-by-other"),
            FileProblem::Malformed { line: number } => {
                line.push_str(&format!("malformed line={number}"));
            }
        }
    }
    line
}

fn note_name(note: NoteClass) -> &'static str {
    match note {
        NoteClass::BudgetExhausted => "budget-exhausted",
        NoteClass::LimitGiveUp => "limit-give-up",
    }
}

/// A value for a `key=value` line: bare when a reader splitting on whitespace and `=` would get it
/// back whole, otherwise a JSON string. Launcher and filesystem text can hold anything, and an
/// unescaped newline would forge a line.
fn value(text: &str) -> String {
    let bare = !text.is_empty()
        && !text
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '"' || c == '=');
    if bare {
        text.to_string()
    } else {
        serde_json::to_string(text).unwrap_or_else(|_| String::from("\"\""))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    fn held_with(history: ForeignClaimHistory) -> Option<String> {
        foreign_claim_line(&Record::ForeignClaimHeld {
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
            held_with(ForeignClaimHistory::Other {
                stamped_at_unix: None
            }),
            Some(
                "held project=demo cause=foreign-claim issues=work:8 history=not-katabatic".into()
            )
        );
    }

    #[test]
    fn a_hold_with_another_history_gives_the_stamp_time_when_there_is_one() {
        assert_eq!(
            held_with(ForeignClaimHistory::Other {
                stamped_at_unix: Some(1_700_000_000)
            }),
            Some("held project=demo cause=foreign-claim issues=work:8 history=not-katabatic stamped-at=1700000000".into())
        );
    }

    #[test]
    fn a_hold_begun_in_a_fresh_state_directory_says_it_was_already_in_progress() {
        assert_eq!(
            held_with(ForeignClaimHistory::AlreadyInProgress),
            Some(
                "held project=demo cause=foreign-claim issues=work:8 history=already-in-progress"
                    .into()
            )
        );
    }

    #[test]
    fn a_foreign_claim_record_is_written_as_a_hold_a_change_or_a_hold_ended() {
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
        let line = |record| foreign_claim_line(&record);
        let project = || "demo".to_string();
        let issues = "issues=research:7,work:9";
        let held = Record::ForeignClaimHeld {
            project: project(),
            claims: claims.clone(),
            history: ForeignClaimHistory::Other {
                stamped_at_unix: None,
            },
        };
        let changed = Record::ForeignClaimsChanged {
            project: project(),
            claims: claims.clone(),
        };
        let ended = Record::ForeignClaimEnded {
            project: project(),
            claims,
        };
        assert_eq!(
            line(held),
            Some(format!(
                "held project=demo cause=foreign-claim {issues} history=not-katabatic"
            ))
        );
        assert_eq!(
            line(changed),
            Some(format!("foreign-claims-changed project=demo {issues}"))
        );
        assert_eq!(
            line(ended),
            Some(format!(
                "hold-ended project=demo cause=foreign-claim {issues}"
            ))
        );
        assert_eq!(line(Record::TurnExpired { child: ChildId(1) }), None);
    }

    #[test]
    fn a_value_is_bare_unless_it_could_be_misread_in_a_line() {
        assert_eq!(value("demo"), "demo");
        assert_eq!(
            value("/state/demo/katabatic-demand-1-0.log"),
            "/state/demo/katabatic-demand-1-0.log"
        );
        assert_eq!(value(""), r#""""#);
        assert_eq!(value("a b"), r#""a b""#);
        assert_eq!(value("a=b"), r#""a=b""#);
        assert_eq!(value(r#"a"b"#), r#""a\"b""#);
        assert_eq!(value("a\nb"), r#""a\nb""#);
        assert!(value("a\u{85}b").starts_with('"'));
        assert!(value("a\u{a0}b").starts_with('"'));
    }

    #[test]
    fn a_probe_that_timed_out_names_its_time_limit() {
        assert_eq!(
            probe_failed_line(
                "demo",
                &Cause::TimedOut {
                    time_limit: Duration::from_secs(90)
                },
                None
            ),
            "probe-failed project=demo cause=timed-out time-limit=90s"
        );
    }

    #[test]
    fn a_probe_with_an_undecodable_answer_names_no_code_or_limit() {
        assert_eq!(
            probe_failed_line("demo", &Cause::Undecodable, None),
            "probe-failed project=demo cause=undecodable"
        );
    }

    #[test]
    fn a_probe_killed_by_a_signal_names_the_signal_before_the_output() {
        assert_eq!(
            probe_failed_line(
                "demo",
                &Cause::Exited {
                    code: None,
                    signal: Some(9),
                    error: None
                },
                Some(Path::new("/state/demo/probe.log"))
            ),
            "probe-failed project=demo cause=exited signal=9 output=/state/demo/probe.log"
        );
    }

    #[test]
    fn a_rate_limit_without_a_reset_names_only_the_output() {
        assert_eq!(
            rate_limited_line("demo", None, Path::new("/state/demo/probe.log")),
            "rate-limited project=demo output=/state/demo/probe.log"
        );
    }

    #[test]
    fn a_rate_limit_with_a_reset_names_it_before_the_output() {
        let reset = UNIX_EPOCH + Duration::from_secs(1_782_036_000);
        assert_eq!(
            rate_limited_line("demo", Some(reset), Path::new("/state/demo/probe.log")),
            "rate-limited project=demo reset=2026-06-21T10:00:00Z output=/state/demo/probe.log"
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

    fn ended_as_json(end: &child::End) -> String {
        serde_json::to_string(&end_event(7, end)).unwrap()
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
}
