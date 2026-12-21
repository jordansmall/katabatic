//! The scheduling core: events in, actions out. It never waits and never
//! reads a clock; time is a `Duration` since an origin the edge chooses.

use std::collections::HashMap;
use std::time::Duration;

pub struct ProjectConfig {
    pub name: String,
    pub enabled: bool,
}

pub struct Config {
    pub pool_size: usize,
    pub base_interval: Duration,
    pub projects: Vec<ProjectConfig>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Work,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ChildId(pub u64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Demand {
    pub work: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Timer {
    Probe(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectStatus {
    pub running: usize,
    /// `None` while a probe is in flight.
    pub next_probe: Option<Duration>,
}

pub enum Event {
    Reading {
        project: String,
        at: Duration,
        demand: Demand,
    },
    ChildStarted {
        child: ChildId,
        at: Duration,
    },
    ChildClaimed {
        child: ChildId,
        at: Duration,
    },
    ChildEnded {
        child: ChildId,
        at: Duration,
    },
    TimerFired {
        timer: Timer,
        at: Duration,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    StartChild {
        child: ChildId,
        project: String,
        kind: Kind,
        slot: usize,
    },
    Probe {
        project: String,
    },
    SetTimer {
        timer: Timer,
        at: Duration,
    },
}

#[derive(Default)]
struct ProjectState {
    work: usize,
    read_at: Duration,
    next_probe: Option<Duration>,
}

struct Child {
    id: ChildId,
    project: String,
    kind: Kind,
    slot: usize,
    claimed_at: Option<Duration>,
    ended_at: Option<Duration>,
}

pub struct Core {
    base_interval: Duration,
    pool_size: usize,
    children: Vec<Child>,
    projects: HashMap<String, ProjectState>,
    next_child: u64,
}

impl Core {
    pub fn new(config: Config, _at: Duration) -> (Core, Vec<Action>) {
        let probes = config
            .projects
            .iter()
            .filter(|p| p.enabled)
            .map(|p| Action::Probe {
                project: p.name.clone(),
            })
            .collect();
        let projects = config
            .projects
            .iter()
            .filter(|p| p.enabled)
            .map(|p| (p.name.clone(), ProjectState::default()))
            .collect();
        let core = Core {
            base_interval: config.base_interval,
            pool_size: config.pool_size,
            children: Vec::new(),
            projects,
            next_child: 0,
        };
        (core, probes)
    }

    pub fn handle(&mut self, event: Event) -> Vec<Action> {
        match event {
            Event::Reading {
                project,
                at,
                demand,
            } => {
                let next = at + self.base_interval;
                let state = self.projects.entry(project.clone()).or_default();
                if at < state.read_at {
                    return Vec::new();
                }
                state.work = demand.work;
                state.read_at = at;
                state.next_probe = Some(next);
                // An ended Child no reading from here on can count is spent.
                self.children.retain(|c| {
                    c.ended_at.is_none() || c.claimed_at.or(c.ended_at).is_some_and(|t| t > at)
                });
                let mut actions = self.fill(&project);
                actions.push(Action::SetTimer {
                    timer: Timer::Probe(project),
                    at: next,
                });
                actions
            }
            // The core already counted the Child when it emitted StartChild;
            // the edge's start time changes no count.
            Event::ChildStarted { .. } => Vec::new(),
            Event::ChildClaimed { child, at } => {
                if let Some(c) = self.children.iter_mut().find(|c| c.id == child) {
                    // A claim delivered late may still be stamped before the end.
                    if c.ended_at.is_none_or(|ended| at <= ended) {
                        c.claimed_at.get_or_insert(at);
                    }
                }
                Vec::new()
            }
            Event::ChildEnded { child, at } => {
                let Some(c) = self.children.iter_mut().find(|c| c.id == child) else {
                    return Vec::new();
                };
                c.ended_at.get_or_insert(at);
                let project = c.project.clone();
                self.fill(&project)
            }
            Event::TimerFired {
                timer: Timer::Probe(project),
                at,
            } => match self.projects.get_mut(&project) {
                // The core cannot cancel a timer it set, so one from an older reading
                // still fires.
                Some(state) if state.next_probe.is_some_and(|due| at >= due) => {
                    state.next_probe = None;
                    vec![Action::Probe { project }]
                }
                _ => Vec::new(),
            },
        }
    }

    pub fn status(&self, project: &str) -> Option<ProjectStatus> {
        let state = self.projects.get(project)?;
        Some(ProjectStatus {
            running: self.running(project),
            next_probe: state.next_probe,
        })
    }

    fn running(&self, project: &str) -> usize {
        self.children
            .iter()
            .filter(|c| c.project == project && c.ended_at.is_none())
            .count()
    }

    /// The latest reading's count less the Children it could not have seen
    /// as claimed. A Child that claimed after the reading still counts once
    /// it has ended, because the reading counted the issue it took.
    fn remaining(&self, project: &str, kind: Kind) -> usize {
        let state = &self.projects[project];
        let unseen = self
            .children
            .iter()
            .filter(|c| c.project == project && c.kind == kind)
            .filter(|c| {
                c.claimed_at
                    .or(c.ended_at)
                    .is_none_or(|t| t > state.read_at)
            })
            .count();
        state.work.saturating_sub(unseen)
    }

    fn fill(&mut self, project: &str) -> Vec<Action> {
        let mut actions = Vec::new();
        while self.remaining(project, Kind::Work) > 0 {
            let Some(slot) = (0..self.pool_size).find(|s| {
                !self
                    .children
                    .iter()
                    .any(|c| c.ended_at.is_none() && c.slot == *s)
            }) else {
                break;
            };
            let child = ChildId(self.next_child);
            self.next_child += 1;
            self.children.push(Child {
                id: child,
                project: project.to_string(),
                kind: Kind::Work,
                slot,
                claimed_at: None,
                ended_at: None,
            });
            actions.push(Action::StartChild {
                child,
                project: project.to_string(),
                kind: Kind::Work,
                slot,
            });
        }
        actions
    }
}
