//! A simulated day of one Project failing as fast as it can, driven only through
//! `Core::new`, `Core::handle` and the status reading.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use katabatic::awake::Zone;
use katabatic::events;
use katabatic::schedule::{
    Action, BoxResult, ChildEnd, ChildExit, ChildId, Config, Core, Demand, Ending, Event,
    ProbeCause, ProbeFailure, ProjectConfig, Record, RuntimeCheckResult, SettleNote, Settled,
    Source, Timer,
};
use katabatic::subject::Subject;

/// Representative facts of an end that counts as `ending`.
fn end_as(ending: Ending) -> ChildEnd {
    let settled = |complete, note| Some(Settled { complete, note });
    let (settled, stopped_on_request) = match ending {
        Ending::Complete => (settled(true, None), false),
        Ending::SettledFailing => (settled(false, None), false),
        Ending::SettledSpent => (settled(false, Some(SettleNote::BudgetExhausted)), false),
        Ending::Failed => (None, false),
        Ending::Excused => (None, true),
    };
    ChildEnd {
        settled,
        stopped_on_request,
        exit: ChildExit::Exited {
            code: if settled.is_some() { 0 } else { 1 },
            unclaimed: None,
        },
        claimed: true,
    }
}

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const BASE: Duration = Duration::from_secs(60);
const THRESHOLD: u32 = 3;
const FIRST_WAIT: Duration = Duration::from_secs(300);

/// A small deterministic generator (xorshift32) so runs repeat.
struct Xorshift(u32);

impl Source for Xorshift {
    fn draw(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        x
    }
}

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn config() -> Config {
    Config {
        pool_size: 4,
        base_interval: BASE,
        idle_ceiling: secs(600),
        backing_off_ceiling: secs(3600),
        turn_bound: secs(120),
        backing_off_threshold: THRESHOLD,
        backing_off_first_wait: FIRST_WAIT,
        sweep_interval: secs(600),
        check_interval: secs(900),
        box_builds: 1,
        wall_origin: Duration::ZERO,
        requests_max_age: secs(30),
        awake_window: Vec::new(),
        time_zone: Box::new(Zone::utc()),
        projects: vec![ProjectConfig {
            route: String::new(),
            name: "alpha".to_string(),
            scope: "alpha".to_string(),
            tracker: "github".to_string(),
            enabled: true,
            has_pull_requests: true,
            weight: 1,
            cap: None,
            idle_ceiling: None,
            model_acct: None,
            awake_window: Vec::new(),
        }],
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Tally {
    events: usize,
    by_kind: BTreeMap<&'static str, usize>,
    backing_off: usize,
    probes: usize,
    probe_gaps_under_base: usize,
    children: usize,
    trials: usize,
}

struct Driver {
    core: Core,
    now: Duration,
    timers: BTreeMap<(Duration, u64), Timer>,
    seq: u64,
    probes_answered: u64,
    last_probe: Option<Duration>,
    tally: Tally,
}

fn kind_name(record: &Record) -> &'static str {
    match record {
        Record::ChildStarted { .. } => "ChildStarted",
        Record::TurnExpired { .. } => "TurnExpired",
        Record::ClaimsMatched { .. } => "ClaimsMatched",
    }
}

impl Driver {
    fn new(source: impl Source + 'static) -> Driver {
        let (core, actions) = Core::new(config(), Duration::ZERO, Box::new(source), Vec::new());
        let mut driver = Driver {
            core,
            now: Duration::ZERO,
            timers: BTreeMap::new(),
            seq: 0,
            probes_answered: 0,
            last_probe: None,
            tally: Tally::default(),
        };
        driver.apply(actions);
        driver
    }

    /// Answers each action at `self.now`, and what the answers return in turn.
    fn apply(&mut self, actions: Vec<Action>) {
        let mut pending = actions;
        pending.reverse();
        while let Some(action) = pending.pop() {
            let mut answers = self.answer(action);
            answers.reverse();
            pending.extend(answers);
        }
    }

    fn answer(&mut self, action: Action) -> Vec<Action> {
        let at = self.now;
        match action {
            Action::WriteEvent(record) => {
                self.tally.events += 1;
                *self.tally.by_kind.entry(kind_name(&record)).or_default() += 1;
                Vec::new()
            }
            Action::Publish(event) => {
                self.tally.events += 1;
                let kind = match *event {
                    events::Event::BackingOff { .. } => {
                        self.tally.backing_off += 1;
                        "BackingOff"
                    }
                    events::Event::BackingOffEnded { .. } => "BackingOffEnded",
                    events::Event::PoolResized { .. } => "PoolResized",
                    events::Event::RecoverOutcome { .. } => "RecoverOutcome",
                    events::Event::ModelAccountLimited { .. } => "ModelAccountLimited",
                    events::Event::ModelAccountReleased { .. } => "ModelAccountReleased",
                    events::Event::ProjectAsleep { .. } => "ProjectAsleep",
                    events::Event::ProjectAwake { .. } => "ProjectAwake",
                    events::Event::RequestAccepted { .. } => "RequestAccepted",
                    events::Event::RequestRefused { .. } => "RequestRefused",
                    events::Event::TrialBroughtForward { .. } => "TrialBroughtForward",
                    events::Event::ForeignClaimsChanged { .. } => "ForeignClaimsChanged",
                    events::Event::BoxBuilt { .. } => "BoxBuilt",
                    events::Event::Held { cause, .. } => match cause {
                        events::Open::Known(events::HeldCause::ForeignClaim { .. }) => {
                            "ForeignClaimHeld"
                        }
                        events::Open::Known(events::HeldCause::Box) => "BoxHeld",
                        events::Open::Known(events::HeldCause::Runtime { .. }) => "RuntimeHeld",
                        _ => "Published",
                    },
                    events::Event::HoldEnded { cause, .. } => match cause {
                        events::Open::Known(events::HoldEndedCause::ForeignClaim { .. }) => {
                            "ForeignClaimEnded"
                        }
                        events::Open::Known(events::HoldEndedCause::Box { .. }) => "BoxHoldEnded",
                        events::Open::Known(events::HoldEndedCause::Runtime { .. }) => {
                            "RuntimeHoldEnded"
                        }
                        _ => "Published",
                    },
                    events::Event::ProbeFailed { .. } => "ProbeFailed",
                    events::Event::DemandChanged { .. } => "DemandChanged",
                    _ => "Published",
                };
                *self.tally.by_kind.entry(kind).or_default() += 1;
                Vec::new()
            }
            Action::SetTimer { timer, at: due } => {
                self.seq += 1;
                self.timers.insert((due, self.seq), timer);
                Vec::new()
            }
            Action::Probe { project } => {
                self.tally.probes += 1;
                if self.last_probe.is_some_and(|last| at - last < BASE) {
                    self.tally.probe_gaps_under_base += 1;
                }
                self.last_probe = Some(at);
                self.probes_answered += 1;
                if self.probes_answered % 2 == 1 {
                    self.core.handle(Event::ProbeFailed {
                        project,
                        at,
                        seen: at,
                        failure: ProbeFailure::Failed {
                            cause: ProbeCause::Undecodable,
                            output: None,
                        },
                    })
                } else {
                    self.core.handle(Event::Reading {
                        held: Vec::new(),
                        held_on_route: 0,
                        project,
                        at,
                        seen: at,
                        demand: Demand {
                            recover: 0,
                            research: 50,
                            work: 50,
                            security: 0,
                        },
                        in_progress: BTreeMap::new(),
                    })
                }
            }
            Action::RemovePause { .. } | Action::PauseStuck { .. } => Vec::new(),
            Action::Sweep { project } => self.core.handle(Event::Swept { project, at }),
            Action::AbortChild { .. } => Vec::new(),
            Action::CheckRuntime { project } => self.core.handle(Event::RuntimeChecked {
                project,
                result: RuntimeCheckResult::Passed,
                at,
            }),
            Action::BuildBox { project } => self.core.handle(Event::BoxBuilt {
                project,
                result: BoxResult::Passed,
                output: String::new(),
                seconds: 0,
                at,
            }),
            Action::StartChild { child, project, .. } => {
                self.tally.children += 1;
                let trial = self
                    .core
                    .status(&project)
                    .is_some_and(|status| status.backing_off);
                let mut actions = self.core.handle(Event::ChildStarted { child, at });
                if trial {
                    self.tally.trials += 1;
                    actions.extend(self.core.handle(Event::ChildClaimed {
                        subject: Subject::Issue("1".into()),
                        child,
                        at,
                    }));
                    actions.extend(self.ending(child, Ending::Complete));
                } else {
                    actions.extend(self.ending(child, Ending::Failed));
                }
                actions
            }
        }
    }

    fn ending(&mut self, child: ChildId, ending: Ending) -> Vec<Action> {
        let at = self.now;
        let mut actions = self.core.handle(Event::ChildEndReported {
            child,
            end: end_as(ending),
            at,
        });
        actions.extend(self.core.handle(Event::ChildEnded { child, at }));
        actions
    }

    fn run_day(mut self) -> Tally {
        while let Some((&(due, _), _)) = self.timers.first_key_value() {
            if due > DAY {
                break;
            }
            let ((_, _), timer) = self.timers.pop_first().unwrap();
            self.now = self.now.max(due);
            let actions = self.core.handle(Event::TimerFired { timer, at: due });
            self.apply(actions);
        }
        self.tally
    }
}

fn simulate_day(source: impl Source + 'static) -> Tally {
    Driver::new(source).run_day()
}

/// Jitter only lengthens a wait, so a source that always draws 0 is the fastest.
struct Smallest;

impl Source for Smallest {
    fn draw(&mut self) -> u32 {
        0
    }
}

#[test]
fn a_day_of_failing_as_fast_as_it_can_stays_within_what_its_rules_allow() {
    let tally = simulate_day(Smallest);

    let per_base_interval = (DAY.as_secs() / BASE.as_secs()) as usize;
    assert!(
        tally.events <= per_base_interval,
        "{} events in a day, at most {per_base_interval} allowed: {:?}",
        tally.events,
        tally.by_kind
    );

    assert_eq!(
        tally.probe_gaps_under_base, 0,
        "probes asked for closer than one base interval"
    );

    // These pin the figures docs/reference.md quotes for the events bound.
    let count = |kind| tally.by_kind.get(kind).copied().unwrap_or(0);
    assert_eq!(tally.events, 1239, "{:?}", tally.by_kind);
    // The Child-start actions the core asks for and the records it writes are counted apart.
    assert_eq!(tally.children, 823);
    assert_eq!(count("ChildStarted"), 823);
    assert_eq!(tally.backing_off, 206);
    assert_eq!(count("BackingOffEnded"), 205);
    assert_eq!(count("BoxBuilt"), 1);
    assert_eq!(count("BoxHeld"), 1);
    assert_eq!(count("BoxHoldEnded"), 1);
    assert_eq!(count("ProbeFailed"), 1);
    assert_eq!(count("DemandChanged"), 1);
    assert_eq!(count("Published"), 0);
    assert_eq!(tally.probes, 1441);
}

#[test]
fn a_simulated_day_gives_the_same_count_twice() {
    let started = Instant::now();
    assert_eq!(simulate_day(Smallest), simulate_day(Smallest));
    let first = simulate_day(Xorshift(0x2545_F491));
    let second = simulate_day(Xorshift(0x2545_F491));

    assert_eq!(first, second);
    assert!(started.elapsed() < Duration::from_secs(1));
}

const NAMES: [&str; 4] = ["alpha", "bravo", "charlie", "delta"];
const CAUSES: [&str; 2] = ["maintenance", "operator"];

type GeneratedProject = (&'static str, bool, Option<usize>);

fn generated_config(pool_size: usize, projects: &[GeneratedProject]) -> Config {
    Config {
        pool_size,
        projects: projects
            .iter()
            .map(|(name, enabled, cap)| ProjectConfig {
                route: String::new(),
                name: (*name).to_string(),
                scope: (*name).to_string(),
                tracker: "github".to_string(),
                enabled: *enabled,
                has_pull_requests: true,
                weight: 1,
                cap: *cap,
                idle_ceiling: None,
                model_acct: None,
                awake_window: Vec::new(),
            })
            .collect(),
        ..config()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Latest {
    Failed,
    Demand(usize),
}

struct Live {
    project: String,
    slot: usize,
    claimed: bool,
}

#[derive(Debug, Default)]
struct Coverage {
    events: usize,
    starts: usize,
    lowered_under_running: usize,
    cap_lowered_under_running: usize,
    starts_to_cap: usize,
    expired_turns: usize,
}

/// The edge as the test sees it, kept from the actions and events alone.
struct Edge {
    core: Core,
    rng: Xorshift,
    now: Duration,
    timers: BTreeMap<(Duration, u64), Timer>,
    seq: u64,
    asked: Vec<String>,
    pool: usize,
    enabled: BTreeSet<String>,
    /// The Cap in force for each enabled Project, as the last configuration gave it.
    caps: BTreeMap<String, Option<usize>>,
    /// The latest probe as sent; absent before the first one after enabling.
    latest: BTreeMap<String, Latest>,
    holds: BTreeMap<String, BTreeSet<&'static str>>,
    live: BTreeMap<ChildId, Live>,
    holder: Option<ChildId>,
    coverage: Coverage,
    /// Boxes the core asked to build; each passes as soon as the actions that asked are taken in.
    builds: Vec<String>,
}

impl Edge {
    fn new(seed: u32) -> Edge {
        let mut rng = Xorshift(seed);
        let pool = rng.below(6);
        let projects: Vec<GeneratedProject> = NAMES
            .iter()
            .map(|n| (*n, rng.below(3) > 0, random_cap(&mut rng)))
            .collect();
        let (core, actions) = Core::new(
            generated_config(pool, &projects),
            Duration::ZERO,
            Box::new(Xorshift(seed ^ 0x9E37_79B9 | 1)),
            Vec::new(),
        );
        let mut edge = Edge {
            core,
            rng,
            now: Duration::ZERO,
            timers: BTreeMap::new(),
            seq: 0,
            asked: Vec::new(),
            pool,
            enabled: projects
                .iter()
                .filter(|(_, enabled, _)| *enabled)
                .map(|(name, _, _)| (*name).to_string())
                .collect(),
            caps: projects
                .iter()
                .filter(|(_, enabled, _)| *enabled)
                .map(|(name, _, cap)| ((*name).to_string(), *cap))
                .collect(),
            latest: BTreeMap::new(),
            holds: BTreeMap::new(),
            live: BTreeMap::new(),
            holder: None,
            coverage: Coverage::default(),
            builds: Vec::new(),
        };
        edge.take_in(actions);
        edge
    }

    /// Live Children of a Project, counting those not yet claimed.
    fn running_for(&self, project: &str) -> usize {
        self.live.values().filter(|l| l.project == project).count()
    }

    fn is_held(&self, project: &str) -> bool {
        self.holds.get(project).is_some_and(|c| !c.is_empty())
    }

    /// Updates the edge's view for what it is about to send.
    fn observe(&mut self, event: &Event) {
        match event {
            Event::Configured { config, .. } => {
                let now_enabled: BTreeSet<String> = config
                    .projects
                    .iter()
                    .filter(|p| p.enabled)
                    .map(|p| p.name.clone())
                    .collect();
                // A Project that was off starts over with no reading when it is back on.
                self.latest.retain(|name, _| now_enabled.contains(name));
                self.enabled = now_enabled;
                self.caps = config
                    .projects
                    .iter()
                    .filter(|p| p.enabled)
                    .map(|p| (p.name.clone(), p.cap))
                    .collect();
                self.pool = config.pool_size;
            }
            Event::Reading {
                project, demand, ..
            } if self.enabled.contains(project) => {
                self.latest.insert(
                    project.clone(),
                    Latest::Demand(demand.recover + demand.research + demand.work),
                );
            }
            Event::ProbeFailed { project, .. } if self.enabled.contains(project) => {
                self.latest.insert(project.clone(), Latest::Failed);
            }
            Event::Held { project, cause, .. } => {
                let cause = CAUSES.iter().find(|c| **c == cause).unwrap();
                self.holds.entry(project.clone()).or_default().insert(cause);
            }
            Event::HoldEnded { project, cause, .. } => {
                if let Some(causes) = self.holds.get_mut(project) {
                    causes.retain(|c| *c != cause);
                }
            }
            Event::ChildClaimed { child, .. } => {
                if let Some(live) = self.live.get_mut(child) {
                    live.claimed = true;
                }
                if self.holder == Some(*child) {
                    self.holder = None;
                }
            }
            Event::ChildEnded { child, .. } | Event::ChildNotStarted { child, .. } => {
                self.live.remove(child);
                if self.holder == Some(*child) {
                    self.holder = None;
                }
            }
            _ => {}
        }
    }

    fn send(&mut self, event: Event) {
        if let Event::Configured { config, .. } = &event
            && config.pool_size < self.live.len()
        {
            self.coverage.lowered_under_running += 1;
        }
        if let Event::Configured { config, .. } = &event
            && config
                .projects
                .iter()
                .any(|p| p.enabled && p.cap.is_some_and(|cap| cap < self.running_for(&p.name)))
        {
            self.coverage.cap_lowered_under_running += 1;
        }
        self.observe(&event);
        let before = self.live.len();
        self.coverage.events += 1;
        let actions = self.core.handle(event);
        self.take_in(actions);

        assert!(
            self.live.len() <= self.pool.max(before),
            "[1] {} Children running under Pool {} after {before} before the event",
            self.live.len(),
            self.pool
        );
        assert_eq!(
            self.core.starting_turn(),
            self.holder,
            "[3] the core and the edge disagree on who holds the starting turn"
        );
        let mut summed = 0;
        for name in NAMES {
            let running = self.core.status(name).map_or(0, |s| s.running);
            let expected = self.live.values().filter(|l| l.project == name).count();
            assert_eq!(running, expected, "[1] status running for {name}");
            summed += running;
        }
        assert_eq!(summed, self.live.len(), "[1] summed status running");
    }

    /// Checks each action against the rules and keeps what the edge must answer later.
    fn take_in(&mut self, actions: Vec<Action>) {
        for action in actions {
            match action {
                Action::WriteEvent(Record::TurnExpired { child }) => {
                    self.coverage.expired_turns += 1;
                    if self.holder == Some(child) {
                        self.holder = None;
                    }
                }
                Action::WriteEvent(_)
                | Action::Publish(_)
                | Action::Sweep { .. }
                | Action::AbortChild { .. }
                | Action::RemovePause { .. }
                | Action::PauseStuck { .. } => {}
                Action::CheckRuntime { project } => {
                    let passed = self.core.handle(Event::RuntimeChecked {
                        project,
                        result: RuntimeCheckResult::Passed,
                        at: self.now,
                    });
                    self.take_in(passed);
                }
                Action::SetTimer { timer, at } => {
                    self.seq += 1;
                    self.timers.insert((at, self.seq), timer);
                }
                Action::Probe { project } => self.asked.push(project),
                Action::BuildBox { project } => self.builds.push(project),
                Action::StartChild {
                    child,
                    project,
                    slot,
                    ..
                } => self.check_start(child, project, slot),
            }
        }
        while let Some(project) = self.builds.pop() {
            let released = self.core.handle(Event::BoxBuilt {
                project,
                result: BoxResult::Passed,
                output: String::new(),
                seconds: 0,
                at: self.now,
            });
            self.take_in(released);
        }
    }

    fn check_start(&mut self, child: ChildId, project: String, slot: usize) {
        let running = self.live.len();
        assert!(
            running < self.pool,
            "[2] {child:?} started with {running} Children running under Pool {}",
            self.pool
        );
        let running_for = self.running_for(&project);
        if let Some(Some(cap)) = self.caps.get(&project) {
            assert!(
                running_for < *cap,
                "[5] {child:?} started for {project} with {running_for} Children running under Cap {cap}"
            );
            if running_for + 1 == *cap {
                self.coverage.starts_to_cap += 1;
            }
        }
        assert_eq!(
            self.holder, None,
            "[3] {child:?} started while the starting turn is held"
        );
        assert!(
            !self.is_held(&project),
            "[4] {child:?} started for {project}, Held for {:?}",
            self.holds[&project]
        );
        assert!(
            self.enabled.contains(&project),
            "[4] {child:?} started for the disabled {project}"
        );
        match self.latest.get(&project) {
            Some(Latest::Demand(total)) if *total > 0 => {}
            other => panic!("[4] {child:?} started for {project}, whose latest probe is {other:?}"),
        }
        assert!(
            slot < self.pool && self.live.values().all(|l| l.slot != slot),
            "[1] {child:?} given Slot {slot} that is taken or beyond Pool {}",
            self.pool
        );
        self.live.insert(
            child,
            Live {
                project,
                slot,
                claimed: false,
            },
        );
        self.holder = Some(child);
        self.coverage.starts += 1;
    }

    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[self.rng.below(from.len())]
    }

    fn random_child(&mut self, unclaimed: bool) -> Option<ChildId> {
        let ids: Vec<ChildId> = self
            .live
            .iter()
            .filter(|(_, l)| !unclaimed || !l.claimed)
            .map(|(id, _)| *id)
            .collect();
        (!ids.is_empty()).then(|| ids[self.rng.below(ids.len())])
    }

    fn reading(&mut self, project: &str) {
        let at = self.now;
        let quiet = self.rng.below(4) == 0;
        let mut demand = || if quiet { 0 } else { self.rng.below(3) };
        let (recover, research, work) = (demand(), demand(), demand());
        self.send(Event::Reading {
            held: Vec::new(),
            held_on_route: 0,
            project: project.to_string(),
            at,
            seen: at,
            demand: Demand {
                recover,
                research,
                work,
                security: 0,
            },
            in_progress: BTreeMap::new(),
        });
    }

    fn probe_failed(&mut self, project: &str) {
        let at = self.now;
        let reset = (self.rng.below(2) == 0).then(|| at + secs(self.rng.below(300) as u64));
        let failure = if reset.is_some() {
            ProbeFailure::RateLimited {
                reset,
                said: None,
                output: String::new(),
            }
        } else {
            ProbeFailure::Failed {
                cause: ProbeCause::Undecodable,
                output: None,
            }
        };
        self.send(Event::ProbeFailed {
            project: project.to_string(),
            at,
            seen: at,
            failure,
        });
    }

    fn configure(&mut self) {
        let pool = self.rng.below(7);
        let mut projects = Vec::new();
        for name in NAMES {
            if self.rng.below(8) > 0 {
                let enabled = self.rng.below(3) > 0;
                projects.push((name, enabled, random_cap(&mut self.rng)));
            }
        }
        let config = generated_config(pool, &projects);
        self.send(Event::Configured {
            config,
            at: self.now,
        });
    }

    fn child_event(&mut self) {
        let at = self.now;
        match self.rng.below(5) {
            0 => {
                if let Some(child) = self.random_child(true) {
                    self.send(Event::ChildClaimed {
                        subject: Subject::Issue("1".into()),
                        child,
                        at,
                    });
                }
            }
            1 => {
                if let Some(child) = self.random_child(true) {
                    self.send(Event::ChildNotStarted { child, at });
                }
            }
            2 => {
                if let Some(child) = self.random_child(false) {
                    self.send(Event::ChildStarted { child, at });
                }
            }
            _ => {
                if let Some(child) = self.random_child(false) {
                    let ending = [
                        Ending::Complete,
                        Ending::SettledFailing,
                        Ending::SettledSpent,
                        Ending::Failed,
                        Ending::Excused,
                    ][self.rng.below(5)];
                    if self.rng.below(4) == 0 {
                        self.send(Event::ChildFoundNothing { child, at });
                    }
                    self.send(Event::ChildEndReported {
                        child,
                        end: end_as(ending),
                        at,
                    });
                    self.send(Event::ChildEnded { child, at });
                }
            }
        }
    }

    /// Advances to the next timer if it is due before the next random event, else
    /// delivers one random event; times never go back.
    fn step(&mut self) {
        let next = self.now + Duration::from_millis(self.rng.below(120_000) as u64);
        if let Some((&(due, _), _)) = self.timers.first_key_value()
            && due <= next
        {
            let (_, timer) = self.timers.pop_first().unwrap();
            self.now = self.now.max(due);
            let at = self.now;
            self.send(Event::TimerFired { timer, at });
            return;
        }
        self.now = next;
        let at = self.now;
        let project = self.pick(&NAMES).to_string();
        match self.rng.below(100) {
            0..8 => self.configure(),
            8..30 => self.reading(&project),
            30..38 => self.probe_failed(&project),
            38..45 => {
                let cause = self.pick(&CAUSES).to_string();
                self.send(Event::Held { project, cause, at });
            }
            45..52 => {
                let cause = self.pick(&CAUSES).to_string();
                self.send(Event::HoldEnded { project, cause, at });
            }
            52..80 => self.child_event(),
            _ => {
                if self.asked.is_empty() {
                    return;
                }
                let project = self.asked.swap_remove(self.rng.below(self.asked.len()));
                if self.rng.below(4) == 0 {
                    self.probe_failed(&project);
                } else {
                    self.reading(&project);
                }
            }
        }
    }
}

/// No Cap two times in five, otherwise a small one that may be zero.
fn random_cap(rng: &mut Xorshift) -> Option<usize> {
    (rng.below(5) >= 2).then(|| rng.below(4))
}

trait Below {
    fn below(&mut self, n: usize) -> usize;
}

impl Below for Xorshift {
    fn below(&mut self, n: usize) -> usize {
        self.draw() as usize % n
    }
}

#[test]
fn generated_sequences_never_break_a_rule_of_starting() {
    let mut total = Coverage::default();
    let sequences = 300;
    for seed in 1..=sequences as u32 {
        let mut edge = Edge::new(seed.wrapping_mul(0x9E37_79B1) | 1);
        for _ in 0..400 {
            edge.step();
        }
        total.events += edge.coverage.events;
        total.starts += edge.coverage.starts;
        total.lowered_under_running += edge.coverage.lowered_under_running;
        total.cap_lowered_under_running += edge.coverage.cap_lowered_under_running;
        total.starts_to_cap += edge.coverage.starts_to_cap;
        total.expired_turns += edge.coverage.expired_turns;
    }

    // The generator must reach the cases the rules are about.
    assert!(total.starts > 3_000, "{total:?}");
    assert!(total.lowered_under_running > 100, "{total:?}");
    assert!(total.cap_lowered_under_running > 100, "{total:?}");
    assert!(total.starts_to_cap > 300, "{total:?}");
    assert!(total.expired_turns > 100, "{total:?}");
}
