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
    next_probe: Option<Duration>,
}

pub struct Core {
    base_interval: Duration,
    slots: Vec<Option<String>>,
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
            slots: (0..config.pool_size).map(|_| None).collect(),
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
                state.work = demand.work;
                state.next_probe = Some(next);
                let mut actions = self.fill(&project);
                actions.push(Action::SetTimer {
                    timer: Timer::Probe(project),
                    at: next,
                });
                actions
            }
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
        self.slots
            .iter()
            .flatten()
            .filter(|p| *p == project)
            .count()
    }

    fn fill(&mut self, project: &str) -> Vec<Action> {
        let mut actions = Vec::new();
        while self.running(project) < self.projects[project].work {
            let Some(slot) = self.slots.iter().position(Option::is_none) else {
                break;
            };
            let child = ChildId(self.next_child);
            self.next_child += 1;
            self.slots[slot] = Some(project.to_string());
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
