use std::time::Duration;

use katabatic::schedule::{Action, Config, Core, Demand, Event, ProjectConfig, Timer};

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn project(name: &str) -> ProjectConfig {
    ProjectConfig {
        name: name.to_string(),
        enabled: true,
    }
}

fn config(pool_size: usize, projects: Vec<ProjectConfig>) -> Config {
    Config {
        pool_size,
        base_interval: secs(60),
        projects,
    }
}

#[test]
fn starting_with_one_enabled_project_probes_it() {
    let (_core, actions) = Core::new(config(2, vec![project("alpha")]), secs(0));

    assert_eq!(
        actions,
        vec![Action::Probe {
            project: "alpha".to_string()
        }]
    );
}

fn starts(actions: &[Action]) -> Vec<(String, usize)> {
    actions
        .iter()
        .filter_map(|a| match a {
            Action::StartChild { project, slot, .. } => Some((project.clone(), *slot)),
            _ => None,
        })
        .collect()
}

fn reading(project: &str, at: Duration, work: usize) -> Event {
    Event::Reading {
        project: project.to_string(),
        at,
        demand: Demand { work },
    }
}

#[test]
fn a_reading_with_more_work_than_the_pool_holds_fills_the_pool_and_no_further() {
    let (mut core, _) = Core::new(config(2, vec![project("alpha")]), secs(0));

    let actions = core.handle(reading("alpha", secs(1), 5));

    assert_eq!(
        starts(&actions),
        vec![("alpha".to_string(), 0), ("alpha".to_string(), 1)]
    );
}

#[test]
fn a_reading_with_less_work_than_free_slots_starts_only_that_many() {
    let (mut core, _) = Core::new(config(4, vec![project("alpha")]), secs(0));

    let actions = core.handle(reading("alpha", secs(1), 1));

    assert_eq!(starts(&actions), vec![("alpha".to_string(), 0)]);
}

#[test]
fn after_a_reading_the_next_probe_is_timed_one_base_interval_on() {
    let (mut core, _) = Core::new(config(2, vec![project("alpha")]), secs(0));

    let actions = core.handle(reading("alpha", secs(10), 0));

    assert!(actions.contains(&Action::SetTimer {
        timer: Timer::Probe("alpha".to_string()),
        at: secs(70),
    }));
    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(70)));
}

#[test]
fn status_counts_the_children_a_reading_started() {
    let (mut core, _) = Core::new(config(3, vec![project("alpha")]), secs(0));
    assert_eq!(core.status("alpha").unwrap().running, 0);

    core.handle(reading("alpha", secs(1), 2));

    assert_eq!(core.status("alpha").unwrap().running, 2);
}
