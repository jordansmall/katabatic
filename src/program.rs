//! The running program: the edge around the scheduling core. It waits, turns what the launcher
//! modules report and the timers it sets into the core's events, and carries out the core's
//! actions. It decides nothing itself.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, Instant};

use crate::child::{self, Child, Message, Stop};
use crate::demand::{Cause, Probe, Prober, Reading};
use crate::description::Description;
use crate::launch::{Host, Project};
use crate::schedule::{
    Action, ChildId, Config, Core, Demand, Event, Kind, ProjectConfig, Record, Timer,
};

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
            })
            .collect(),
    };
    let (mut core, first) = Core::new(config, origin.elapsed());
    edge.carry_out(first);
    while let Ok(input) = receiver.recv() {
        if matches!(input, Input::Reading(_)) {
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
                ..
            }) => {
                let seen = self.probe_began.remove(&project).unwrap_or(at);
                let mut events = Vec::new();
                // Before the reading, so the refill it triggers sees no Hold.
                if self.held.remove(&project) {
                    print_line(&format!("hold-ended project={project} cause=credentials"));
                    events.push(Event::HoldEnded {
                        project: project.clone(),
                        cause: "credentials".into(),
                        at,
                    });
                }
                events.push(Event::Reading {
                    project,
                    at,
                    seen,
                    demand: Demand {
                        research: usize::try_from(research).unwrap_or(usize::MAX),
                        work: usize::try_from(work).unwrap_or(usize::MAX),
                    },
                });
                events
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
            Input::StartFailed(child) => self.forget(child),
            _ => {}
        }
    }

    /// A probe that yielded no reading. Only a Hold is reported; the probe is asked again either way.
    fn no_reading(&mut self, reading: Reading, at: Duration) -> Vec<Event> {
        let (Reading::Counts { project, .. }
        | Reading::CouldNotAsk { project, .. }
        | Reading::RateLimited { project, .. }) = &reading;
        let project = project.clone();
        // A probe whose thread dies sends no reading, so its entry stays until the next probe of
        // the Project starts and overwrites it; nothing reads it before then.
        self.probe_began.remove(&project);
        self.reprobe_later(&project);
        match reading {
            Reading::CouldNotAsk {
                cause: Cause::Held { .. },
                ..
            } => self.hold(project, at).into_iter().collect(),
            other => {
                eprintln!("katabatic: demand reading failed: {other:?}");
                Vec::new()
            }
        }
    }

    /// The Held event for `project`, unless it is already held for credentials.
    fn hold(&mut self, project: String, at: Duration) -> Option<Event> {
        if !self.held.insert(project.clone()) {
            return None;
        }
        print_line(&format!("held project={project} cause=credentials"));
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
            Message::Claimed { project, slot, .. } => id(self, &project, slot)
                .map(|child| Event::ChildClaimed { child, at })
                .into_iter()
                .collect(),
            Message::Ended(end) => {
                let Some(child) = id(self, &end.project, end.slot) else {
                    return Vec::new();
                };
                self.forget(child);
                vec![Event::ChildEnded { child, at }]
            }
            // Held first, so the core's refill after the Child is given back sees the hold.
            Message::Held { project, slot, .. } => {
                let Some(child) = id(self, &project, slot) else {
                    return Vec::new();
                };
                self.forget(child);
                self.hold(project, at)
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
                Action::WriteEvent(record) => write_record(&record),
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

fn write_record(record: &Record) {
    let kind = |kind: &Kind| match kind {
        Kind::Research => "research",
        Kind::Work => "work",
    };
    let line = match record {
        Record::ChildStarted {
            child,
            project,
            kind: k,
            slot,
        } => format!(
            "child-started child={} project={project} kind={} slot={slot}",
            child.0,
            kind(k)
        ),
        Record::TurnExpired { child } => format!("turn-expired child={}", child.0),
        Record::PoolResized { from, to } => format!("pool-resized from={from} to={to}"),
    };
    print_line(&line);
}

fn print_line(line: &str) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}
