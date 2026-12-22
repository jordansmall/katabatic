//! A simulated day of one Project failing as fast as it can, driven only through
//! `Core::new`, `Core::handle` and the status reading.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use katabatic::schedule::{
    Action, ChildId, Config, Core, Demand, Ending, Event, ProjectConfig, Record, Source, Timer,
};

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const BASE: Duration = Duration::from_secs(60);
const THRESHOLD: u32 = 3;
const FIRST_WAIT: Duration = Duration::from_secs(300);

/// A small deterministic generator (xorshift32) so jitter varies but runs repeat.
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
        projects: vec![ProjectConfig {
            name: "alpha".to_string(),
            enabled: true,
            has_pull_requests: true,
            weight: 1,
            idle_ceiling: None,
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
        Record::PoolResized { .. } => "PoolResized",
        Record::ForeignClaimHeld { .. } => "ForeignClaimHeld",
        Record::ForeignClaimsChanged { .. } => "ForeignClaimsChanged",
        Record::RecoverOutcome { .. } => "RecoverOutcome",
        Record::BackingOff { .. } => "BackingOff",
        Record::BackingOffEnded { .. } => "BackingOffEnded",
        Record::ForeignClaimEnded { .. } => "ForeignClaimEnded",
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
                if matches!(record, Record::BackingOff { .. }) {
                    self.tally.backing_off += 1;
                }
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
                        reset: None,
                    })
                } else {
                    self.core.handle(Event::Reading {
                        project,
                        at,
                        seen: at,
                        demand: Demand {
                            recover: 0,
                            research: 50,
                            work: 50,
                        },
                        in_progress: BTreeMap::new(),
                    })
                }
            }
            Action::Sweep { project } => self.core.handle(Event::Swept { project, at }),
            Action::StartChild { child, project, .. } => {
                self.tally.children += 1;
                let trial = self
                    .core
                    .status(&project)
                    .is_some_and(|status| status.backing_off);
                let mut actions = self.core.handle(Event::ChildStarted { child, at });
                if trial {
                    self.tally.trials += 1;
                    actions.extend(self.core.handle(Event::ChildClaimed { child, at }));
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
        let mut actions = self.core.handle(Event::ChildEnding { child, ending, at });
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
    let repeating: usize = tally
        .by_kind
        .iter()
        .filter(|(kind, _)| **kind != "ChildStarted")
        .map(|(_, count)| count)
        .sum();
    assert!(
        repeating <= per_base_interval,
        "{repeating} repeating-rule events in a day: {:?}",
        tally.by_kind
    );

    assert_eq!(
        tally.probe_gaps_under_base, 0,
        "probes asked for closer than one base interval"
    );

    // Each Backing off cycle is at least one first wait long and asks for at most
    // threshold failing starts, the Trial Child's start, and the two Backing off records.
    let threshold = THRESHOLD as usize;
    let cycles = (DAY.as_secs() / FIRST_WAIT.as_secs()) as usize;
    let allowed = (threshold + 3) * cycles + threshold;
    assert!(
        tally.events <= allowed,
        "{} events in a day, at most {allowed} allowed: {:?}",
        tally.events,
        tally.by_kind
    );

    assert!(
        tally.backing_off >= 200,
        "the scenario entered Backing off only {} times",
        tally.backing_off
    );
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
