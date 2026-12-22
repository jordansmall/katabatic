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
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::child::{self, Child, Message, Stop};
use crate::demand::{Cause, Probe, Prober, Reading};
use crate::description::Description;
use crate::launch::{Host, Project};
use crate::report::{NoteClass, Outcome, RecoverOutcome, launcher_text};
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
    prober: Prober,
    abort_wait: Duration,
    base_interval: Duration,
    probe_time_limit: Duration,
    origin: Instant,
    inputs: Sender<Input>,
    messages: Sender<Message>,
    readings: Sender<Reading>,
    /// A Child's messages name it by Project and Slot, the core's events by id.
    live: HashMap<(String, u32), (ChildId, Stop)>,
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
    let mut edge = Edge {
        host: description.launch_host(state_root),
        projects: description
            .projects
            .iter()
            .map(|p| (p.name.clone(), p.launch_project()))
            .collect(),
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
            print_line("stopping");
        }
        for (_, stop) in self.live.values() {
            stop.request();
        }
    }

    /// What is heard once stopping: the core is not asked, so nothing starts, and only the ends
    /// of what is already running are followed.
    fn follow(&mut self, input: Input) {
        match input {
            Input::Child(Message::Ended(end)) => {
                self.print_end(&end);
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
                at,
                pass_log,
                ..
            }) => self.print_claim(&project, slot, &issue, at, pass_log.as_deref()),
            Input::StartFailed(child) => self.forget(child),
            _ => {}
        }
    }

    /// A claim by a Child the edge still holds. `after` is from the Child's start, one decimal
    /// place, and never negative when the clock stepped back.
    fn print_claim(
        &self,
        project: &str,
        slot: u32,
        issue: &str,
        at: SystemTime,
        pass_log: Option<&Path>,
    ) {
        let Some((child, stop)) = self.live.get(&(project.to_string(), slot)) else {
            return;
        };
        let after = stop
            .start()
            .map_or(Duration::ZERO, |start| {
                at.duration_since(start).unwrap_or_default()
            })
            .as_millis()
            / 100;
        let pass_log = pass_log
            .map(|p| format!(" pass-log={}", value(&p.to_string_lossy())))
            .unwrap_or_default();
        print_line(&format!(
            "claimed child={} project={} issue={}{pass_log} after={}.{}s",
            child.0,
            value(project),
            value(issue),
            after / 10,
            after % 10
        ));
    }

    /// The end of a Child the edge still holds; one without an id has nothing to name it by.
    fn print_end(&self, end: &child::End) {
        let Some((child, _)) = self.live.get(&(end.project.clone(), end.slot)) else {
            return;
        };
        print_line(&end_line(child.0, end));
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
                .map(|(child, _)| *child)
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
                at: claimed,
                pass_log,
                ..
            } => {
                self.print_claim(&project, slot, &issue, claimed, pass_log.as_deref());
                id(self, &project, slot)
                    .map(|child| Event::ChildClaimed { child, at })
                    .into_iter()
                    .collect()
            }
            Message::Ended(end) => {
                self.print_end(&end);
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
                let Some(child) = id(self, &project, slot) else {
                    return Vec::new();
                };
                self.forget(child);
                self.hold(project, &missing, &files, at)
                    .into_iter()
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
            Message::Event { .. } => Vec::new(),
        }
    }

    fn forget(&mut self, child: ChildId) {
        self.live.retain(|_, (id, _)| *id != child);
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
                    Kind::Recover => child::Kind::Recover,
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
                self.live.insert((project.to_string(), slot), (child, stop));
            }
            Err(e) => {
                // Pacing a repeatedly failing start belongs to #92 / #99, not this edge.
                eprintln!("katabatic: cannot start a Child of {project}: {e}");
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
    fn write_record(&self, record: &Record) {
        if let Some(line) = foreign_claim_line(record) {
            print_line(&line);
            return;
        }
        let line = match record {
            Record::ChildStarted {
                child,
                project,
                kind: k,
                slot,
            } => {
                // The core records a start right after asking for it, so `live` holds the Child.
                let log = u32::try_from(*slot)
                    .ok()
                    .and_then(|slot| self.live.get(&(project.clone(), slot)))
                    .and_then(|(_, stop)| stop.child_log())
                    .map(|path| format!(" log={}", value(&path.to_string_lossy())))
                    .unwrap_or_default();
                format!(
                    "child-started child={} project={} kind={} slot={slot}{log}",
                    child.0,
                    value(project),
                    kind_name(k)
                )
            }
            Record::TurnExpired { child } => format!("turn-expired child={}", child.0),
            Record::PoolResized { from, to } => format!("pool-resized from={from} to={to}"),
            Record::ForeignClaimHeld { .. }
            | Record::ForeignClaimsChanged { .. }
            | Record::ForeignClaimEnded { .. } => return,
        };
        print_line(&line);
    }
}

fn kind_name(kind: &Kind) -> &'static str {
    match kind {
        Kind::Recover => "recover",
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

fn end_line(child: impl std::fmt::Display, end: &child::End) -> String {
    let mut line = format!("child-ended child={child} project={}", value(&end.project));
    let mut field = |name: &str, text: &str| {
        line.push_str(&format!(" {name}={text}"));
    };
    if let Some(issue) = &end.issue {
        field("issue", &value(issue));
    }
    match end.exit {
        child::Exit::Exited { code, signal } => {
            field("exit", "exited");
            if let Some(code) = code {
                field("code", &code.to_string());
            }
            if let Some(reason) = end.reason {
                field("reason", reason_name(reason));
            }
            if let Some(signal) = signal {
                field("signal", &signal.to_string());
            }
        }
        child::Exit::TimedOut { time_limit } => {
            field("exit", "timed-out");
            field("time-limit", &format!("{}s", time_limit.as_secs()));
        }
    }
    if let Some(settle) = &end.settle {
        if let Some(outcome) = settle.outcome {
            field("outcome", outcome_name(outcome));
        }
        if let Some(recover) = settle.recover {
            field("recover", recover_name(recover));
        }
        if let Some(note) = settle.note {
            field("note", note_name(note));
        }
        if let Some(why) = &settle.why {
            field("why", &value(&launcher_text(why)));
        }
    }
    if let Some(pr) = &end.pr_url {
        field("pr", &value(pr));
    }
    field("log", &value(&end.child_log.to_string_lossy()));
    if !end.pass_logs.is_empty() {
        // One value for the list, so a comma or space in a path cannot pass for a separator.
        let joined: Vec<_> = end.pass_logs.iter().map(|p| p.to_string_lossy()).collect();
        field("pass-logs", &value(&joined.join(",")));
    }
    field("stopped-on-request", &end.stopped_on_request.to_string());
    line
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

/// `time` as `YYYY-MM-DDTHH:MM:SSZ`, dropping the fraction; `None` before the epoch. Written by
/// hand because no date crate is a dependency.
fn rfc3339(time: SystemTime) -> Option<String> {
    let secs = i64::try_from(time.duration_since(UNIX_EPOCH).ok()?.as_secs()).ok()?;
    let (days, rest) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil date from a day count, shifted to start the year on 1 March so a leap day ends it.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = if month_from_march < 10 {
        month_from_march + 3
    } else {
        month_from_march - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3_600,
        rest % 3_600 / 60,
        rest % 60
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn a_time_is_written_as_rfc_3339_in_utc_to_the_whole_second() {
        let at = |secs, nanos| UNIX_EPOCH + Duration::new(secs, nanos);
        assert_eq!(rfc3339(at(0, 0)), Some("1970-01-01T00:00:00Z".into()));
        assert_eq!(
            rfc3339(at(1_782_036_000, 999_999_999)),
            Some("2026-06-21T10:00:00Z".into())
        );
        // A leap day, and a year boundary.
        assert_eq!(
            rfc3339(at(951_782_400, 0)),
            Some("2000-02-29T00:00:00Z".into())
        );
        assert_eq!(
            rfc3339(at(1_767_225_599, 0)),
            Some("2025-12-31T23:59:59Z".into())
        );
        assert_eq!(rfc3339(UNIX_EPOCH - Duration::from_secs(1)), None);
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

    #[test]
    fn a_child_that_timed_out_names_its_time_limit_after_the_exit() {
        let end = an_end(child::Exit::TimedOut {
            time_limit: Duration::from_secs(3600),
        });
        assert_eq!(
            end_line(7, &end),
            "child-ended child=7 project=demo exit=timed-out time-limit=3600s log=/state/demo/child.log stopped-on-request=false"
        );
    }

    #[test]
    fn a_child_killed_by_a_signal_names_the_signal_after_the_exit() {
        let end = an_end(child::Exit::Exited {
            code: None,
            signal: Some(15),
        });
        assert_eq!(
            end_line(7, &end),
            "child-ended child=7 project=demo exit=exited signal=15 log=/state/demo/child.log stopped-on-request=false"
        );
    }

    #[test]
    fn a_settled_child_names_outcome_note_and_pr_before_the_logs() {
        let mut end = an_end(child::Exit::Exited {
            code: Some(0),
            signal: None,
        });
        end.issue = Some("42".into());
        end.settle = Some(child::Settle {
            outcome: Some(Outcome::Failed),
            note: Some(NoteClass::BudgetExhausted),
            why: Some("spent 12 of 10 passes".into()),
            recover: None,
        });
        end.pr_url = Some("https://example.test/pr/9".into());
        end.pass_logs = vec![
            PathBuf::from("/state/demo/pass-1.log"),
            PathBuf::from("/state/demo/pass-2.log"),
        ];
        assert_eq!(
            end_line(7, &end),
            "child-ended child=7 project=demo issue=42 exit=exited code=0 outcome=failed note=budget-exhausted why=\"spent 12 of 10 passes\" pr=https://example.test/pr/9 log=/state/demo/child.log pass-logs=/state/demo/pass-1.log,/state/demo/pass-2.log stopped-on-request=false"
        );
    }

    #[test]
    fn a_recover_settle_names_the_recover_outcome_after_the_outcome() {
        let mut end = an_end(child::Exit::Exited {
            code: Some(0),
            signal: None,
        });
        end.settle = Some(child::Settle {
            outcome: Some(Outcome::Complete),
            note: None,
            why: None,
            recover: Some(RecoverOutcome::Landed),
        });
        assert_eq!(
            end_line(7, &end),
            "child-ended child=7 project=demo exit=exited code=0 outcome=complete recover=landed log=/state/demo/child.log stopped-on-request=false"
        );
    }
}
