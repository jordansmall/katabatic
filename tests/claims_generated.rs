//! Generated sequences of readings, Child starts, claims and ends across Projects on shared
//! and separate Issue Tracker scopes, driven only through `Core::new`, `Core::handle` and
//! `Core::status`. The edge keeps its own model of who is running and what each reading may
//! name, so the Core is judged against an independent account of the same events.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Duration;

use katabatic::awake::Zone;
use katabatic::events;
use katabatic::schedule::{
    Action, BoxResult, ChildEnd, ChildExit, ChildId, Config, Core, Demand, Ending, Event,
    FOREIGN_CLAIM_CAUSE, ForeignClaim, InProgress, Kind, ProbeCause, ProbeFailure, ProjectConfig,
    Record, RuntimeCheckResult, SettleNote, Settled, Source, Timer,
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

/// Two Projects share "s1", two share "s2", and one is alone on "s3".
const PROJECTS: [(&str, &str); 5] = [
    ("alpha", "s1"),
    ("bravo", "s1"),
    ("charlie", "s2"),
    ("delta", "s2"),
    ("echo", "s3"),
];
const POOL: usize = 3;
const ISSUES: u32 = 6;
const SEEDS: u32 = 150;
const STEPS: usize = 400;

struct Xorshift(u32);

impl Xorshift {
    fn new(seed: u32) -> Xorshift {
        Xorshift(seed.wrapping_mul(2_654_435_761) | 1)
    }

    fn below(&mut self, n: u32) -> u32 {
        self.draw() % n
    }

    fn chance(&mut self, in_100: u32) -> bool {
        self.below(100) < in_100
    }

    fn issue(&mut self) -> String {
        (1 + self.below(ISSUES)).to_string()
    }
}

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
        pool_size: POOL,
        base_interval: secs(60),
        idle_ceiling: secs(600),
        backing_off_ceiling: secs(3600),
        turn_bound: secs(120),
        backing_off_threshold: 3,
        backing_off_first_wait: secs(300),
        sweep_interval: secs(600),
        check_interval: secs(900),
        box_builds: 1,
        wall_origin: Duration::ZERO,
        requests_max_age: secs(30),
        awake_window: Vec::new(),
        time_zone: Box::new(Zone::utc()),
        projects: PROJECTS
            .iter()
            .map(|(name, scope)| ProjectConfig {
                route: String::new(),
                name: name.to_string(),
                scope: scope.to_string(),
                tracker: "github".to_string(),
                enabled: true,
                has_pull_requests: true,
                weight: 1,
                cap: None,
                idle_ceiling: None,
                model_acct: None,
                awake_window: Vec::new(),
            })
            .collect(),
    }
}

fn scope_of(project: &str) -> &'static str {
    PROJECTS.iter().find(|(n, _)| *n == project).unwrap().1
}

fn siblings(project: &str) -> impl Iterator<Item = &'static str> + '_ {
    PROJECTS
        .iter()
        .filter(move |(n, s)| *n != project && *s == scope_of(project))
        .map(|(n, _)| *n)
}

/// A Child as the edge knows it; one that ended may still overlap a reading begun before it did.
struct Child {
    project: String,
    claimed: Option<(Duration, String)>,
    ended: Option<Duration>,
}

/// What the generated runs add up to, so the properties can be shown not to hold vacuously.
#[derive(Debug, Default)]
struct Coverage {
    starts: usize,
    clean_readings: usize,
    clean_with_foreign: usize,
    overlapped_readings: usize,
    overlapped_that_would_change: usize,
    sibling_subtractions: usize,
    starts_after_foreign_cleared: usize,
}

struct Edge {
    seed: u32,
    step: usize,
    core: Core,
    rng: Xorshift,
    now: Duration,
    timers: BTreeMap<(Duration, u64), Timer>,
    seq: u64,
    /// Probes the core asked for and the edge has not answered, with when each began.
    pending: BTreeMap<String, Duration>,
    children: BTreeMap<ChildId, Child>,
    /// Per Project, what its latest clean reading listed live or stranded.
    traced: BTreeMap<&'static str, BTreeSet<String>>,
    /// Per Project, whether its latest clean reading named a Foreign claim.
    named: BTreeMap<&'static str, bool>,
    /// Per Project, whether it has had a clean reading that named a Foreign claim and a later
    /// one that named none.
    cleared_after_named: BTreeSet<&'static str>,
    coverage: Coverage,
}

impl Edge {
    fn new(seed: u32) -> Edge {
        let (core, actions) = Core::new(
            config(),
            Duration::ZERO,
            Box::new(Xorshift::new(seed ^ 0x9E37_79B9)),
            Vec::new(),
        );
        let mut edge = Edge {
            seed,
            step: 0,
            core,
            rng: Xorshift::new(seed),
            now: Duration::ZERO,
            timers: BTreeMap::new(),
            seq: 0,
            pending: BTreeMap::new(),
            children: BTreeMap::new(),
            traced: BTreeMap::new(),
            named: BTreeMap::new(),
            cleared_after_named: BTreeSet::new(),
            coverage: Coverage::default(),
        };
        let mut queue = VecDeque::new();
        for action in actions {
            edge.take_in(action, &mut queue);
        }
        edge.drain(queue);
        edge
    }

    fn send(&mut self, event: Event) {
        self.drain(VecDeque::from([event]));
    }

    fn drain(&mut self, mut queue: VecDeque<Event>) {
        while let Some(event) = queue.pop_front() {
            let actions = self.deliver(event);
            for action in actions {
                self.take_in(action, &mut queue);
            }
        }
    }

    fn fail(&self, what: String) -> ! {
        panic!("seed {} step {}: {what}", self.seed, self.step)
    }

    /// The edge's own account of whether a reading begun at `seen` overlapped a Child of the
    /// Project or a same-scope sibling that neither claimed nor ended by then. Every Child here
    /// started before the answer, which is always delivered now.
    fn overlapped(&self, project: &str, seen: Duration) -> bool {
        self.children.values().any(|c| {
            (c.project == project || siblings(project).any(|s| s == c.project))
                && c.claimed
                    .as_ref()
                    .map(|(t, _)| *t)
                    .or(c.ended)
                    .is_none_or(|t| t > seen)
        })
    }

    fn deliver(&mut self, event: Event) -> Vec<Action> {
        match &event {
            Event::ChildClaimed { child, at, subject } => {
                self.children.get_mut(child).unwrap().claimed =
                    Some((*at, subject.issue().unwrap().to_string()));
            }
            Event::ChildEnded { child, at } => {
                self.children.get_mut(child).unwrap().ended = Some(*at);
            }
            _ => {}
        }
        let Event::Reading {
            project,
            seen,
            in_progress,
            ..
        } = &event
        else {
            return self.core.handle(event);
        };
        let project = PROJECTS.iter().find(|(n, _)| n == project).unwrap().0;
        let seen = *seen;

        let before = self.core.status(project).unwrap();
        let sibling_traced: BTreeSet<String> = siblings(project)
            .flat_map(|s| self.traced.get(s).into_iter().flatten().cloned())
            .chain(
                self.children
                    .values()
                    .filter(|c| c.ended.is_none() && siblings(project).any(|s| s == c.project))
                    .filter_map(|c| c.claimed.as_ref().map(|(_, issue)| issue.clone())),
            )
            .collect();
        let untraced: BTreeSet<ForeignClaim> = in_progress
            .iter()
            .flat_map(|(kind, g)| {
                g.untraced.iter().map(|issue| ForeignClaim {
                    issue: issue.clone(),
                    kind: *kind,
                })
            })
            .collect();
        let expected: Vec<ForeignClaim> = untraced
            .iter()
            .filter(|c| !sibling_traced.contains(&c.issue))
            .cloned()
            .collect();
        let subtracted = untraced.len() - expected.len();
        let traced: BTreeSet<String> = in_progress
            .values()
            .flat_map(|g| g.live.iter().chain(&g.stranded))
            .cloned()
            .collect();
        let overlapped = self.overlapped(project, seen);

        let actions = self.core.handle(event);
        let after = self.core.status(project).unwrap();

        assert_eq!(
            after.held.iter().any(|c| c == FOREIGN_CLAIM_CAUSE),
            !after.foreign_claims.is_empty(),
            "seed {} step {}: {project} Held for foreign-claim exactly when it has Foreign claims",
            self.seed,
            self.step
        );
        if overlapped {
            self.coverage.overlapped_readings += 1;
            if expected != before.foreign_claims {
                self.coverage.overlapped_that_would_change += 1;
            }
            let wrote = actions.iter().find(|a| match a {
                Action::Publish(event) => matches!(
                    **event,
                    events::Event::Held {
                        cause: events::Open::Known(events::HeldCause::ForeignClaim { .. }),
                        ..
                    } | events::Event::ForeignClaimsChanged { .. }
                        | events::Event::HoldEnded {
                            cause: events::Open::Known(events::HoldEndedCause::ForeignClaim { .. }),
                            ..
                        }
                ),
                Action::WriteEvent(record) => matches!(record, Record::ClaimsMatched { .. }),
                _ => false,
            });
            if let Some(record) = wrote {
                self.fail(format!("overlapped reading of {project} wrote {record:?}"));
            }
            if (
                &before.foreign_claims,
                &before.held,
                &before.foreign_claim_hold,
            ) != (
                &after.foreign_claims,
                &after.held,
                &after.foreign_claim_hold,
            ) {
                self.fail(format!(
                    "overlapped reading of {project} changed its Hold: {before:?} became {after:?}"
                ));
            }
        } else {
            self.coverage.clean_readings += 1;
            if after.foreign_claims != expected {
                self.fail(format!(
                    "clean reading of {project} left Foreign claims {:?}, expected {expected:?}",
                    after.foreign_claims
                ));
            }
            if !expected.is_empty() {
                self.coverage.clean_with_foreign += 1;
            }
            if subtracted > 0 {
                self.coverage.sibling_subtractions += 1;
            }
            self.traced.insert(project, traced);
            let was_named = self.named.insert(project, !expected.is_empty());
            if was_named == Some(true) && expected.is_empty() {
                self.cleared_after_named.insert(project);
            }
        }
        actions
    }

    fn take_in(&mut self, action: Action, queue: &mut VecDeque<Event>) {
        match action {
            Action::StartChild { child, project, .. } => {
                if self.named.get(project.as_str()) == Some(&true) {
                    self.fail(format!(
                        "{child:?} started for {project}, whose latest clean reading named a Foreign claim"
                    ));
                }
                self.coverage.starts += 1;
                if self.cleared_after_named.contains(project.as_str()) {
                    self.coverage.starts_after_foreign_cleared += 1;
                }
                self.children.insert(
                    child,
                    Child {
                        project,
                        claimed: None,
                        ended: None,
                    },
                );
                queue.push_back(Event::ChildStarted {
                    child,
                    at: self.now,
                });
            }
            Action::Probe { project } => {
                self.pending.insert(project, self.now);
            }
            Action::BuildBox { project } => queue.push_back(Event::BoxBuilt {
                project,
                result: BoxResult::Passed,
                output: String::new(),
                seconds: 0,
                at: self.now,
            }),
            Action::SetTimer { timer, at } => {
                self.seq += 1;
                self.timers.insert((at, self.seq), timer);
            }
            Action::CheckRuntime { project } => queue.push_back(Event::RuntimeChecked {
                project,
                result: RuntimeCheckResult::Passed,
                at: self.now,
            }),
            Action::WriteEvent(_)
            | Action::Publish(_)
            | Action::Sweep { .. }
            | Action::AbortChild { .. }
            | Action::RemovePause { .. }
            | Action::PauseStuck { .. } => {}
        }
    }

    fn group(&mut self) -> Vec<String> {
        (1..=ISSUES)
            .map(|i| i.to_string())
            .filter(|_| self.rng.chance(12))
            .collect()
    }

    fn demand(&mut self) -> usize {
        if self.rng.chance(70) {
            self.rng.below(3) as usize
        } else {
            0
        }
    }

    fn answer_probe(&mut self) {
        let keys: Vec<String> = self.pending.keys().cloned().collect();
        if keys.is_empty() {
            return;
        }
        let project = keys[self.rng.below(keys.len() as u32) as usize].clone();
        let seen = self.pending.remove(&project).unwrap();
        let at = self.now;
        if self.rng.chance(8) {
            self.send(Event::ProbeFailed {
                project,
                at,
                seen,
                failure: ProbeFailure::Failed {
                    cause: ProbeCause::Undecodable,
                    output: None,
                },
            });
            return;
        }
        let mut in_progress = BTreeMap::new();
        for kind in [Kind::Recover, Kind::Research, Kind::Work] {
            let mut group = InProgress::default();
            let mut taken = BTreeSet::new();
            for (list, issues) in [
                (&mut group.untraced, self.group()),
                (&mut group.live, self.group()),
                (&mut group.stranded, self.group()),
            ] {
                // An issue sits in one list of a kind, as a reading finds it.
                list.extend(issues.into_iter().filter(|i| taken.insert(i.clone())));
            }
            in_progress.insert(kind, group);
        }
        let recover = usize::from(self.rng.chance(20));
        let research = self.demand();
        let work = self.demand();
        let demand = Demand {
            recover,
            research,
            work,
            security: 0,
        };
        self.send(Event::Reading {
            held: Vec::new(),
            held_on_route: 0,
            project,
            at,
            seen,
            demand,
            in_progress,
        });
    }

    fn random_running(&mut self, unclaimed: bool) -> Option<ChildId> {
        let ids: Vec<ChildId> = self
            .children
            .iter()
            .filter(|(_, c)| c.ended.is_none() && (!unclaimed || c.claimed.is_none()))
            .map(|(id, _)| *id)
            .collect();
        (!ids.is_empty()).then(|| ids[self.rng.below(ids.len() as u32) as usize])
    }

    fn step(&mut self) {
        self.step += 1;
        self.now += Duration::from_millis(u64::from(self.rng.below(20_000)));
        match self.rng.below(10) {
            0..=3 => {
                if let Some(((due, _), timer)) = self.timers.pop_first() {
                    self.now = self.now.max(due);
                    let at = self.now;
                    self.send(Event::TimerFired { timer, at });
                }
            }
            4..=5 => self.answer_probe(),
            6..=7 => {
                if let Some(child) = self.random_running(true) {
                    let issue = self.rng.issue();
                    let at = self.now;
                    self.send(Event::ChildClaimed {
                        child,
                        at,
                        subject: Subject::Issue(issue),
                    });
                }
            }
            _ => {
                if let Some(child) = self.random_running(false) {
                    let at = self.now;
                    let claimed = self.children[&child].claimed.is_some();
                    let ending = match (claimed, self.rng.chance(12)) {
                        (_, true) => Ending::Failed,
                        (true, false) => Ending::Complete,
                        (false, false) => Ending::Excused,
                    };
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
}

#[test]
fn no_child_starts_for_a_foreign_claim_and_no_overlapped_reading_changes_a_hold() {
    let mut total = Coverage::default();
    for seed in 1..=SEEDS {
        let mut edge = Edge::new(seed);
        for _ in 0..STEPS {
            edge.step();
        }
        let c = &edge.coverage;
        total.starts += c.starts;
        total.clean_readings += c.clean_readings;
        total.clean_with_foreign += c.clean_with_foreign;
        total.overlapped_readings += c.overlapped_readings;
        total.overlapped_that_would_change += c.overlapped_that_would_change;
        total.sibling_subtractions += c.sibling_subtractions;
        total.starts_after_foreign_cleared += c.starts_after_foreign_cleared;
    }

    // The properties above would pass untested if the runs never reached these cases.
    assert!(total.starts > 1000, "{total:?}");
    assert!(total.clean_with_foreign > 200, "{total:?}");
    assert!(total.overlapped_readings > 200, "{total:?}");
    assert!(total.overlapped_that_would_change > 50, "{total:?}");
    assert!(total.sibling_subtractions > 50, "{total:?}");
    assert!(total.starts_after_foreign_cleared > 50, "{total:?}");
}
