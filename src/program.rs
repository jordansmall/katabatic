//! The running program: the edge around the scheduling core. It waits, turns what the launcher
//! modules report and the timers it sets into the core's events, and carries out the core's
//! actions. It decides nothing itself.

use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, Instant};

use crate::child::{self, Child, Message};
use crate::demand::{Cause, Prober, Reading};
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
    live: HashMap<(String, u32), ChildId>,
    /// The Projects the edge has reported Held for "credentials" and not yet ended.
    held: HashSet<String>,
}

/// Runs the program on `description` until the process is stopped.
pub fn run(description: &Description, state_root: PathBuf) {
    let origin = Instant::now();
    let (inputs, receiver) = mpsc::channel();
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
        for event in edge.events(input) {
            let actions = core.handle(event);
            edge.carry_out(actions);
        }
    }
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
        }
    }

    /// A probe that yielded no reading. Only a Hold is reported; the probe is asked again either way.
    fn no_reading(&mut self, reading: Reading, at: Duration) -> Vec<Event> {
        let (Reading::Counts { project, .. }
        | Reading::CouldNotAsk { project, .. }
        | Reading::RateLimited { project, .. }) = &reading;
        let project = project.clone();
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
            edge.live.get(&(project.to_string(), slot)).copied()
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
        self.live.retain(|_, id| *id != child);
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
        self.live.insert((project.to_string(), slot), child);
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
        if let Err(e) = started {
            eprintln!("katabatic: cannot start a Child of {project}: {e}");
            let _ = self.inputs.send(Input::StartFailed(child));
        }
    }

    fn probe(&self, project: &str) {
        let Some(launch_project) = self.projects.get(project) else {
            return;
        };
        if let Err(e) = self.prober.probe(
            &self.host,
            launch_project,
            self.probe_time_limit,
            self.readings.clone(),
        ) {
            eprintln!("katabatic: cannot probe {project}: {e}");
            self.reprobe_later(project);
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
