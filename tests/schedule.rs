use std::time::Duration;

use katabatic::schedule::{Action, ChildId, Config, Core, Demand, Event, ProjectConfig, Timer};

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

fn started(actions: &[Action]) -> Vec<ChildId> {
    actions
        .iter()
        .filter_map(|a| match a {
            Action::StartChild { child, .. } => Some(*child),
            _ => None,
        })
        .collect()
}

#[test]
fn a_child_started_and_not_yet_claimed_counts_against_the_pool() {
    let (mut core, _) = Core::new(config(2, vec![project("alpha")]), secs(0));
    let children = started(&core.handle(reading("alpha", secs(1), 2)));

    for child in children {
        core.handle(Event::ChildStarted { child, at: secs(2) });
    }

    // Demand beyond the two unclaimed Children remains, so only the full Pool holds it back.
    let actions = core.handle(reading("alpha", secs(61), 5));

    assert_eq!(starts(&actions), vec![]);
    assert_eq!(core.status("alpha").unwrap().running, 2);
}

#[test]
fn a_reading_after_the_started_children_claimed_counts_only_what_is_left() {
    let (mut core, _) = Core::new(config(4, vec![project("alpha")]), secs(0));
    let children = started(&core.handle(reading("alpha", secs(1), 2)));
    for (n, child) in children.into_iter().enumerate() {
        core.handle(Event::ChildClaimed {
            child,
            at: secs(2 + n as u64),
        });
    }

    let actions = core.handle(reading("alpha", secs(5), 1));

    assert_eq!(starts(&actions).len(), 1);
}

#[test]
fn a_second_reading_while_started_children_are_unclaimed_starts_nothing_more() {
    let (mut core, _) = Core::new(config(4, vec![project("alpha")]), secs(0));
    core.handle(reading("alpha", secs(1), 2));

    let actions = core.handle(reading("alpha", secs(61), 2));

    assert_eq!(starts(&actions), vec![]);
}

#[test]
fn a_childs_exit_frees_its_slot_and_the_slot_is_filled_while_demand_remains() {
    let (mut core, _) = Core::new(config(1, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 3)))[0];
    core.handle(Event::ChildClaimed {
        child: first,
        at: secs(2),
    });

    let actions = core.handle(Event::ChildEnded {
        child: first,
        at: secs(3),
    });

    assert_eq!(starts(&actions), vec![("alpha".to_string(), 0)]);
}

#[test]
fn a_childs_exit_with_the_demand_used_up_starts_nothing() {
    let (mut core, _) = Core::new(config(2, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(Event::ChildClaimed {
        child: first,
        at: secs(3),
    });

    let actions = core.handle(Event::ChildEnded {
        child: first,
        at: secs(4),
    });

    assert_eq!(starts(&actions), vec![]);
    assert_eq!(core.status("alpha").unwrap().running, 0);
}

#[test]
fn a_child_claimed_after_a_reading_still_counts_once_it_has_ended() {
    let (mut core, _) = Core::new(config(2, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(Event::ChildClaimed {
        child: first,
        at: secs(3),
    });
    core.handle(Event::ChildEnded {
        child: first,
        at: secs(4),
    });

    let actions = core.handle(reading("alpha", secs(2), 1));

    assert_eq!(starts(&actions), vec![]);
}

#[test]
fn a_reading_older_than_the_latest_one_starts_nothing() {
    let (mut core, _) = Core::new(config(4, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(Event::ChildClaimed {
        child: first,
        at: secs(3),
    });
    core.handle(Event::ChildEnded {
        child: first,
        at: secs(4),
    });
    core.handle(reading("alpha", secs(10), 0));

    let actions = core.handle(reading("alpha", secs(2), 1));

    assert_eq!(actions, vec![]);
    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(70)));
}

#[test]
fn a_fired_probe_timer_runs_a_probe_and_the_status_shows_it_in_flight() {
    let (mut core, _) = Core::new(config(2, vec![project("alpha")]), secs(0));
    core.handle(reading("alpha", secs(1), 0));

    let actions = core.handle(Event::TimerFired {
        timer: Timer::Probe("alpha".to_string()),
        at: secs(61),
    });

    assert_eq!(
        actions,
        vec![Action::Probe {
            project: "alpha".to_string()
        }]
    );
    assert_eq!(core.status("alpha").unwrap().next_probe, None);
}

#[test]
fn a_probe_timer_set_by_an_older_reading_does_nothing() {
    let (mut core, _) = Core::new(config(2, vec![project("alpha")]), secs(0));
    core.handle(reading("alpha", secs(1), 0));
    core.handle(reading("alpha", secs(4), 0));

    let stale = core.handle(Event::TimerFired {
        timer: Timer::Probe("alpha".to_string()),
        at: secs(61),
    });

    assert_eq!(stale, vec![]);
    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(64)));

    let due = core.handle(Event::TimerFired {
        timer: Timer::Probe("alpha".to_string()),
        at: secs(64),
    });

    assert_eq!(
        due,
        vec![Action::Probe {
            project: "alpha".to_string()
        }]
    );
}

#[test]
fn a_probe_timer_firing_while_a_probe_is_in_flight_does_nothing() {
    let (mut core, _) = Core::new(config(2, vec![project("alpha")]), secs(0));
    core.handle(reading("alpha", secs(1), 0));
    let fire = || Event::TimerFired {
        timer: Timer::Probe("alpha".to_string()),
        at: secs(61),
    };
    core.handle(fire());

    assert_eq!(core.handle(fire()), vec![]);
}

#[test]
fn a_repeated_end_report_keeps_the_childs_first_exit_time() {
    let (mut core, _) = Core::new(config(2, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    for at in [4, 9] {
        core.handle(Event::ChildEnded {
            child: first,
            at: secs(at),
        });
    }

    let actions = core.handle(reading("alpha", secs(6), 1));

    assert_eq!(starts(&actions).len(), 1);
}

#[test]
fn a_claim_stamped_after_the_childs_end_is_ignored() {
    let (mut core, _) = Core::new(config(2, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(Event::ChildEnded {
        child: first,
        at: secs(4),
    });
    core.handle(Event::ChildClaimed {
        child: first,
        at: secs(6),
    });

    let actions = core.handle(reading("alpha", secs(5), 1));

    assert_eq!(starts(&actions).len(), 1);
}
