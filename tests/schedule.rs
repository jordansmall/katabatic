use std::collections::BTreeMap;
use std::time::Duration;

use katabatic::awake::Zone;
use katabatic::description::{Span, TimeOfDay};
use katabatic::events;
use katabatic::requests::{self, Origin, Refusal, Request};
use katabatic::schedule::{
    Action, BOX_CAUSE, BoxBuild, BoxResult, ChildEnd, ChildExit, ChildId, Config, Core, Demand,
    Ending, Event, ForeignClaim, ForeignClaimHistory, Handed, InProgress, Kind,
    MODEL_ACCOUNT_CAUSE, Matched, Pause, ProbeCause, ProbeFailure, ProjectConfig, ProjectStatus,
    Record, RecoverOutcome, Removal, RuntimeCheckResult, SettleNote, Settled, Source,
    StateDirectory, Timer, Unclaimed, WaitingChild,
};
use katabatic::subject::Subject;

struct Fixed(u32);

impl Source for Fixed {
    fn draw(&mut self) -> u32 {
        self.0
    }
}

fn core_at(config: Config, at: Duration) -> (Core, Vec<Action>) {
    core_drawing(config, at, Fixed(0))
}

fn core_drawing(
    config: Config,
    at: Duration,
    source: impl Source + 'static,
) -> (Core, Vec<Action>) {
    built(Core::new(config, at, Box::new(source), Vec::new()), at)
}

fn core_handed(config: Config, at: Duration, handed: Vec<Handed>) -> (Core, Vec<Action>) {
    built(Core::new(config, at, Box::new(Fixed(0)), handed), at)
}

/// Most stories are not about the Runtime or the Box: a started core has every Project's check
/// and then its build pass at once, and their actions are left out of what it returned.
fn built((mut core, first): (Core, Vec<Action>), at: Duration) -> (Core, Vec<Action>) {
    let actions = passing_builds(&mut core, first, at);
    (core, actions)
}

/// Answers each asked check and build with a pass, and those the passes ask for in turn,
/// returning every action but the Box's own and the Runtime check's.
fn passing_builds(core: &mut Core, first: Vec<Action>, at: Duration) -> Vec<Action> {
    let mut actions = Vec::new();
    let mut pending = first;
    while !pending.is_empty() {
        let mut next = Vec::new();
        for action in pending {
            match action {
                Action::CheckRuntime { project } => next.extend(core.handle(runtime_checked(
                    &project,
                    RuntimeCheckResult::Passed,
                    at,
                ))),
                Action::BuildBox { project } => {
                    next.extend(core.handle(box_built(&project, BoxResult::Passed, at)))
                }
                other if is_box_action(&other) => {}
                // Nor the Runtime check's timer, which these stories are not about.
                Action::SetTimer {
                    timer: Timer::RuntimeCheck(_),
                    ..
                } => {}
                other => actions.push(other),
            }
        }
        pending = next;
    }
    actions
}

fn is_box_action(action: &Action) -> bool {
    is_box_built(action)
        || is_box_held(action)
        || is_box_hold_ended(action)
        || matches!(
            action,
            Action::BuildBox { .. }
                | Action::SetTimer {
                    timer: Timer::BoxBuild(_),
                    ..
                }
        )
}

/// A configuration taken in with every newly enabled Project's build passing at once.
fn configured(core: &mut Core, config: Config, at: Duration) -> Vec<Action> {
    let first = core.handle(Event::Configured { config, at });
    passing_builds(core, first, at)
}

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn project(name: &str) -> ProjectConfig {
    ProjectConfig {
        route: String::new(),
        name: name.to_string(),
        scope: name.to_string(),
        tracker: "github".to_string(),
        enabled: true,
        has_pull_requests: true,
        weight: 1,
        cap: None,
        idle_ceiling: None,
        model_acct: None,
        awake_window: Vec::new(),
    }
}

fn config(pool_size: usize, projects: Vec<ProjectConfig>) -> Config {
    Config {
        pool_size,
        base_interval: secs(60),
        idle_ceiling: secs(600),
        backing_off_ceiling: secs(300),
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
        projects,
    }
}

/// A base interval short against the seconds that stories space their failures by, so the
/// gap a failure leaves before the next start is over by the time the story's next event comes.
fn short_gap(config: Config) -> Config {
    Config {
        base_interval: secs(1),
        ..config
    }
}

fn short_gap_config(pool_size: usize, projects: Vec<ProjectConfig>) -> Config {
    short_gap(config(pool_size, projects))
}

#[test]
fn starting_with_one_enabled_project_probes_it() {
    let (_core, actions) = core_at(config(2, vec![project("alpha")]), secs(0));

    assert_eq!(
        actions,
        vec![
            Action::Probe {
                project: "alpha".to_string()
            },
            sweep_timer("alpha", secs(600)),
        ]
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
    reading_of(
        project,
        at,
        Demand {
            recover: 0,
            research: 0,
            work,
            security: 0,
        },
    )
}

fn reading_of(project: &str, at: Duration, demand: Demand) -> Event {
    reading_seen(project, at, at, demand)
}

fn reading_seen(project: &str, at: Duration, seen: Duration, demand: Demand) -> Event {
    Event::Reading {
        held: Vec::new(),
        held_on_route: 0,
        project: project.to_string(),
        at,
        seen,
        demand,
        in_progress: BTreeMap::new(),
    }
}

fn reading_with(
    project: &str,
    at: Duration,
    work: usize,
    in_progress: Vec<(Kind, InProgress)>,
) -> Event {
    Event::Reading {
        held: Vec::new(),
        held_on_route: 0,
        project: project.to_string(),
        at,
        seen: at,
        demand: Demand {
            recover: 0,
            research: 0,
            work,
            security: 0,
        },
        in_progress: in_progress.into_iter().collect(),
    }
}

fn untraced(issues: &[&str]) -> InProgress {
    InProgress {
        untraced: issues.iter().map(|i| i.to_string()).collect(),
        ..InProgress::default()
    }
}

fn held(project: &str, cause: &str, at: Duration) -> Event {
    Event::Held {
        project: project.to_string(),
        cause: cause.to_string(),
        at,
    }
}

#[test]
fn a_stale_reading_leaves_the_named_stranded_claims_unchanged() {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));
    let reading_seen_naming = |at, seen, issue| Event::Reading {
        held: Vec::new(),
        held_on_route: 0,
        project: "alpha".into(),
        at,
        seen,
        demand: Demand {
            recover: 0,
            research: 0,
            work: 0,
            security: 0,
        },
        in_progress: BTreeMap::from([(Kind::Work, stranded_group(&[issue]))]),
    };
    core.handle(reading_seen_naming(secs(10), secs(5), "5"));
    assert_eq!(stranded_issues(&core), vec!["5".to_string()]);

    let stale = core.handle(reading_seen_naming(secs(12), secs(3), "6"));

    assert_eq!(stranded_issues(&core), vec!["5".to_string()]);
    assert_eq!(written(&stale), vec![]);
}

#[test]
fn stranded_claims_sort_by_issue_text_then_kind_and_repeat_an_issue_once_per_kind() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(reading_with(
        "alpha",
        secs(1),
        0,
        vec![
            (Kind::Research, stranded_group(&["5", "10"])),
            (Kind::Work, stranded_group(&["5", "7"])),
        ],
    ));

    let claims: Vec<(String, Kind)> = core
        .status("alpha")
        .unwrap()
        .stranded_claims
        .into_iter()
        .map(|c| (c.issue, c.kind))
        .collect();

    assert_eq!(
        claims,
        vec![
            ("10".to_string(), Kind::Research),
            ("5".to_string(), Kind::Research),
            ("5".to_string(), Kind::Work),
            ("7".to_string(), Kind::Work),
        ]
    );
}

#[test]
fn disabling_a_project_drops_its_stranded_claims_while_a_child_still_runs() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let children = started(&core.handle(reading_with(
        "alpha",
        secs(1),
        1,
        vec![(Kind::Work, stranded_group(&["5"]))],
    )));
    assert_eq!(children.len(), 1);
    assert_eq!(stranded_issues(&core), vec!["5".to_string()]);
    core.handle(Event::Configured {
        config: config(2, vec![disabled("alpha")]),
        at: secs(2),
    });

    let status = core.status("alpha").unwrap();
    assert_eq!(status.running, 1);
    assert_eq!(status.stranded_claims, vec![]);
}

fn hold_ended(project: &str, cause: &str, at: Duration) -> Event {
    Event::HoldEnded {
        project: project.to_string(),
        cause: cause.to_string(),
        at,
    }
}

fn disabled(name: &str) -> ProjectConfig {
    ProjectConfig {
        route: String::new(),
        name: name.to_string(),
        scope: name.to_string(),
        tracker: "github".to_string(),
        enabled: false,
        has_pull_requests: true,
        weight: 1,
        cap: None,
        idle_ceiling: None,
        model_acct: None,
        awake_window: Vec::new(),
    }
}

/// The kind of each Child the actions start, in order.
fn kinds(actions: &[Action]) -> Vec<Kind> {
    actions
        .iter()
        .filter_map(|a| match a {
            Action::StartChild { kind, .. } => Some(*kind),
            _ => None,
        })
        .collect()
}

#[test]
fn a_reading_with_more_work_than_the_pool_holds_fills_the_pool_and_no_further() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    let first = core.handle(reading("alpha", secs(1), 5));
    let actions = claiming_each(&mut core, first, secs(2));

    assert_eq!(
        starts(&actions),
        vec![("alpha".to_string(), 0), ("alpha".to_string(), 1)]
    );
}

#[test]
fn a_reading_with_less_work_than_free_slots_starts_only_that_many() {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));

    let actions = core.handle(reading("alpha", secs(1), 1));

    assert_eq!(starts(&actions), vec![("alpha".to_string(), 0)]);
}

#[test]
fn after_a_reading_the_next_probe_is_timed_one_base_interval_on() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    let actions = core.handle(reading("alpha", secs(10), 0));

    assert!(actions.contains(&Action::SetTimer {
        timer: Timer::Probe("alpha".to_string()),
        at: secs(70),
    }));
    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(70)));
}

#[test]
fn a_probe_after_a_reading_waits_a_quarter_longer_at_the_largest_draw() {
    let (mut core, _) = core_drawing(config(2, vec![project("alpha")]), secs(0), Fixed(u32::MAX));

    let actions = core.handle(reading("alpha", secs(10), 0));

    assert!(actions.contains(&Action::SetTimer {
        timer: Timer::Probe("alpha".to_string()),
        at: secs(85),
    }));
    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(85)));
}

#[test]
fn an_endless_wait_stays_endless_at_the_largest_draw() {
    let mut endless = config(2, vec![project("alpha")]);
    endless.base_interval = Duration::MAX;
    let (mut core, _) = core_drawing(endless, secs(0), Fixed(u32::MAX));

    let actions = core.handle(reading("alpha", secs(10), 0));

    assert!(actions.contains(&Action::SetTimer {
        timer: Timer::Probe("alpha".to_string()),
        at: Duration::MAX,
    }));
}

#[test]
fn a_reading_stamped_near_the_end_of_time_times_the_next_probe_at_the_end_of_time() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    let actions = core.handle(reading("alpha", Duration::MAX - secs(1), 0));

    assert!(actions.contains(&Action::SetTimer {
        timer: Timer::Probe("alpha".to_string()),
        at: Duration::MAX,
    }));
}

#[test]
fn status_counts_the_children_a_reading_started() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    assert_eq!(core.status("alpha").unwrap().running, 0);

    let first = core.handle(reading("alpha", secs(1), 2));
    claiming_each(&mut core, first, secs(2));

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

/// Claims each Child as it starts, so the next may start, until none follows.
/// Returns every action taken, `actions` included.
fn claiming_each(core: &mut Core, mut actions: Vec<Action>, from: Duration) -> Vec<Action> {
    let mut at = from;
    let mut latest = actions.clone();
    while let Some(&child) = started(&latest).first() {
        latest = core.handle(Event::ChildClaimed {
            subject: Subject::Issue("1".into()),
            child,
            at,
        });
        at += secs(1);
        actions.extend(latest.clone());
    }
    actions
}

#[test]
fn a_child_started_and_not_yet_claimed_counts_against_the_pool() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 2)))[0];
    let second = started(&core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first,
        at: secs(2),
    }))[0];

    for child in [first, second] {
        core.handle(Event::ChildStarted { child, at: secs(3) });
    }

    // The second Child's turn has expired, so only the full Pool can hold the next start back.
    core.handle(turn_timer(second, 122));

    // Demand beyond the two started Children remains.
    let actions = core.handle(reading("alpha", secs(130), 5));

    assert_eq!(starts(&actions), vec![]);
    assert_eq!(core.status("alpha").unwrap().running, 2);
}

#[test]
fn a_reading_after_the_started_children_claimed_counts_only_what_is_left() {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));
    let first = core.handle(reading("alpha", secs(1), 2));
    claiming_each(&mut core, first, secs(2));

    let actions = core.handle(reading("alpha", secs(5), 1));

    assert_eq!(starts(&actions).len(), 1);
}

#[test]
fn a_second_reading_while_started_children_are_unclaimed_starts_nothing_more() {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));
    core.handle(reading("alpha", secs(1), 2));

    let actions = core.handle(reading("alpha", secs(61), 2));

    assert_eq!(starts(&actions), vec![]);
}

#[test]
fn a_childs_exit_frees_its_slot_and_the_slot_is_filled_while_demand_remains() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 3)))[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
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
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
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
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first,
        at: secs(3),
    });
    core.handle(Event::ChildEnded {
        child: first,
        at: secs(4),
    });

    // Taken at 2 but delivered after the claim (3) and the end (4).
    let actions = core.handle(reading("alpha", secs(2), 1));

    assert_eq!(starts(&actions), vec![]);
}

#[test]
fn a_reading_older_than_the_latest_one_starts_nothing() {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first,
        at: secs(3),
    });
    core.handle(Event::ChildEnded {
        child: first,
        at: secs(4),
    });
    core.handle(reading("alpha", secs(10), 0));

    let actions = core.handle(reading("alpha", secs(2), 1));

    assert_eq!(without_changes(actions), vec![]);
    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(70)));
}

#[test]
fn a_fired_probe_timer_runs_a_probe_and_the_status_shows_it_in_flight() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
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
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(reading("alpha", secs(1), 0));
    core.handle(reading("alpha", secs(4), 0));

    let stale = core.handle(Event::TimerFired {
        timer: Timer::Probe("alpha".to_string()),
        at: secs(61),
    });

    assert_eq!(stale, vec![]);
    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(124)));

    let due = core.handle(Event::TimerFired {
        timer: Timer::Probe("alpha".to_string()),
        at: secs(124),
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
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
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
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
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
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(Event::ChildEnded {
        child: first,
        at: secs(4),
    });
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first,
        at: secs(6),
    });

    let actions = core.handle(reading("alpha", secs(5), 1));

    assert_eq!(starts(&actions).len(), 1);
}

#[test]
fn a_raised_pool_size_starts_children_into_the_new_slots_when_the_configuration_is_taken_in() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let first = core.handle(reading("alpha", secs(1), 5));
    claiming_each(&mut core, first, secs(2));

    let raised = core.handle(Event::Configured {
        config: config(4, vec![project("alpha")]),
        at: secs(10),
    });
    let actions = claiming_each(&mut core, raised, secs(11));

    assert_eq!(
        starts(&actions),
        vec![("alpha".to_string(), 2), ("alpha".to_string(), 3)]
    );
    assert!(
        actions.contains(&Action::Publish(Box::new(events::Event::PoolResized {
            from: 2,
            to: 4
        })))
    );
}

#[test]
fn a_lowered_pool_size_stops_no_child_and_starts_none_until_running_children_are_below_it() {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));
    let first = core.handle(reading("alpha", secs(1), 10));
    let children = started(&claiming_each(&mut core, first, secs(2)));
    let lowered = core.handle(Event::Configured {
        config: config(2, vec![project("alpha")]),
        at: secs(10),
    });
    assert_eq!(starts(&lowered), vec![]);
    let mut end = |child, at| {
        starts(&core.handle(Event::ChildEnded {
            child,
            at: secs(at),
        }))
    };

    assert_eq!(end(children[0], 3), vec![]);
    assert_eq!(end(children[1], 4), vec![]);
    assert_eq!(end(children[2], 5).len(), 1);
}

#[test]
fn a_project_with_a_cap_runs_no_more_children_than_it_however_free_the_pool_is() {
    let capped = ProjectConfig {
        cap: Some(2),
        ..project("alpha")
    };
    let (mut core, _) = core_at(config(6, vec![capped]), secs(0));

    let first = core.handle(reading("alpha", secs(1), 10));
    let actions = claiming_each(&mut core, first, secs(2));

    assert_eq!(
        starts(&actions),
        vec![("alpha".to_string(), 0), ("alpha".to_string(), 1)]
    );
    assert_eq!(core.status("alpha").unwrap().running, 2);
}

#[test]
fn a_child_started_and_not_yet_claimed_counts_against_its_projects_cap() {
    let capped = ProjectConfig {
        cap: Some(1),
        ..project("alpha")
    };
    let (mut core, _) = core_at(config(4, vec![capped]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(10), 3)))[0];

    // The turn passes on and a Slot is free, but the unclaimed Child still counts.
    let actions = expires(&mut core, first, 130);

    assert_eq!(starts(&actions), vec![]);
    assert_eq!(core.status("alpha").unwrap().running, 1);
}

#[test]
fn a_lowered_cap_stops_no_child_and_starts_none_until_running_children_are_below_it() {
    let capped = |cap| ProjectConfig {
        cap: Some(cap),
        ..project("alpha")
    };
    let (mut core, _) = core_at(config(6, vec![capped(3)]), secs(0));
    let first = core.handle(reading("alpha", secs(1), 10));
    let children = started(&claiming_each(&mut core, first, secs(2)));
    assert_eq!(children.len(), 3);
    let lowered = core.handle(Event::Configured {
        config: config(6, vec![capped(1)]),
        at: secs(10),
    });
    assert_eq!(starts(&lowered), vec![]);
    let mut end = |child, at| {
        starts(&core.handle(Event::ChildEnded {
            child,
            at: secs(at),
        }))
    };

    assert_eq!(end(children[0], 11), vec![]);
    assert_eq!(end(children[1], 12), vec![]);
    assert_eq!(end(children[2], 13).len(), 1);
}

#[test]
fn a_project_with_a_cap_of_one_runs_recover_research_and_work_one_at_a_time_in_that_order() {
    let capped = ProjectConfig {
        cap: Some(1),
        ..project("alpha")
    };
    let (mut core, _) = core_at(config(4, vec![capped]), secs(0));
    let demand = Demand {
        recover: 1,
        research: 1,
        work: 1,
        security: 0,
    };
    let first = without_changes(core.handle(reading_of("alpha", secs(1), demand)));
    let mut kinds = Vec::new();
    let mut latest = first;
    let mut at = 2;
    while let [Action::StartChild { child, kind, .. }, ..] = latest[..] {
        kinds.push(kind);
        let claimed = core.handle(Event::ChildClaimed {
            child,
            at: secs(at),
            subject: Subject::Issue(at.to_string()),
        });
        assert_eq!(starts(&claimed), vec![]);
        latest = core.handle(Event::ChildEnded {
            child,
            at: secs(at + 1),
        });
        at += 2;
    }

    assert_eq!(kinds, vec![Kind::Recover, Kind::Research, Kind::Work]);
}

#[test]
fn a_disabled_project_is_never_probed_and_never_started_for() {
    let disabled = ProjectConfig {
        route: String::new(),
        name: "beta".to_string(),
        scope: "beta".to_string(),
        tracker: "github".to_string(),
        enabled: false,
        has_pull_requests: true,
        weight: 1,
        cap: None,
        idle_ceiling: None,
        model_acct: None,
        awake_window: Vec::new(),
    };
    let (mut core, boot) = core_at(config(2, vec![disabled]), secs(0));
    assert_eq!(boot, vec![]);

    let read = core.handle(reading("beta", secs(1), 3));
    let fired = core.handle(Event::TimerFired {
        timer: Timer::Probe("beta".to_string()),
        at: secs(61),
    });

    assert_eq!(without_changes(read), vec![]);
    assert_eq!(fired, vec![]);
}

#[test]
fn each_started_child_is_followed_by_its_record() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    let actions = without_changes(core.handle(reading("alpha", secs(1), 1)));

    let Action::StartChild {
        child,
        project,
        kind,
        slot,
    } = actions[0].clone()
    else {
        panic!("expected a start first, got {actions:?}");
    };
    assert_eq!(
        actions[1],
        Action::WriteEvent(Record::ChildStarted {
            child,
            project,
            kind,
            slot
        })
    );
}

#[test]
fn another_projects_reading_does_not_forget_a_child_its_own_latest_reading_predates() {
    let two = || config(4, vec![project("alpha"), project("beta")]);
    let (mut core, _) = core_at(two(), secs(0));
    let b = started(&core.handle(reading("beta", secs(3), 1)))[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: b,
        at: secs(5),
    });
    core.handle(Event::ChildEnded {
        child: b,
        at: secs(6),
    });
    core.handle(reading("alpha", secs(10), 0));

    let actions = core.handle(Event::Configured {
        config: two(),
        at: secs(11),
    });

    assert_eq!(starts(&actions), vec![]);
}

#[test]
fn a_project_enabled_by_a_new_configuration_is_probed() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    let actions = configured(
        &mut core,
        config(2, vec![project("alpha"), project("beta")]),
        secs(5),
    );

    assert_eq!(
        actions,
        vec![
            Action::Probe {
                project: "beta".to_string()
            },
            sweep_timer("beta", secs(605)),
        ]
    );
}

#[test]
fn a_project_disabled_by_a_new_configuration_is_no_longer_probed_or_started_for() {
    let disabled = ProjectConfig {
        route: String::new(),
        name: "alpha".to_string(),
        scope: "alpha".to_string(),
        tracker: "github".to_string(),
        enabled: false,
        has_pull_requests: true,
        weight: 1,
        cap: None,
        idle_ceiling: None,
        model_acct: None,
        awake_window: Vec::new(),
    };
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(reading("alpha", secs(1), 1));
    let reconfigured = core.handle(Event::Configured {
        config: config(4, vec![disabled]),
        at: secs(2),
    });

    let read = core.handle(reading("alpha", secs(3), 5));
    let fired = core.handle(Event::TimerFired {
        timer: Timer::Probe("alpha".to_string()),
        at: secs(61),
    });

    assert_eq!(starts(&reconfigured), vec![]);
    assert_eq!(without_changes(read), vec![]);
    assert_eq!(fired, vec![]);
}

#[test]
fn a_child_of_a_disabled_project_keeps_running_and_its_exit_starts_nothing() {
    let disabled = ProjectConfig {
        route: String::new(),
        name: "alpha".to_string(),
        scope: "alpha".to_string(),
        tracker: "github".to_string(),
        enabled: false,
        has_pull_requests: true,
        weight: 1,
        cap: None,
        idle_ceiling: None,
        model_acct: None,
        awake_window: Vec::new(),
    };
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 3)))[0];
    core.handle(Event::Configured {
        config: config(2, vec![disabled]),
        at: secs(2),
    });

    let actions = core.handle(Event::ChildEnded {
        child: first,
        at: secs(3),
    });

    assert_eq!(actions, vec![]);
}

#[test]
fn a_disabled_project_reports_its_running_children_until_none_run() {
    let disabled = ProjectConfig {
        route: String::new(),
        name: "alpha".to_string(),
        scope: "alpha".to_string(),
        tracker: "github".to_string(),
        enabled: false,
        has_pull_requests: true,
        weight: 1,
        cap: None,
        idle_ceiling: None,
        model_acct: None,
        awake_window: Vec::new(),
    };
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(Event::Configured {
        config: config(2, vec![disabled]),
        at: secs(2),
    });

    assert_eq!(
        core.status("alpha"),
        Some(ProjectStatus {
            pause: None,
            demand: Some(demand_of(0, 1, 0)),
            external_blockers: vec![],
            held_on_route: 0,
            running: 1,
            held: vec![],
            asleep: false,
            foreign_claims: vec![],
            foreign_claim_hold: None,
            stranded_claims: vec![],
            next_probe: None,
            probe_interval: None,
            probe_failing: false,
            sweep_failing: false,
            empty_exits: 0,
            failures: 0,
            backing_off: false,
            next_trial: None,
            last_box_build: None,
            next_box_build: None,
            last_runtime_check: Some(secs(0)),
            runtime_hold: None,
            credentials_hold: None,
            waiting: vec![],
            weight: None,
            cap: None,
        })
    );

    core.handle(Event::ChildEnded {
        child: first,
        at: secs(3),
    });

    assert_eq!(core.status("alpha"), None);
}

#[test]
fn a_reading_taken_before_a_project_was_disabled_and_re_enabled_starts_nothing() {
    let disabled = ProjectConfig {
        route: String::new(),
        name: "alpha".to_string(),
        scope: "alpha".to_string(),
        tracker: "github".to_string(),
        enabled: false,
        has_pull_requests: true,
        weight: 1,
        cap: None,
        idle_ceiling: None,
        model_acct: None,
        awake_window: Vec::new(),
    };
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first,
        at: secs(3),
    });
    core.handle(Event::ChildEnded {
        child: first,
        at: secs(4),
    });
    core.handle(reading("alpha", secs(10), 0));
    core.handle(Event::Configured {
        config: config(4, vec![disabled]),
        at: secs(11),
    });
    core.handle(Event::Configured {
        config: config(4, vec![project("alpha")]),
        at: secs(12),
    });

    let late = core.handle(reading("alpha", secs(2), 1));

    assert_eq!(starts(&late), vec![]);
}

#[test]
fn a_reading_taken_before_the_core_started_starts_nothing() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(10));

    let actions = core.handle(reading("alpha", secs(5), 1));

    assert_eq!(without_changes(actions), vec![]);
}

#[test]
fn a_project_listed_twice_in_one_configuration_is_probed_once() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    let actions = configured(
        &mut core,
        config(2, vec![project("alpha"), project("beta"), project("beta")]),
        secs(5),
    );

    assert_eq!(
        actions,
        vec![
            Action::Probe {
                project: "beta".to_string()
            },
            sweep_timer("beta", secs(605)),
        ]
    );
}

#[test]
fn a_project_listed_twice_at_start_is_probed_once() {
    let (_, actions) = core_at(config(2, vec![project("alpha"), project("alpha")]), secs(0));

    assert_eq!(
        actions,
        vec![
            Action::Probe {
                project: "alpha".to_string()
            },
            sweep_timer("alpha", secs(600)),
        ]
    );
}

#[test]
fn a_childs_exit_frees_its_slot_for_another_project_once_its_own_is_disabled() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    configured(
        &mut core,
        config(
            1,
            vec![
                ProjectConfig {
                    route: String::new(),
                    name: "alpha".to_string(),
                    scope: "alpha".to_string(),
                    tracker: "github".to_string(),
                    enabled: false,
                    has_pull_requests: true,
                    weight: 1,
                    cap: None,
                    idle_ceiling: None,
                    model_acct: None,
                    awake_window: Vec::new(),
                },
                project("beta"),
            ],
        ),
        secs(2),
    );
    let full = core.handle(reading("beta", secs(3), 3));
    assert_eq!(starts(&full), vec![]);

    let actions = core.handle(Event::ChildEnded {
        child: first,
        at: secs(4),
    });

    assert_eq!(starts(&actions), vec![("beta".to_string(), 0)]);
}

#[test]
fn a_claim_delivered_after_a_later_reading_starts_the_child_the_reading_was_waiting_on() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    let waiting = core.handle(reading("alpha", secs(6), 1));
    assert_eq!(starts(&waiting), vec![]);

    let actions = core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first,
        at: secs(4),
    });

    assert_eq!(starts(&actions), vec![("alpha".to_string(), 1)]);
}

#[test]
fn with_several_free_slots_one_child_is_started_and_the_next_only_when_it_claims() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));

    let first = started(&core.handle(reading("alpha", secs(1), 3)));
    assert_eq!(first.len(), 1);

    let second = started(&core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first[0],
        at: secs(5),
    }));
    assert_eq!(second.len(), 1);
}

#[test]
fn two_equal_projects_alternate_starts_in_a_pool_of_one() {
    let (mut core, _) = core_at(config(1, vec![project("alpha"), project("beta")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 5)))[0];
    core.handle(reading("beta", secs(2), 5));
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first,
        at: secs(3),
    });

    let after_alpha = core.handle(Event::ChildEnded {
        child: first,
        at: secs(4),
    });
    assert_eq!(starts(&after_alpha), vec![("beta".to_string(), 0)]);
    let second = started(&after_alpha)[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: second,
        at: secs(5),
    });

    let after_beta = core.handle(Event::ChildEnded {
        child: second,
        at: secs(6),
    });

    assert_eq!(starts(&after_beta), vec![("alpha".to_string(), 0)]);
    let third = started(&after_beta)[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: third,
        at: secs(7),
    });

    let after_alpha_again = core.handle(Event::ChildEnded {
        child: third,
        at: secs(8),
    });

    assert_eq!(starts(&after_alpha_again), vec![("beta".to_string(), 0)]);
}

#[test]
fn a_project_disabled_and_enabled_again_keeps_its_last_start_when_shares_tie() {
    let (mut core, _) = core_at(config(1, vec![project("alpha"), project("beta")]), secs(0));
    let a1 = started(&core.handle(reading("alpha", secs(1), 5)))[0];
    core.handle(reading("beta", secs(2), 5));
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: a1,
        at: secs(3),
    });
    let b1 = started(&core.handle(Event::ChildEnded {
        child: a1,
        at: secs(4),
    }))[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: b1,
        at: secs(5),
    });
    // Alpha started at 1, beta at 4; this start of alpha's, at 6, is the latest.
    let a2 = started(&core.handle(Event::ChildEnded {
        child: b1,
        at: secs(6),
    }))[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: a2,
        at: secs(7),
    });
    core.handle(Event::Configured {
        config: config(1, vec![disabled("alpha"), project("beta")]),
        at: secs(8),
    });
    core.handle(Event::Configured {
        config: config(1, vec![project("alpha"), project("beta")]),
        at: secs(9),
    });
    core.handle(reading("alpha", secs(10), 5));
    core.handle(reading("beta", secs(11), 5));

    let actions = core.handle(Event::ChildEnded {
        child: a2,
        at: secs(12),
    });

    assert_eq!(starts(&actions), vec![("beta".to_string(), 0)]);
}

#[test]
fn of_two_projects_with_nothing_running_the_one_that_never_started_goes_first() {
    let (mut core, _) = core_at(config(1, vec![project("alpha"), project("beta")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 5)))[0];
    core.handle(reading("beta", secs(2), 5));
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first,
        at: secs(3),
    });

    let actions = core.handle(Event::ChildEnded {
        child: first,
        at: secs(4),
    });

    assert_eq!(starts(&actions), vec![("beta".to_string(), 0)]);
}

#[test]
fn two_projects_with_deep_queues_settle_at_two_running_children_each_in_a_pool_of_four() {
    let (mut core, _) = core_at(config(4, vec![project("alpha"), project("beta")]), secs(0));
    let first = core.handle(reading("beta", secs(1), 9));
    let second = core.handle(reading("alpha", secs(2), 9));

    let actions = claiming_each(&mut core, [first, second].concat(), secs(3));

    assert_eq!(starts(&actions).len(), 4);
    assert_eq!(core.status("alpha").unwrap().running, 2);
    assert_eq!(core.status("beta").unwrap().running, 2);

    let alpha_child = actions.iter().find_map(|a| match a {
        Action::StartChild { child, project, .. } if project == "alpha" => Some(*child),
        _ => None,
    });
    let freed = core.handle(Event::ChildEnded {
        child: alpha_child.unwrap(),
        at: secs(10),
    });

    assert_eq!(starts(&freed).len(), 1);
    assert_eq!(starts(&freed)[0].0, "alpha");
    assert_eq!(core.status("alpha").unwrap().running, 2);
    assert_eq!(core.status("beta").unwrap().running, 2);
}

fn weighted(name: &str, weight: usize) -> ProjectConfig {
    ProjectConfig {
        weight,
        ..project(name)
    }
}

#[test]
fn the_status_shows_the_weight_and_cap_the_rules_read_and_none_once_the_project_is_disabled() {
    let configured = ProjectConfig {
        cap: Some(2),
        ..weighted("alpha", 3)
    };
    let (mut core, _) = core_at(config(4, vec![configured, weighted("beta", 0)]), secs(0));

    let alpha = core.status("alpha").unwrap();
    assert_eq!((alpha.weight, alpha.cap), (Some(3), Some(2)));
    let beta = core.status("beta").unwrap();
    assert_eq!((beta.weight, beta.cap), (Some(1), None));

    let first = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(Event::Configured {
        config: config(4, vec![disabled("alpha"), weighted("beta", 5)]),
        at: secs(2),
    });
    let alpha = core.status("alpha").unwrap();
    assert_eq!((alpha.weight, alpha.cap), (None, None));
    assert_eq!(core.status("beta").unwrap().weight, Some(5));

    core.handle(Event::ChildEnded {
        child: first,
        at: secs(3),
    });
    assert!(core.status("alpha").is_none());
}

#[test]
fn a_project_of_weight_two_and_one_of_weight_one_settle_at_four_and_two_in_a_pool_of_six() {
    let (mut core, _) = core_at(
        config(6, vec![weighted("alpha", 2), project("beta")]),
        secs(0),
    );
    let first = core.handle(reading("alpha", secs(1), 9));
    let second = core.handle(reading("beta", secs(2), 9));

    let actions = claiming_each(&mut core, [first, second].concat(), secs(3));

    assert_eq!(starts(&actions).len(), 6);
    assert_eq!(core.status("alpha").unwrap().running, 4);
    assert_eq!(core.status("beta").unwrap().running, 2);
}

#[test]
fn with_weights_two_and_one_the_first_starts_follow_running_children_over_weight() {
    let projects = |pool_size| config(pool_size, vec![weighted("alpha", 2), project("beta")]);
    // No Slot is free while both Projects read, so neither has ever started a Child
    // when the Pool grows and the first start is chosen.
    let (mut core, _) = core_at(projects(0), secs(0));
    core.handle(reading("alpha", secs(1), 9));
    core.handle(reading("beta", secs(2), 9));
    let grown = core.handle(Event::Configured {
        config: projects(6),
        at: secs(3),
    });

    let actions = claiming_each(&mut core, grown, secs(4));

    let names: Vec<String> = starts(&actions).into_iter().map(|(name, _)| name).collect();
    assert_eq!(names, ["alpha", "beta", "alpha", "beta", "alpha", "alpha"]);
}

#[test]
fn a_declared_weight_too_large_to_multiply_by_a_running_count_still_decides_by_share() {
    let projects = |pool_size| {
        config(
            pool_size,
            vec![weighted("alpha", usize::MAX), project("beta")],
        )
    };
    let (mut core, _) = core_at(projects(4), secs(0));
    let filling = core.handle(reading("beta", secs(1), 9));
    claiming_each(&mut core, filling, secs(2));
    assert_eq!(core.status("beta").unwrap().running, 4);
    core.handle(reading("alpha", secs(3), 9));
    let first = core.handle(Event::Configured {
        config: projects(5),
        at: secs(4),
    });
    claiming_each(&mut core, first, secs(5));
    assert_eq!(core.status("alpha").unwrap().running, 1);

    let grown = core.handle(Event::Configured {
        config: projects(6),
        at: secs(6),
    });

    assert_eq!(starts(&grown)[0].0, "alpha");
}

#[test]
fn a_heavier_project_with_no_demand_gets_no_slot_and_the_lighter_uses_the_whole_pool() {
    let (mut core, _) = core_at(
        config(3, vec![project("alpha"), weighted("beta", 2)]),
        secs(0),
    );
    let idle = core.handle(reading("beta", secs(1), 0));
    assert_eq!(starts(&idle), vec![]);
    let busy = core.handle(reading("alpha", secs(2), 9));

    let actions = claiming_each(&mut core, busy, secs(3));

    assert_eq!(starts(&actions).len(), 3);
    assert_eq!(core.status("alpha").unwrap().running, 3);
    assert_eq!(core.status("beta").unwrap().running, 0);
}

#[test]
fn a_heavier_project_that_gains_demand_catches_up_only_as_slots_come_free() {
    let (mut core, _) = core_at(
        config(3, vec![project("alpha"), weighted("beta", 2)]),
        secs(0),
    );
    let filling = core.handle(reading("alpha", secs(1), 9));
    let alpha_children = started(&claiming_each(&mut core, filling, secs(2)));
    assert_eq!(alpha_children.len(), 3);

    let gained = core.handle(reading("beta", secs(10), 9));

    assert_eq!(starts(&gained), vec![]);
    assert_eq!(core.status("alpha").unwrap().running, 3);
    assert_eq!(core.status("beta").unwrap().running, 0);

    let first_freed = core.handle(Event::ChildEnded {
        child: alpha_children[0],
        at: secs(11),
    });
    assert_eq!(starts(&first_freed), vec![("beta".to_string(), 0)]);
    claiming_each(&mut core, first_freed, secs(12));

    let second_freed = core.handle(Event::ChildEnded {
        child: alpha_children[1],
        at: secs(20),
    });

    assert_eq!(starts(&second_freed), vec![("beta".to_string(), 1)]);
    assert_eq!(core.status("alpha").unwrap().running, 1);
}

#[test]
fn a_project_that_gains_demand_gets_the_next_free_slot_and_no_running_child_is_stopped() {
    let (mut core, _) = core_at(config(2, vec![project("alpha"), project("beta")]), secs(0));
    let a1 = started(&core.handle(reading("alpha", secs(1), 9)))[0];
    let a2 = started(&core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: a1,
        at: secs(2),
    }))[0];
    let full = core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: a2,
        at: secs(3),
    });
    assert_eq!(starts(&full), vec![]);

    let gained = core.handle(reading("beta", secs(4), 9));
    assert_eq!(starts(&gained), vec![]);
    assert_eq!(core.status("alpha").unwrap().running, 2);

    let freed = core.handle(Event::ChildEnded {
        child: a1,
        at: secs(5),
    });

    assert_eq!(starts(&freed), vec![("beta".to_string(), 0)]);
    assert_eq!(core.status("alpha").unwrap().running, 1);
}

#[test]
fn a_project_with_no_demand_gets_no_slot_and_the_other_uses_the_whole_pool() {
    let (mut core, _) = core_at(config(3, vec![project("alpha"), project("beta")]), secs(0));
    let idle = core.handle(reading("alpha", secs(1), 0));
    assert_eq!(starts(&idle), vec![]);
    let busy = core.handle(reading("beta", secs(2), 9));

    let actions = claiming_each(&mut core, busy, secs(3));

    assert_eq!(starts(&actions).len(), 3);
    assert_eq!(core.status("alpha").unwrap().running, 0);
    assert_eq!(core.status("beta").unwrap().running, 3);
}

#[test]
fn a_held_project_with_fewer_running_children_is_passed_over_for_the_next_project() {
    let (mut core, _) = core_at(config(2, vec![project("alpha"), project("beta")]), secs(0));
    let first = started(&core.handle(reading("beta", secs(1), 9)))[0];
    core.handle(held("alpha", "quota", secs(2)));
    core.handle(reading("alpha", secs(3), 9));

    let actions = core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first,
        at: secs(4),
    });

    assert_eq!(starts(&actions), vec![("beta".to_string(), 1)]);
}

#[test]
fn a_project_with_no_kind_to_start_now_passes_the_slot_on_though_its_share_is_lowest() {
    let (mut core, _) = core_at(config(4, vec![project("alpha"), project("beta")]), secs(0));
    let researching = core.handle(reading_of(
        "alpha",
        secs(1),
        Demand {
            recover: 0,
            research: 1,
            work: 0,
            security: 0,
        },
    ));
    claiming_each(&mut core, researching, secs(2));
    let working = core.handle(reading("beta", secs(10), 9));
    let all = claiming_each(&mut core, working, secs(11));
    let beta_child = started(&all)[0];
    assert_eq!(core.status("alpha").unwrap().running, 1);
    assert_eq!(core.status("beta").unwrap().running, 3);

    let freed = core.handle(Event::ChildEnded {
        child: beta_child,
        at: secs(30),
    });

    assert_eq!(starts(&freed).len(), 1);
    assert_eq!(starts(&freed)[0].0, "beta");
}

#[test]
fn a_freed_slot_stays_empty_when_no_project_may_start_a_child() {
    let (mut core, _) = core_at(config(2, vec![project("alpha"), project("beta")]), secs(0));
    core.handle(held("beta", "quota", secs(1)));
    core.handle(reading("beta", secs(2), 9));
    let first = core.handle(reading("alpha", secs(3), 1));
    let child = started(&first)[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child,
        at: secs(4),
    });

    let actions = core.handle(Event::ChildEnded { child, at: secs(5) });

    assert_eq!(starts(&actions), vec![]);
    assert_eq!(core.status("alpha").unwrap().running, 0);
    assert_eq!(core.status("beta").unwrap().running, 0);
}

#[test]
fn a_child_that_exits_without_claiming_ends_the_turn_and_the_next_start_follows_at_once() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 3)));

    let actions = core.handle(Event::ChildEnded {
        child: first[0],
        at: secs(2),
    });

    assert_eq!(started(&actions).len(), 1);
}

#[test]
fn the_status_reading_names_the_child_in_its_starting_turn_until_it_claims() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    assert_eq!(core.starting_turn(), None);

    let first = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    assert_eq!(core.starting_turn(), Some(first));

    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first,
        at: secs(2),
    });
    assert_eq!(core.starting_turn(), None);
}

#[test]
fn two_projects_with_demand_never_have_children_between_start_and_claim_together() {
    let (mut core, _) = core_at(config(4, vec![project("alpha"), project("beta")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 2)));
    let beside = core.handle(reading("beta", secs(2), 2));
    assert_eq!(first.len(), 1);
    assert_eq!(starts(&beside), vec![]);

    let actions = core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first[0],
        at: secs(3),
    });

    assert_eq!(started(&actions).len(), 1);
    assert_eq!(core.starting_turn(), Some(started(&actions)[0]));
}

#[test]
fn a_claimed_child_exiting_while_another_holds_the_turn_starts_nothing() {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 4)))[0];
    let second = started(&core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first,
        at: secs(2),
    }))[0];

    let actions = core.handle(Event::ChildEnded {
        child: first,
        at: secs(3),
    });

    assert_eq!(started(&actions), vec![]);
    assert_eq!(core.starting_turn(), Some(second));
}

#[test]
fn each_start_sets_a_turn_timer_one_bound_after_its_start() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));

    let actions = core.handle(reading("alpha", secs(10), 3));
    let first = started(&actions)[0];
    let next = core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first,
        at: secs(20),
    });
    let second = started(&next)[0];

    assert!(actions.contains(&Action::SetTimer {
        timer: Timer::Turn(first),
        at: secs(130),
    }));
    assert!(next.contains(&Action::SetTimer {
        timer: Timer::Turn(second),
        at: secs(140),
    }));
}

#[test]
fn a_slow_probe_does_not_eat_the_turn_bound_of_the_child_it_starts() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));

    let actions = core.handle(reading_seen(
        "alpha",
        secs(50),
        secs(10),
        Demand {
            recover: 0,
            research: 0,
            work: 3,
            security: 0,
        },
    ));
    let first = started(&actions)[0];

    assert!(actions.contains(&Action::SetTimer {
        timer: Timer::Turn(first),
        at: secs(170),
    }));
}

#[test]
fn a_claim_made_while_the_probe_ran_is_not_counted_as_seen_by_its_reading() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(10), 1)))[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first,
        at: secs(20),
    });

    let actions = core.handle(reading_seen(
        "alpha",
        secs(30),
        secs(15),
        Demand {
            recover: 0,
            research: 0,
            work: 1,
            security: 0,
        },
    ));

    assert_eq!(started(&actions), vec![]);
}

fn turn_timer(child: ChildId, at: u64) -> Event {
    Event::TimerFired {
        timer: Timer::Turn(child),
        at: secs(at),
    }
}

/// Fires `child`'s turn timer at `at` seconds, and the retry timer its expiry sets.
fn expires(core: &mut Core, child: ChildId, at: u64) -> Vec<Action> {
    let mut actions = core.handle(turn_timer(child, at));
    let more = gap_over(core, &actions);
    actions.extend(more);
    actions
}

#[test]
fn a_child_that_neither_claims_nor_exits_within_the_bound_loses_the_turn_and_keeps_its_slot() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(10), 3)))[0];

    let actions = expires(&mut core, first, 130);

    let next = started(&actions);
    assert_eq!(next.len(), 1);
    assert_ne!(next[0], first);
    assert_eq!(starts(&actions), vec![("alpha".to_string(), 1)]);
    assert_eq!(core.starting_turn(), Some(next[0]));
    assert_eq!(core.status("alpha").unwrap().running, 2);
}

#[test]
fn an_expired_turn_is_recorded_once_for_the_child() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(10), 3)))[0];

    let actions = core.handle(turn_timer(first, 130));
    let refired = core.handle(turn_timer(first, 131));

    assert!(actions.contains(&Action::WriteEvent(Record::TurnExpired { child: first })));
    assert_eq!(refired, vec![]);
}

#[test]
fn a_turn_timer_firing_after_its_child_claimed_does_nothing() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(10), 3)))[0];
    let second = started(&core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first,
        at: secs(20),
    }))[0];

    let stale = core.handle(turn_timer(first, 130));

    assert_eq!(stale, vec![]);
    assert_eq!(core.starting_turn(), Some(second));
}

#[test]
fn a_child_whose_turn_expired_and_who_then_claims_or_exits_does_not_end_the_next_turn() {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(10), 4)))[0];
    let second = started(&expires(&mut core, first, 130))[0];

    let claimed = core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first,
        at: secs(140),
    });
    assert_eq!(started(&claimed), vec![]);
    assert_eq!(core.starting_turn(), Some(second));

    let ended = core.handle(Event::ChildEnded {
        child: first,
        at: secs(150),
    });
    assert_eq!(started(&ended), vec![]);
    assert_eq!(core.starting_turn(), Some(second));
}

#[test]
fn a_claim_frees_the_turn_with_the_next_start_in_the_same_actions_and_no_timer_needed() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(10), 3)))[0];

    let actions = core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first,
        at: secs(11),
    });

    assert_eq!(started(&actions).len(), 1);
}

#[test]
fn a_turn_bound_taken_in_by_a_new_configuration_times_the_next_start() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(Event::Configured {
        config: Config {
            turn_bound: secs(30),
            ..config(2, vec![project("alpha")])
        },
        at: secs(5),
    });

    let actions = core.handle(reading("alpha", secs(10), 1));

    let child = started(&actions)[0];
    assert!(actions.contains(&Action::SetTimer {
        timer: Timer::Turn(child),
        at: secs(40),
    }));
}

#[test]
fn a_child_that_could_not_be_started_frees_its_slot_and_the_next_start_follows_at_once() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 2)))[0];

    let actions = core.handle(Event::ChildNotStarted {
        child: first,
        at: secs(2),
    });

    assert_eq!(starts(&actions), vec![("alpha".to_string(), 0)]);
    let next = started(&actions)[0];
    assert_eq!(core.starting_turn(), Some(next));
}

#[test]
fn a_child_that_could_not_be_started_does_not_use_up_the_demand_it_was_started_for() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 1)))[0];

    let actions = core.handle(Event::ChildNotStarted {
        child: first,
        at: secs(2),
    });

    assert_eq!(starts(&actions).len(), 1);
    assert_eq!(core.status("alpha").unwrap().running, 1);
}

#[test]
fn a_report_of_an_unknown_child_not_started_does_nothing() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 2)))[0];

    let actions = core.handle(Event::ChildNotStarted {
        child: ChildId(99),
        at: secs(2),
    });

    assert_eq!(actions, vec![]);
    assert_eq!(core.starting_turn(), Some(first));
}

#[test]
fn a_turn_timer_of_a_child_that_could_not_be_started_does_not_end_the_next_turn() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 2)))[0];
    let next = started(&core.handle(Event::ChildNotStarted {
        child: first,
        at: secs(2),
    }))[0];

    let actions = core.handle(turn_timer(first, 100));

    assert_eq!(actions, vec![]);
    assert_eq!(core.starting_turn(), Some(next));
}

#[test]
fn a_child_that_could_not_be_started_after_losing_the_turn_leaves_the_next_childs_turn_alone() {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(10), 4)))[0];
    let second = started(&expires(&mut core, first, 130))[0];

    let actions = core.handle(Event::ChildNotStarted {
        child: first,
        at: secs(140),
    });

    assert_eq!(started(&actions), vec![]);
    assert_eq!(core.starting_turn(), Some(second));
}

#[test]
fn a_not_started_report_for_a_child_that_already_claimed_does_not_free_its_demand() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first,
        at: secs(2),
    });

    let actions = core.handle(Event::ChildNotStarted {
        child: first,
        at: secs(3),
    });

    assert_eq!(started(&actions), vec![]);
    assert_eq!(core.status("alpha").unwrap().running, 1);
}

#[test]
fn a_probe_is_asked_for_while_a_started_child_holds_the_turn() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let holder = started(&core.handle(reading("alpha", secs(1), 1)))[0];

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
    assert_eq!(core.starting_turn(), Some(holder));
}

#[test]
fn disabling_the_project_of_the_child_holding_the_turn_keeps_the_turn_held() {
    let disabled = ProjectConfig {
        route: String::new(),
        name: "alpha".to_string(),
        scope: "alpha".to_string(),
        tracker: "github".to_string(),
        enabled: false,
        has_pull_requests: true,
        weight: 1,
        cap: None,
        idle_ceiling: None,
        model_acct: None,
        awake_window: Vec::new(),
    };
    let (mut core, _) = core_at(config(4, vec![project("alpha"), project("beta")]), secs(0));
    let holder = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(reading("beta", secs(2), 1));

    let reconfigured = core.handle(Event::Configured {
        config: config(4, vec![disabled, project("beta")]),
        at: secs(3),
    });

    assert_eq!(starts(&reconfigured), vec![]);
    assert_eq!(core.starting_turn(), Some(holder));

    let claimed = core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: holder,
        at: secs(4),
    });

    assert_eq!(starts(&claimed), vec![("beta".to_string(), 1)]);
}

#[test]
fn a_project_with_research_and_work_demand_starts_research_first_then_work() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));

    let first = core.handle(reading_of(
        "alpha",
        secs(1),
        Demand {
            recover: 0,
            research: 1,
            work: 2,
            security: 0,
        },
    ));
    let actions = claiming_each(&mut core, first, secs(2));

    assert_eq!(
        kinds(&actions),
        vec![Kind::Research, Kind::Work, Kind::Work]
    );
}

#[test]
fn a_project_with_recover_research_and_work_demand_starts_recover_then_research_then_work() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));

    let first = core.handle(reading_of(
        "alpha",
        secs(1),
        Demand {
            recover: 1,
            research: 1,
            work: 1,
            security: 0,
        },
    ));
    let actions = claiming_each(&mut core, first, secs(2));

    assert_eq!(
        kinds(&actions),
        vec![Kind::Recover, Kind::Research, Kind::Work]
    );
}

#[test]
fn a_project_with_every_demand_starts_recover_then_security_then_research_then_work() {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));

    let first = core.handle(reading_of(
        "alpha",
        secs(1),
        Demand {
            recover: 1,
            security: 1,
            research: 1,
            work: 1,
        },
    ));
    let actions = claiming_each(&mut core, first, secs(2));

    assert_eq!(
        kinds(&actions),
        vec![Kind::Recover, Kind::Security, Kind::Research, Kind::Work]
    );
}

#[test]
fn a_project_runs_at_most_one_security_child_at_a_time_and_a_second_starts_only_once_the_first_has_ended()
 {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));
    let first = core.handle(reading_of(
        "alpha",
        secs(1),
        Demand {
            recover: 0,
            security: 2,
            research: 0,
            work: 2,
        },
    ));
    let actions = claiming_each(&mut core, first, secs(2));
    let scanner = started(&actions)[0];

    let after = core.handle(Event::ChildEnded {
        child: scanner,
        at: secs(10),
    });

    assert_eq!(
        kinds(&actions),
        vec![Kind::Security, Kind::Work, Kind::Work]
    );
    assert_eq!(kinds(&after), vec![Kind::Security]);
}

#[test]
fn while_a_recover_child_runs_the_work_children_start_before_a_second_recover_child() {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));

    let first = core.handle(reading_of(
        "alpha",
        secs(1),
        Demand {
            recover: 5,
            research: 0,
            work: 2,
            security: 0,
        },
    ));
    let actions = claiming_each(&mut core, first, secs(2));

    assert_eq!(
        kinds(&actions),
        vec![Kind::Recover, Kind::Work, Kind::Work, Kind::Recover]
    );
}

#[test]
fn a_project_with_every_demand_starts_work_and_research_out_before_any_further_recover_child() {
    let (mut core, _) = core_at(config(8, vec![project("alpha")]), secs(0));

    let first = core.handle(reading_of(
        "alpha",
        secs(1),
        Demand {
            recover: 3,
            research: 2,
            work: 2,
            security: 0,
        },
    ));
    let actions = claiming_each(&mut core, first, secs(2));

    assert_eq!(
        kinds(&actions),
        vec![
            Kind::Recover,
            Kind::Research,
            Kind::Work,
            Kind::Work,
            Kind::Research,
            Kind::Recover,
            Kind::Recover,
        ]
    );
}

#[test]
fn a_second_recover_child_starts_with_the_work_child_so_the_exit_of_the_first_starts_nothing() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    let first = core.handle(reading_of(
        "alpha",
        secs(1),
        Demand {
            recover: 2,
            research: 0,
            work: 1,
            security: 0,
        },
    ));
    let actions = claiming_each(&mut core, first, secs(2));
    let recoverer = started(&actions)[0];

    let after = core.handle(Event::ChildEnded {
        child: recoverer,
        at: secs(10),
    });

    assert_eq!(
        kinds(&actions),
        vec![Kind::Recover, Kind::Work, Kind::Recover]
    );
    assert_eq!(kinds(&after), vec![]);
}

#[test]
fn a_project_whose_readings_report_no_recover_demand_never_has_a_recover_child_started() {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));

    let first = core.handle(reading_of(
        "alpha",
        secs(1),
        Demand {
            recover: 0,
            research: 2,
            work: 2,
            security: 0,
        },
    ));
    let mut actions = claiming_each(&mut core, first, secs(2));
    let ended = started(&actions)[0];

    actions.extend(core.handle(Event::ChildEnded {
        child: ended,
        at: secs(10),
    }));
    let second = core.handle(reading_of(
        "alpha",
        secs(11),
        Demand {
            recover: 0,
            research: 2,
            work: 2,
            security: 0,
        },
    ));
    actions.extend(claiming_each(&mut core, second, secs(12)));

    assert!(!kinds(&actions).contains(&Kind::Recover));
}

#[test]
fn research_starts_first_then_work_then_research_again_while_research_remains() {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));

    let first = core.handle(reading_of(
        "alpha",
        secs(1),
        Demand {
            recover: 0,
            research: 5,
            work: 2,
            security: 0,
        },
    ));
    let actions = claiming_each(&mut core, first, secs(2));

    assert_eq!(
        kinds(&actions),
        vec![Kind::Research, Kind::Work, Kind::Work, Kind::Research]
    );
}

#[test]
fn when_the_research_child_exits_and_research_demand_remains_the_next_start_is_research() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let first = core.handle(reading_of(
        "alpha",
        secs(1),
        Demand {
            recover: 0,
            research: 2,
            work: 1,
            security: 0,
        },
    ));
    let actions = claiming_each(&mut core, first, secs(2));
    let researcher = started(&actions)[0];

    let after = core.handle(Event::ChildEnded {
        child: researcher,
        at: secs(10),
    });

    assert_eq!(kinds(&after), vec![Kind::Research]);
}

#[test]
fn a_project_with_only_recover_demand_runs_three_recover_children_once_each_has_claimed() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));

    let first = core.handle(reading_of(
        "alpha",
        secs(1),
        Demand {
            recover: 3,
            research: 0,
            work: 0,
            security: 0,
        },
    ));
    let actions = claiming_each(&mut core, first, secs(2));
    let later = core.handle(reading_of(
        "alpha",
        secs(61),
        Demand {
            recover: 3,
            research: 0,
            work: 0,
            security: 0,
        },
    ));

    assert_eq!(
        kinds(&actions),
        vec![Kind::Recover, Kind::Recover, Kind::Recover]
    );
    assert_eq!(kinds(&later), vec![]);
    assert_eq!(core.status("alpha").unwrap().running, 3);
}

#[test]
fn a_project_with_only_research_demand_runs_three_research_children_once_each_has_claimed() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));

    let first = core.handle(reading_of(
        "alpha",
        secs(1),
        Demand {
            recover: 0,
            research: 3,
            work: 0,
            security: 0,
        },
    ));
    let actions = claiming_each(&mut core, first, secs(2));
    let later = core.handle(reading_of(
        "alpha",
        secs(61),
        Demand {
            recover: 0,
            research: 3,
            work: 0,
            security: 0,
        },
    ));

    assert_eq!(
        kinds(&actions),
        vec![Kind::Research, Kind::Research, Kind::Research]
    );
    assert_eq!(kinds(&later), vec![]);
    assert_eq!(core.status("alpha").unwrap().running, 3);
}

#[test]
fn a_project_capped_at_two_with_only_research_demand_never_runs_more_than_two_research_children() {
    let capped = ProjectConfig {
        cap: Some(2),
        ..project("alpha")
    };
    let (mut core, _) = core_at(config(6, vec![capped]), secs(0));

    let first = core.handle(reading_of("alpha", secs(1), research_demand(5)));
    let actions = claiming_each(&mut core, first, secs(2));
    let later = core.handle(reading_of("alpha", secs(61), research_demand(5)));

    assert_eq!(kinds(&actions), vec![Kind::Research, Kind::Research]);
    assert_eq!(kinds(&later), vec![]);
    assert_eq!(core.status("alpha").unwrap().running, 2);
}

#[test]
fn a_research_only_project_and_a_work_project_of_equal_weight_share_the_free_slots() {
    let (mut core, _) = core_at(config(4, vec![project("alpha"), project("beta")]), secs(0));

    let mut actions = core.handle(reading_of("alpha", secs(1), research_demand(4)));
    actions.extend(core.handle(reading("beta", secs(1), 4)));
    let actions = claiming_each(&mut core, actions, secs(2));

    assert_eq!(core.status("alpha").unwrap().running, 2);
    assert_eq!(core.status("beta").unwrap().running, 2);
    assert_eq!(
        kinds(&actions)
            .iter()
            .filter(|kind| **kind == Kind::Research)
            .count(),
        2
    );
}

#[test]
fn a_project_with_research_demand_fills_the_slots_another_project_leaves_free_up_to_that_demand() {
    let (mut core, _) = core_at(config(6, vec![project("alpha"), project("beta")]), secs(0));
    let held = core.handle(reading("beta", secs(1), 1));
    claiming_each(&mut core, held, secs(2));

    let first = core.handle(reading_of("alpha", secs(10), research_demand(5)));
    let actions = claiming_each(&mut core, first, secs(11));

    assert_eq!(kinds(&actions), vec![Kind::Research; 5]);
    assert_eq!(core.status("alpha").unwrap().running, 5);
    assert_eq!(core.status("beta").unwrap().running, 1);
}

#[test]
fn a_project_with_no_demand_of_either_kind_starts_nothing() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));

    let actions = core.handle(reading_of(
        "alpha",
        secs(1),
        Demand {
            recover: 0,
            research: 0,
            work: 0,
            security: 0,
        },
    ));

    assert_eq!(kinds(&actions), vec![]);
}

#[test]
fn children_of_one_kind_started_and_unclaimed_do_not_reduce_the_other_kinds_demand() {
    let (mut core, _) = core_at(short_gap_config(3, vec![project("alpha")]), secs(0));
    let work = started(&core.handle(reading_of(
        "alpha",
        secs(1),
        Demand {
            recover: 0,
            research: 0,
            work: 1,
            security: 0,
        },
    )))[0];
    core.handle(turn_timer(work, 121));

    let research = core.handle(reading_of(
        "alpha",
        secs(130),
        Demand {
            recover: 0,
            research: 1,
            work: 1,
            security: 0,
        },
    ));
    assert_eq!(kinds(&research), vec![Kind::Research]);
    core.handle(turn_timer(started(&research)[0], 250));

    let more_work = core.handle(reading_of(
        "alpha",
        secs(260),
        Demand {
            recover: 0,
            research: 1,
            work: 2,
            security: 0,
        },
    ));
    assert_eq!(kinds(&more_work), vec![Kind::Work]);
}

#[test]
fn a_project_whose_research_is_running_passes_a_freed_slot_to_the_next_project() {
    let (mut core, _) = core_at(config(2, vec![project("alpha"), project("beta")]), secs(0));
    let alpha = core.handle(reading_of(
        "alpha",
        secs(1),
        Demand {
            recover: 0,
            research: 1,
            work: 0,
            security: 0,
        },
    ));
    claiming_each(&mut core, alpha, secs(2));
    let beta = core.handle(reading("beta", secs(3), 2));
    let worker = started(&beta)[0];
    claiming_each(&mut core, beta, secs(4));

    let after = core.handle(Event::ChildEnded {
        child: worker,
        at: secs(10),
    });

    assert_eq!(starts(&after), vec![("beta".to_string(), 1)]);
}

#[test]
fn a_held_project_with_demand_and_a_free_slot_starts_nothing() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(held("alpha", "quota", secs(1)));

    let actions = core.handle(reading("alpha", secs(2), 3));

    assert_eq!(starts(&actions), vec![]);
}

#[test]
fn a_held_project_is_still_probed() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(held("alpha", "quota", secs(1)));

    let actions = core.handle(reading("alpha", secs(2), 1));
    assert!(actions.contains(&Action::SetTimer {
        timer: Timer::Probe("alpha".to_string()),
        at: secs(62),
    }));

    let actions = core.handle(Event::TimerFired {
        timer: Timer::Probe("alpha".to_string()),
        at: secs(62),
    });
    assert_eq!(
        actions,
        vec![Action::Probe {
            project: "alpha".to_string()
        }]
    );
}

#[test]
fn a_child_running_when_its_project_is_held_keeps_running_and_its_exit_frees_its_slot() {
    let (mut core, _) = core_at(config(1, vec![project("alpha"), project("beta")]), secs(0));
    let first = core.handle(reading("alpha", secs(1), 2));
    let child = started(&first)[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child,
        at: secs(2),
    });
    core.handle(reading("beta", secs(3), 1));

    let on_hold = core.handle(held("alpha", "quota", secs(4)));
    assert!(on_hold.is_empty());
    assert_eq!(core.status("alpha").unwrap().running, 1);

    let actions = core.handle(Event::ChildEnded { child, at: secs(5) });
    assert_eq!(starts(&actions), vec![("beta".to_string(), 0)]);
}

#[test]
fn a_project_held_for_two_causes_starts_again_only_when_both_have_ended() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(held("alpha", "quota", secs(1)));
    core.handle(held("alpha", "credentials", secs(1)));
    core.handle(reading("alpha", secs(2), 1));

    let first = core.handle(hold_ended("alpha", "quota", secs(3)));
    assert_eq!(starts(&first), vec![]);

    let second = core.handle(hold_ended("alpha", "credentials", secs(4)));
    assert_eq!(starts(&second), vec![("alpha".to_string(), 0)]);
}

#[test]
fn the_same_cause_reported_twice_and_ended_once_releases_the_project() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(held("alpha", "quota", secs(1)));
    core.handle(held("alpha", "quota", secs(2)));
    core.handle(reading("alpha", secs(3), 1));

    let actions = core.handle(hold_ended("alpha", "quota", secs(4)));

    assert_eq!(starts(&actions), vec![("alpha".to_string(), 0)]);
}

#[test]
fn a_second_project_with_demand_is_started_for_while_the_first_is_held() {
    let (mut core, _) = core_at(config(2, vec![project("alpha"), project("beta")]), secs(0));
    core.handle(held("alpha", "quota", secs(1)));
    core.handle(reading("alpha", secs(2), 2));

    let actions = core.handle(reading("beta", secs(3), 1));

    assert_eq!(starts(&actions), vec![("beta".to_string(), 0)]);
}

#[test]
fn a_hold_survives_the_project_being_disabled_and_enabled_again() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(held("alpha", "credential", secs(1)));
    configured(&mut core, config(2, vec![disabled("alpha")]), secs(2));
    configured(&mut core, config(2, vec![project("alpha")]), secs(3));

    let read = core.handle(reading("alpha", secs(4), 1));
    assert_eq!(starts(&read), vec![]);

    let released = core.handle(hold_ended("alpha", "credential", secs(5)));
    assert_eq!(starts(&released), vec![("alpha".to_string(), 0)]);
}

#[test]
fn a_hold_reported_before_the_project_is_enabled_still_holds_it() {
    let (mut core, _) = core_at(
        config(2, vec![project("alpha"), disabled("gamma")]),
        secs(0),
    );
    core.handle(held("gamma", "runtime", secs(1)));
    configured(
        &mut core,
        config(2, vec![project("alpha"), project("gamma")]),
        secs(2),
    );

    let read = core.handle(reading("gamma", secs(3), 1));
    assert_eq!(starts(&read), vec![]);

    let released = core.handle(hold_ended("gamma", "runtime", secs(4)));
    assert_eq!(starts(&released), vec![("gamma".to_string(), 0)]);
}

#[test]
fn a_held_project_with_research_demand_starts_no_research_child() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(held("alpha", "quota", secs(1)));

    let actions = core.handle(reading_of(
        "alpha",
        secs(2),
        Demand {
            recover: 0,
            research: 2,
            work: 0,
            security: 0,
        },
    ));

    assert_eq!(kinds(&actions), vec![]);
    assert_eq!(starts(&actions), vec![]);
}

#[test]
fn a_project_released_while_another_holds_the_starting_turn_starts_once_the_turn_frees() {
    let (mut core, _) = core_at(config(4, vec![project("alpha"), project("beta")]), secs(0));
    core.handle(held("beta", "quota", secs(1)));
    core.handle(reading("beta", secs(2), 1));
    let holder = started(&core.handle(reading("alpha", secs(3), 1)))[0];
    assert_eq!(core.starting_turn(), Some(holder));

    let released = core.handle(hold_ended("beta", "quota", secs(4)));
    assert_eq!(starts(&released), vec![]);

    let freed = core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: holder,
        at: secs(5),
    });
    assert_eq!(starts(&freed), vec![("beta".to_string(), 1)]);
}

#[test]
fn the_status_lists_each_cause_a_project_is_held_for_until_released() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    assert_eq!(core.status("alpha").unwrap().held, Vec::<String>::new());

    core.handle(held("alpha", "quota", secs(1)));
    core.handle(held("alpha", "credentials", secs(2)));
    assert_eq!(
        core.status("alpha").unwrap().held,
        vec!["credentials", "quota"]
    );

    core.handle(hold_ended("alpha", "credentials", secs(3)));
    assert_eq!(core.status("alpha").unwrap().held, vec!["quota"]);

    core.handle(hold_ended("alpha", "quota", secs(4)));
    assert_eq!(core.status("alpha").unwrap().held, Vec::<String>::new());
}

#[test]
fn an_untraced_issue_of_any_kind_holds_the_project_and_is_named() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    let actions = core.handle(reading_with(
        "alpha",
        secs(1),
        1,
        vec![
            (Kind::Work, untraced(&["7"])),
            (Kind::Research, untraced(&["3"])),
        ],
    ));

    assert_eq!(started(&actions), vec![]);
    let status = core.status("alpha").unwrap();
    assert_eq!(status.held, vec!["foreign-claim".to_string()]);
    assert_eq!(
        status.foreign_claims,
        vec![
            ForeignClaim {
                issue: "3".into(),
                kind: Kind::Research
            },
            ForeignClaim {
                issue: "7".into(),
                kind: Kind::Work
            },
        ]
    );
}

#[test]
fn a_later_reading_with_no_untraced_issue_ends_the_hold_and_fills_at_once() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(reading_with(
        "alpha",
        secs(1),
        1,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    let actions = core.handle(reading_with("alpha", secs(2), 1, vec![]));

    assert_eq!(started(&actions).len(), 1);
    let status = core.status("alpha").unwrap();
    assert_eq!(status.held, Vec::<String>::new());
    assert_eq!(status.foreign_claims, vec![]);
}

#[test]
fn live_and_stranded_issues_neither_hold_the_project_nor_are_foreign_claims() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let groups = InProgress {
        untraced: vec![],
        live: vec!["4".into()],
        stranded: vec!["5".into()],
    };

    let actions = core.handle(reading_with(
        "alpha",
        secs(1),
        1,
        vec![(Kind::Work, groups)],
    ));

    assert_eq!(started(&actions).len(), 1);
    let status = core.status("alpha").unwrap();
    assert_eq!(status.held, Vec::<String>::new());
    assert_eq!(status.foreign_claims, vec![]);
}

#[test]
fn a_stranded_issue_is_named_in_status_with_its_kind_without_holding_or_recording() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let groups = InProgress {
        untraced: vec![],
        live: vec![],
        stranded: vec!["5".into()],
    };

    let actions = core.handle(reading_with(
        "alpha",
        secs(1),
        0,
        vec![(Kind::Research, groups)],
    ));

    let status = core.status("alpha").unwrap();
    let named: Vec<_> = status
        .stranded_claims
        .iter()
        .map(|c| (c.issue.as_str(), c.kind))
        .collect();
    assert_eq!(named, vec![("5", Kind::Research)]);
    assert_eq!(status.held, Vec::<String>::new());
    assert_eq!(written(&actions), vec![]);
}

#[test]
fn a_stranded_claim_is_taken_up_only_on_a_project_whose_forge_has_pull_requests() {
    let (mut core, _) = core_at(
        config(
            2,
            vec![
                project("alpha"),
                ProjectConfig {
                    has_pull_requests: false,
                    weight: 1,
                    cap: None,
                    idle_ceiling: None,
                    model_acct: None,
                    awake_window: Vec::new(),
                    ..project("beta")
                },
            ],
        ),
        secs(0),
    );
    let stranded = || InProgress {
        stranded: vec!["5".into()],
        ..InProgress::default()
    };

    for name in ["alpha", "beta"] {
        core.handle(reading_with(
            name,
            secs(1),
            0,
            vec![(Kind::Work, stranded())],
        ));
    }

    let recover = |name: &str| core.status(name).unwrap().stranded_claims[0].recover;
    assert!(recover("alpha"));
    assert!(!recover("beta"));
}

#[test]
fn a_project_whose_forge_has_no_pull_requests_starts_no_recover_child_whatever_recover_demand_it_reads()
 {
    let (mut core, _) = core_at(
        config(
            3,
            vec![ProjectConfig {
                has_pull_requests: false,
                ..project("alpha")
            }],
        ),
        secs(0),
    );

    let first = core.handle(Event::Reading {
        held: Vec::new(),
        held_on_route: 0,
        project: "alpha".into(),
        at: secs(1),
        seen: secs(1),
        demand: Demand {
            recover: 2,
            research: 0,
            work: 2,
            security: 0,
        },
        in_progress: BTreeMap::from([(Kind::Work, stranded_group(&["5"]))]),
    });
    let actions = claiming_each(&mut core, first, secs(2));

    assert_eq!(kinds(&actions), vec![Kind::Work, Kind::Work]);
}

fn stranded_group(issues: &[&str]) -> InProgress {
    InProgress {
        stranded: issues.iter().map(|i| i.to_string()).collect(),
        ..InProgress::default()
    }
}

fn stranded_issues(core: &Core) -> Vec<String> {
    let status = core.status("alpha").unwrap();
    status
        .stranded_claims
        .iter()
        .map(|c| c.issue.clone())
        .collect()
}

#[test]
fn a_later_clean_reading_removes_a_stranded_issue_from_status_and_neither_reading_records() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    let first = core.handle(reading_with(
        "alpha",
        secs(1),
        0,
        vec![(Kind::Work, stranded_group(&["5"]))],
    ));
    assert_eq!(stranded_issues(&core), vec!["5".to_string()]);
    let second = core.handle(reading("alpha", secs(2), 0));

    assert_eq!(stranded_issues(&core), Vec::<String>::new());
    assert_eq!(written(&first), vec![]);
    assert_eq!(written(&second), vec![]);
}

#[test]
fn a_reading_whose_lists_were_discarded_leaves_the_named_stranded_claims_unchanged() {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));
    core.handle(Event::Reading {
        held: Vec::new(),
        held_on_route: 0,
        project: "alpha".into(),
        at: secs(10),
        seen: secs(1),
        demand: Demand {
            recover: 0,
            research: 0,
            work: 1,
            security: 0,
        },
        in_progress: BTreeMap::from([(Kind::Work, stranded_group(&["5"]))]),
    });
    assert_eq!(stranded_issues(&core), vec!["5".to_string()]);

    let discarded = core.handle(Event::Reading {
        held: Vec::new(),
        held_on_route: 0,
        project: "alpha".into(),
        at: secs(12),
        seen: secs(5),
        demand: Demand {
            recover: 0,
            research: 0,
            work: 1,
            security: 0,
        },
        in_progress: BTreeMap::from([(Kind::Work, stranded_group(&["6"]))]),
    });

    assert_eq!(stranded_issues(&core), vec!["5".to_string()]);
    assert_eq!(written(&discarded), vec![]);
}

#[test]
fn a_project_with_stranded_claims_still_starts_its_children_for_work_demand() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    let actions = core.handle(reading_with(
        "alpha",
        secs(1),
        1,
        vec![(Kind::Work, stranded_group(&["5"]))],
    ));

    assert_eq!(starts(&actions), vec![("alpha".to_string(), 0)]);
    assert_eq!(stranded_issues(&core), vec!["5".to_string()]);
    assert_eq!(core.status("alpha").unwrap().held, Vec::<String>::new());
}

#[test]
fn a_new_configuration_without_pull_requests_leaves_stranded_claims_to_the_operator() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(reading_with(
        "alpha",
        secs(1),
        0,
        vec![(
            Kind::Work,
            InProgress {
                stranded: vec!["5".into()],
                ..InProgress::default()
            },
        )],
    ));
    let claims = |core: &Core| core.status("alpha").unwrap().stranded_claims;
    assert_eq!(claims(&core).len(), 1);
    assert!(claims(&core)[0].recover);

    core.handle(Event::Configured {
        config: config(
            2,
            vec![ProjectConfig {
                has_pull_requests: false,
                weight: 1,
                cap: None,
                idle_ceiling: None,
                model_acct: None,
                awake_window: Vec::new(),
                ..project("alpha")
            }],
        ),
        at: secs(10),
    });

    assert_eq!(claims(&core).len(), 1);
    assert_eq!(claims(&core)[0].issue, "5");
    assert!(!claims(&core)[0].recover);
}

#[test]
fn a_stale_reading_with_an_untraced_issue_changes_only_the_seen_counts() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(reading_seen(
        "alpha",
        secs(5),
        secs(5),
        Demand {
            recover: 0,
            research: 0,
            work: 0,
            security: 0,
        },
    ));
    let before = core.status("alpha");

    let stale = Event::Reading {
        held: Vec::new(),
        held_on_route: 0,
        project: "alpha".into(),
        at: secs(6),
        seen: secs(3),
        demand: Demand {
            recover: 0,
            research: 0,
            work: 1,
            security: 0,
        },
        in_progress: BTreeMap::from([(Kind::Work, untraced(&["7"]))]),
    };
    let actions = core.handle(stale);

    assert_eq!(without_changes(actions), vec![]);
    // Only the seen counts move: the reading is stale for scheduling, not for what it saw.
    let moved = ProjectStatus {
        demand: Some(demand_of(0, 1, 0)),
        ..before.unwrap()
    };
    assert_eq!(core.status("alpha"), Some(moved));
}

fn records(actions: &[Action]) -> Vec<Record> {
    actions
        .iter()
        .filter_map(|a| match a {
            Action::WriteEvent(r) => Some(r.clone()),
            _ => None,
        })
        .collect()
}

/// Every event the actions write, in order: the core's own records and the library events it
/// publishes, leaving out the Demand and blocker changes every reading writes, which their own
/// tests assert.
fn written(actions: &[Action]) -> Vec<Action> {
    actions
        .iter()
        .filter(|a| match a {
            Action::Publish(e) => !is_reading_change(e),
            Action::WriteEvent(_) => true,
            _ => false,
        })
        .cloned()
        .collect()
}

fn is_reading_change(event: &events::Event) -> bool {
    matches!(
        event,
        events::Event::DemandChanged { .. } | events::Event::ExternalBlockersChanged { .. }
    )
}

/// `actions` without the Demand and blocker changes every reading writes.
fn without_changes(actions: Vec<Action>) -> Vec<Action> {
    actions
        .into_iter()
        .filter(|a| !matches!(a, Action::Publish(e) if is_reading_change(e)))
        .collect()
}

fn publish(event: events::Event) -> Action {
    Action::Publish(Box::new(event))
}

/// The Hold events the core published: a foreign claim, Box or Runtime Hold, its change and its
/// end, and a Box build.
fn holds(actions: &[Action]) -> Vec<events::Event> {
    published(actions)
        .into_iter()
        .filter(|e| {
            matches!(
                e,
                events::Event::Held { .. }
                    | events::Event::HoldEnded { .. }
                    | events::Event::ForeignClaimsChanged { .. }
                    | events::Event::BoxBuilt { .. }
            )
        })
        .collect()
}

fn claimed(issues: &[(&str, &str)]) -> Vec<events::ClaimedIssue> {
    issues
        .iter()
        .map(|(kind, issue)| events::ClaimedIssue {
            kind: (*kind).into(),
            issue: (*issue).into(),
        })
        .collect()
}

fn foreign_held(
    project: &str,
    issues: &[(&str, &str)],
    history: &str,
    stamped_at: Option<&str>,
) -> events::Event {
    events::Event::Held {
        project: project.into(),
        cause: events::HeldCause::ForeignClaim {
            issues: claimed(issues),
            history: history.into(),
            stamped_at: stamped_at.map(Into::into),
        }
        .into(),
    }
}

fn foreign_changed(project: &str, issues: &[(&str, &str)]) -> events::Event {
    events::Event::ForeignClaimsChanged {
        project: project.into(),
        issues: claimed(issues),
    }
}

fn foreign_ended(project: &str, issues: &[(&str, &str)]) -> events::Event {
    events::Event::HoldEnded {
        project: project.into(),
        cause: events::HoldEndedCause::ForeignClaim {
            issues: claimed(issues),
        }
        .into(),
    }
}

fn box_held(project: &str) -> Action {
    Action::Publish(Box::new(events::Event::Held {
        project: project.into(),
        cause: events::HeldCause::Box.into(),
    }))
}

fn box_hold_ended(project: &str) -> Action {
    Action::Publish(Box::new(events::Event::HoldEnded {
        project: project.into(),
        cause: events::HoldEndedCause::Box {
            output: format!("{project}-build.log"),
        }
        .into(),
    }))
}

fn publishes(action: &Action, wanted: impl Fn(&events::Event) -> bool) -> bool {
    matches!(action, Action::Publish(e) if wanted(e))
}

fn is_box_held(action: &Action) -> bool {
    publishes(action, |e| {
        matches!(
            e,
            events::Event::Held {
                cause: events::Open::Known(events::HeldCause::Box),
                ..
            }
        )
    })
}

fn is_box_hold_ended(action: &Action) -> bool {
    publishes(action, |e| {
        matches!(
            e,
            events::Event::HoldEnded {
                cause: events::Open::Known(events::HoldEndedCause::Box { .. }),
                ..
            }
        )
    })
}

fn is_box_built(action: &Action) -> bool {
    publishes(action, |e| matches!(e, events::Event::BoxBuilt { .. }))
}

fn is_runtime_held(action: &Action) -> bool {
    publishes(action, |e| {
        matches!(
            e,
            events::Event::Held {
                cause: events::Open::Known(events::HeldCause::Runtime { .. }),
                ..
            }
        )
    })
}

fn is_runtime_hold_ended(action: &Action) -> bool {
    publishes(action, |e| {
        matches!(
            e,
            events::Event::HoldEnded {
                cause: events::Open::Known(events::HoldEndedCause::Runtime { .. }),
                ..
            }
        )
    })
}

/// `STAMPED_AT` as the Events write it.
const STAMPED_AT_TEXT: &str = "2025-12-17T19:33:20Z";

fn published(actions: &[Action]) -> Vec<events::Event> {
    actions
        .iter()
        .filter_map(|a| match a {
            Action::Publish(e) => Some((**e).clone()),
            _ => None,
        })
        .collect()
}

fn claim(issue: &str, kind: Kind) -> ForeignClaim {
    ForeignClaim {
        issue: issue.into(),
        kind,
    }
}

#[test]
fn an_untraced_issue_writes_one_held_record_naming_it_and_the_same_set_again_writes_none() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    let first = core.handle(reading_with(
        "alpha",
        secs(1),
        1,
        vec![(Kind::Work, untraced(&["7"]))],
    ));
    let second = core.handle(reading_with(
        "alpha",
        secs(2),
        1,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    assert_eq!(
        written(&first),
        vec![publish(foreign_held(
            "alpha",
            &[("work", "7")],
            "not-katabatic",
            None
        ))],
    );
    assert_eq!(written(&second), vec![]);
}

const STAMPED_AT: u64 = 1_766_000_000;

fn state_directory(project: &str, directory: StateDirectory, at: Duration) -> Event {
    Event::StateDirectory {
        project: project.into(),
        directory,
        at,
    }
}

#[test]
fn a_claim_on_the_first_clean_reading_after_the_directory_was_created_is_already_in_progress() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let told = core.handle(state_directory(
        "alpha",
        StateDirectory::Created {
            stamped_at_unix: STAMPED_AT,
        },
        secs(0),
    ));

    let actions = core.handle(reading_with(
        "alpha",
        secs(1),
        1,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    assert_eq!(told, vec![]);
    assert_eq!(
        written(&actions),
        vec![publish(foreign_held(
            "alpha",
            &[("work", "7")],
            "already-in-progress",
            None
        ))],
    );
    assert_eq!(
        core.status("alpha").unwrap().foreign_claim_hold,
        Some(ForeignClaimHistory::AlreadyInProgress)
    );
}

#[test]
fn a_stamped_report_after_creation_still_leaves_the_first_hold_already_in_progress() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(state_directory(
        "alpha",
        StateDirectory::Created {
            stamped_at_unix: STAMPED_AT,
        },
        secs(0),
    ));
    core.handle(state_directory(
        "alpha",
        StateDirectory::Stamped {
            at_unix: STAMPED_AT,
        },
        secs(1),
    ));

    core.handle(reading_with(
        "alpha",
        secs(2),
        1,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    assert_eq!(
        core.status("alpha").unwrap().foreign_claim_hold,
        Some(ForeignClaimHistory::AlreadyInProgress)
    );
}

#[test]
fn a_different_untraced_set_while_held_writes_a_changed_record_and_stays_held() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(reading_with(
        "alpha",
        secs(1),
        1,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    let actions = core.handle(reading_with(
        "alpha",
        secs(2),
        1,
        vec![
            (Kind::Work, untraced(&["8"])),
            (Kind::Research, untraced(&["3"])),
        ],
    ));

    assert_eq!(
        written(&actions),
        vec![publish(foreign_changed(
            "alpha",
            &[("research", "3"), ("work", "8")]
        ))],
    );
    assert_eq!(started(&actions), vec![]);
    assert_eq!(
        core.status("alpha").unwrap().held,
        vec!["foreign-claim".to_string()]
    );
}

#[test]
fn a_reading_with_none_writes_an_ended_record_naming_the_old_issues_and_starts_the_demand() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(reading_with(
        "alpha",
        secs(1),
        1,
        vec![
            (Kind::Work, untraced(&["7"])),
            (Kind::Research, untraced(&["3"])),
        ],
    ));

    let actions = core.handle(reading_with("alpha", secs(2), 1, vec![]));

    assert_eq!(
        written(&actions)[0],
        publish(foreign_ended("alpha", &[("research", "3"), ("work", "7")]))
    );
    assert_eq!(started(&actions).len(), 1);
    let none = core.handle(reading_with("alpha", secs(3), 0, vec![]));
    assert_eq!(written(&none), vec![]);
}

#[test]
fn a_project_held_for_a_foreign_claim_starts_nothing_and_its_childs_end_frees_the_slot() {
    let (mut core, _) = core_at(config(1, vec![project("alpha"), project("beta")]), secs(0));
    let first = core.handle(reading("alpha", secs(1), 2));
    let child = started(&first)[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child,
        at: secs(2),
    });
    core.handle(reading("beta", secs(3), 1));

    core.handle(reading_with(
        "alpha",
        secs(4),
        2,
        vec![(Kind::Work, untraced(&["7"]))],
    ));
    assert_eq!(core.status("alpha").unwrap().running, 1);

    let ended = core.handle(Event::ChildEnded { child, at: secs(5) });

    assert_eq!(starts(&ended), vec![("beta".to_string(), 0)]);
    assert_eq!(core.status("alpha").unwrap().running, 0);
}

#[test]
fn a_childs_claim_of_a_source_ends_the_turn_but_does_not_subtract_an_issue_of_that_name() {
    let (mut core, _) = core_at(same_scope_pair(), secs(0));
    let child = started(&core.handle(reading("beta", secs(1), 1)))[0];
    assert_eq!(core.starting_turn(), Some(child));
    core.handle(Event::ChildClaimed {
        child,
        at: secs(2),
        subject: Subject::Source("7".into()),
    });
    assert_eq!(core.starting_turn(), None);

    core.handle(reading_with(
        "alpha",
        secs(3),
        1,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    let status = core.status("alpha").unwrap();
    assert_eq!(status.foreign_claims.len(), 1);
    assert_eq!(status.foreign_claims[0].issue, "7");
}

#[test]
fn a_foreign_claim_ending_first_leaves_the_edge_cause_holding_until_it_ends() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(held("alpha", "credentials", secs(1)));
    core.handle(reading_with(
        "alpha",
        secs(2),
        1,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    let first = core.handle(reading_with("alpha", secs(3), 1, vec![]));
    assert_eq!(starts(&first), vec![]);
    assert_eq!(
        core.status("alpha").unwrap().held,
        vec!["credentials".to_string()]
    );

    let second = core.handle(hold_ended("alpha", "credentials", secs(4)));
    assert_eq!(starts(&second), vec![("alpha".to_string(), 0)]);
}

#[test]
fn an_edge_cause_ending_first_leaves_the_foreign_claim_holding_until_it_ends() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(held("alpha", "credentials", secs(1)));
    core.handle(reading_with(
        "alpha",
        secs(2),
        1,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    let first = core.handle(hold_ended("alpha", "credentials", secs(3)));
    assert_eq!(starts(&first), vec![]);
    assert_eq!(
        core.status("alpha").unwrap().held,
        vec!["foreign-claim".to_string()]
    );

    let second = core.handle(reading_with("alpha", secs(4), 1, vec![]));
    assert_eq!(starts(&second), vec![("alpha".to_string(), 0)]);
}

#[test]
fn another_project_with_demand_is_started_for_while_the_first_is_held_for_a_foreign_claim() {
    let (mut core, _) = core_at(config(2, vec![project("alpha"), project("beta")]), secs(0));
    core.handle(reading_with(
        "alpha",
        secs(1),
        2,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    let actions = core.handle(reading("beta", secs(2), 1));

    assert_eq!(starts(&actions), vec![("beta".to_string(), 0)]);
}

#[test]
fn a_new_core_has_no_foreign_claim_hold_and_starts_on_its_first_reading_with_none() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let status = core.status("alpha").unwrap();
    assert!(!status.held.contains(&"foreign-claim".to_string()));
    assert_eq!(status.foreign_claims, vec![]);

    let actions = core.handle(reading_with("alpha", secs(1), 1, vec![]));

    assert_eq!(starts(&actions), vec![("alpha".to_string(), 0)]);
    let status = core.status("alpha").unwrap();
    assert!(!status.held.contains(&"foreign-claim".to_string()));
    assert_eq!(status.foreign_claims, vec![]);
}

fn untraced_reading(
    project: &str,
    at: Duration,
    seen: Duration,
    work: usize,
    issues: &[&str],
) -> Event {
    Event::Reading {
        held: Vec::new(),
        held_on_route: 0,
        project: project.to_string(),
        at,
        seen,
        demand: Demand {
            recover: 0,
            research: 0,
            work,
            security: 0,
        },
        in_progress: BTreeMap::from([(Kind::Work, untraced(issues))]),
    }
}

#[test]
fn a_reading_taken_while_a_child_was_started_and_unclaimed_keeps_its_counts_but_not_its_lists() {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 1)))[0];

    let actions = core.handle(untraced_reading("alpha", secs(5), secs(3), 2, &["7"]));

    assert_eq!(written(&actions), vec![]);
    let status = core.status("alpha").unwrap();
    assert_eq!(status.held, Vec::<String>::new());
    assert_eq!(status.foreign_claims, vec![]);
    // Its Demand of 2 was taken: the first claim frees the turn for a start.
    let claimed = core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first,
        at: secs(6),
    });
    assert_eq!(starts(&claimed).len(), 1);
}

/// A Core whose Child was started at 10s and has not yet claimed.
fn with_child_started_at_ten() -> (Core, ChildId) {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));
    let child = started(&core.handle(reading_seen(
        "alpha",
        secs(10),
        secs(1),
        Demand {
            recover: 0,
            research: 0,
            work: 1,
            security: 0,
        },
    )))[0];
    (core, child)
}

fn assert_not_held_and_untouched(core: &Core, actions: &[Action]) {
    assert_eq!(written(actions), vec![]);
    let status = core.status("alpha").unwrap();
    assert_eq!(status.held, Vec::<String>::new());
    assert_eq!(status.foreign_claims, vec![]);
}

#[test]
fn a_reading_that_began_before_the_child_started_loses_its_lists() {
    let (mut core, _) = with_child_started_at_ten();

    let actions = core.handle(untraced_reading("alpha", secs(12), secs(5), 1, &["7"]));

    assert_not_held_and_untouched(&core, &actions);
}

#[test]
fn a_reading_that_ended_after_the_child_claimed_loses_its_lists() {
    let (mut core, child) = with_child_started_at_ten();
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child,
        at: secs(12),
    });

    let actions = core.handle(untraced_reading("alpha", secs(14), secs(11), 1, &["7"]));

    assert_not_held_and_untouched(&core, &actions);
}

#[test]
fn a_reading_that_overlapped_a_child_that_exited_without_claiming_loses_its_lists() {
    let (mut core, child) = with_child_started_at_ten();
    core.handle(Event::ChildEnded {
        child,
        at: secs(12),
    });

    let actions = core.handle(untraced_reading("alpha", secs(14), secs(11), 0, &["7"]));

    assert_not_held_and_untouched(&core, &actions);
}

#[test]
fn a_child_whose_turn_expired_unclaimed_keeps_discarding_lists_until_it_claims() {
    let (mut core, child) = with_child_started_at_ten();
    core.handle(turn_timer(child, 130));

    let first = core.handle(untraced_reading("alpha", secs(140), secs(135), 1, &["7"]));
    let second = core.handle(untraced_reading("alpha", secs(200), secs(190), 1, &["7"]));
    assert_not_held_and_untouched(&core, &first);
    assert_not_held_and_untouched(&core, &second);

    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child,
        at: secs(210),
    });
    let after = core.handle(untraced_reading("alpha", secs(230), secs(220), 1, &["7"]));
    assert_eq!(written(&after).len(), 1);
    assert_eq!(core.status("alpha").unwrap().held, vec!["foreign-claim"]);
}

#[test]
fn a_reading_wholly_before_a_child_started_is_used_in_full() {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));

    // The Child its own fill starts does not discard it.
    let actions = core.handle(untraced_reading("alpha", secs(2), secs(1), 1, &["7"]));

    assert_eq!(written(&actions).len(), 1);
    assert_eq!(core.status("alpha").unwrap().held, vec!["foreign-claim"]);
}

#[test]
fn a_reading_delivered_late_that_was_answered_before_a_child_started_is_used_in_full() {
    let (mut core, _) = with_child_started_at_ten();

    let actions = core.handle(untraced_reading("alpha", secs(9), secs(5), 1, &["7"]));

    assert_eq!(written(&actions).len(), 1);
    assert_eq!(core.status("alpha").unwrap().held, vec!["foreign-claim"]);
}

#[test]
fn a_reading_wholly_after_a_child_claimed_or_exited_is_used_in_full() {
    let (mut core, child) = with_child_started_at_ten();
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child,
        at: secs(12),
    });

    let actions = core.handle(untraced_reading("alpha", secs(13), secs(12), 0, &["7"]));

    assert_eq!(written(&actions).len(), 1);
    assert_eq!(core.status("alpha").unwrap().held, vec!["foreign-claim"]);

    let (mut core, child) = with_child_started_at_ten();
    core.handle(Event::ChildEnded {
        child,
        at: secs(12),
    });

    let actions = core.handle(untraced_reading("alpha", secs(13), secs(12), 0, &["7"]));

    assert_eq!(written(&actions).len(), 1);
    let status = core.status("alpha").unwrap();
    assert_eq!(status.held, vec!["foreign-claim"]);
    assert_eq!(status.foreign_claims, vec![claim("7", Kind::Work)]);
}

#[test]
fn a_child_started_at_the_moment_a_reading_was_answered_still_discards_its_lists() {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading_seen(
        "alpha",
        secs(1),
        secs(1),
        Demand {
            recover: 0,
            research: 0,
            work: 2,
            security: 0,
        },
    )))[0];
    // The claim starts the second Child at 5s, the very moment the reading is answered.
    let claimed = core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first,
        at: secs(5),
    });
    assert_eq!(starts(&claimed).len(), 1);

    let actions = core.handle(untraced_reading("alpha", secs(5), secs(5), 2, &["7"]));

    assert_not_held_and_untouched(&core, &actions);
}

#[test]
fn a_discarded_reading_with_empty_lists_keeps_the_hold_until_a_clean_one_releases_it() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let a = started(&core.handle(reading("alpha", secs(1), 2)))[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: a,
        at: secs(2),
    });
    // A exits at 10s and its Slot starts B in the same turn.
    let exited = core.handle(Event::ChildEnded {
        child: a,
        at: secs(10),
    });
    let b = started(&exited)[0];
    // Delivered late: answered at 9s, before B started, and seen after A claimed.
    // A Hold blocks every start, so only a late reading Holds beside a mid-claim Child.
    let held = core.handle(untraced_reading("alpha", secs(9), secs(5), 1, &["7"]));
    assert_eq!(written(&held).len(), 1);
    assert_eq!(core.status("alpha").unwrap().held, vec!["foreign-claim"]);

    let discarded = core.handle(reading_seen(
        "alpha",
        secs(12),
        secs(11),
        Demand {
            recover: 0,
            research: 0,
            work: 1,
            security: 0,
        },
    ));

    assert_eq!(written(&discarded), vec![]);
    let status = core.status("alpha").unwrap();
    assert_eq!(status.held, vec!["foreign-claim"]);
    assert_eq!(status.foreign_claims, vec![claim("7", Kind::Work)]);

    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: b,
        at: secs(13),
    });
    let released = core.handle(reading_seen(
        "alpha",
        secs(15),
        secs(14),
        Demand {
            recover: 0,
            research: 0,
            work: 1,
            security: 0,
        },
    ));

    assert_eq!(
        written(&released),
        vec![publish(foreign_ended("alpha", &[("work", "7")]))],
    );
    let status = core.status("alpha").unwrap();
    assert_eq!(status.held, Vec::<String>::new());
    assert_eq!(status.foreign_claims, vec![]);
}

#[test]
fn a_discarded_reading_naming_another_issue_leaves_the_held_names_unchanged() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let a = started(&core.handle(reading("alpha", secs(1), 2)))[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: a,
        at: secs(2),
    });
    // A exits at 10s and its Slot starts B in the same turn.
    core.handle(Event::ChildEnded {
        child: a,
        at: secs(10),
    });
    // Delivered late, as above, to Hold on "7" while B is mid-claim.
    core.handle(untraced_reading("alpha", secs(9), secs(5), 1, &["7"]));

    // B has not claimed, so "8" is not trusted.
    let discarded = core.handle(untraced_reading("alpha", secs(12), secs(11), 1, &["8"]));

    assert_eq!(written(&discarded), vec![]);
    let status = core.status("alpha").unwrap();
    assert_eq!(status.held, vec!["foreign-claim"]);
    assert_eq!(status.foreign_claims, vec![claim("7", Kind::Work)]);
}

#[test]
fn a_claim_after_a_clean_reading_following_creation_carries_the_created_stamp_time() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(state_directory(
        "alpha",
        StateDirectory::Created {
            stamped_at_unix: STAMPED_AT,
        },
        secs(0),
    ));
    core.handle(reading("alpha", secs(1), 0));

    let actions = core.handle(reading_with(
        "alpha",
        secs(2),
        1,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    assert_eq!(
        written(&actions),
        vec![publish(foreign_held(
            "alpha",
            &[("work", "7")],
            "not-katabatic",
            Some(STAMPED_AT_TEXT)
        ))],
    );
}

#[test]
fn a_claim_in_a_directory_that_was_already_stamped_carries_that_stamp_time() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(state_directory(
        "alpha",
        StateDirectory::Stamped {
            at_unix: STAMPED_AT,
        },
        secs(0),
    ));

    let actions = core.handle(reading_with(
        "alpha",
        secs(1),
        1,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    assert_eq!(
        written(&actions),
        vec![publish(foreign_held(
            "alpha",
            &[("work", "7")],
            "not-katabatic",
            Some(STAMPED_AT_TEXT)
        ))],
    );
}

#[test]
fn a_claim_in_a_directory_without_a_stamp_has_no_stamp_time() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(state_directory("alpha", StateDirectory::Unstamped, secs(0)));

    let actions = core.handle(reading_with(
        "alpha",
        secs(1),
        1,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    assert_eq!(
        written(&actions),
        vec![publish(foreign_held(
            "alpha",
            &[("work", "7")],
            "not-katabatic",
            None
        ))],
    );
}

#[test]
fn the_history_lasts_while_the_claims_change_and_is_gone_when_the_hold_ends() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(state_directory(
        "alpha",
        StateDirectory::Created {
            stamped_at_unix: STAMPED_AT,
        },
        secs(0),
    ));
    core.handle(reading_with(
        "alpha",
        secs(1),
        1,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    core.handle(reading_with(
        "alpha",
        secs(2),
        1,
        vec![(Kind::Work, untraced(&["8"]))],
    ));
    let while_changed = core.status("alpha").unwrap().foreign_claim_hold;
    core.handle(reading("alpha", secs(3), 1));

    assert_eq!(while_changed, Some(ForeignClaimHistory::AlreadyInProgress));
    assert_eq!(core.status("alpha").unwrap().foreign_claim_hold, None);
}

#[test]
fn a_project_disabled_and_reenabled_before_its_first_reading_still_holds_as_already_in_progress() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(state_directory(
        "alpha",
        StateDirectory::Created {
            stamped_at_unix: STAMPED_AT,
        },
        secs(0),
    ));
    let mut disabled = project("alpha");
    disabled.enabled = false;
    core.handle(Event::Configured {
        config: config(2, vec![disabled]),
        at: secs(1),
    });
    core.handle(Event::Configured {
        config: config(2, vec![project("alpha")]),
        at: secs(2),
    });

    core.handle(reading_with(
        "alpha",
        secs(3),
        1,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    assert_eq!(
        core.status("alpha").unwrap().foreign_claim_hold,
        Some(ForeignClaimHistory::AlreadyInProgress)
    );
}

#[test]
fn a_recover_child_holds_the_starting_turn_until_it_claims_and_nothing_else_starts_meanwhile() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));

    let first = core.handle(reading_of(
        "alpha",
        secs(1),
        Demand {
            recover: 1,
            research: 0,
            work: 2,
            security: 0,
        },
    ));
    assert_eq!(kinds(&first), vec![Kind::Recover]);
    let recoverer = started(&first)[0];

    let later = core.handle(reading_of(
        "alpha",
        secs(5),
        Demand {
            recover: 1,
            research: 0,
            work: 2,
            security: 0,
        },
    ));
    assert_eq!(starts(&later), vec![]);

    let after = core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: recoverer,
        at: secs(6),
    });
    assert_eq!(kinds(&after), vec![Kind::Work]);
}

#[test]
fn a_running_recover_child_fills_the_pool_so_another_project_starts_only_when_it_ends() {
    let (mut core, _) = core_at(config(1, vec![project("alpha"), project("beta")]), secs(0));
    let first = core.handle(reading_of(
        "alpha",
        secs(1),
        Demand {
            recover: 1,
            research: 0,
            work: 0,
            security: 0,
        },
    ));
    let recoverer = started(&first)[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: recoverer,
        at: secs(2),
    });

    let beta = core.handle(reading("beta", secs(3), 1));
    assert_eq!(starts(&beta), vec![]);

    let after = core.handle(Event::ChildEnded {
        child: recoverer,
        at: secs(10),
    });
    assert_eq!(starts(&after), vec![("beta".to_string(), 0)]);
}

#[test]
fn a_running_recover_child_counts_in_its_projects_share_so_the_next_slot_goes_to_the_other() {
    let (mut core, _) = core_at(config(2, vec![project("alpha"), project("beta")]), secs(0));
    let first = core.handle(reading_of(
        "alpha",
        secs(1),
        Demand {
            recover: 1,
            research: 0,
            work: 2,
            security: 0,
        },
    ));
    let recoverer = started(&first)[0];
    core.handle(reading("beta", secs(2), 2));
    // Beta has never started, so it gets this slot whether or not recover counts
    // in alpha's share; only the final assertion tells the two apart.
    let second = core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: recoverer,
        at: secs(3),
    });
    let worker = started(&second)[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: worker,
        at: secs(4),
    });

    let after = core.handle(Event::ChildEnded {
        child: worker,
        at: secs(10),
    });

    assert_eq!(starts(&after), vec![("beta".to_string(), 1)]);
}

#[test]
fn a_security_child_holds_the_starting_turn_until_its_claim_of_a_source_and_nothing_else_starts_meanwhile()
 {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    let first = core.handle(reading_of(
        "alpha",
        secs(1),
        Demand {
            recover: 0,
            security: 1,
            research: 0,
            work: 2,
        },
    ));
    let scanner = started(&first)[0];
    assert_eq!(kinds(&first), vec![Kind::Security]);
    assert_eq!(core.starting_turn(), Some(scanner));

    let later = core.handle(reading_of(
        "alpha",
        secs(5),
        Demand {
            recover: 0,
            security: 1,
            research: 0,
            work: 2,
        },
    ));
    assert_eq!(starts(&later), vec![]);

    let after = core.handle(Event::ChildClaimed {
        subject: Subject::Source("web".into()),
        child: scanner,
        at: secs(6),
    });
    assert_eq!(kinds(&after), vec![Kind::Work]);
}

#[test]
fn a_running_security_child_counts_in_its_projects_share_so_the_next_slot_goes_to_the_other() {
    let (mut core, _) = core_at(config(2, vec![project("alpha"), project("beta")]), secs(0));
    let first = core.handle(reading_of(
        "alpha",
        secs(1),
        Demand {
            recover: 0,
            security: 1,
            research: 0,
            work: 2,
        },
    ));
    let scanner = started(&first)[0];
    core.handle(reading("beta", secs(2), 2));
    let second = core.handle(Event::ChildClaimed {
        subject: Subject::Source("web".into()),
        child: scanner,
        at: secs(3),
    });
    let worker = started(&second)[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: worker,
        at: secs(4),
    });

    let after = core.handle(Event::ChildEnded {
        child: worker,
        at: secs(10),
    });

    assert_eq!(starts(&after), vec![("beta".to_string(), 1)]);
}

#[test]
fn a_security_child_counts_against_its_projects_cap() {
    let capped = ProjectConfig {
        cap: Some(2),
        ..project("alpha")
    };
    let (mut core, _) = core_at(config(4, vec![capped]), secs(0));
    let first = core.handle(reading_of(
        "alpha",
        secs(1),
        Demand {
            recover: 0,
            security: 1,
            research: 0,
            work: 3,
        },
    ));
    let scanner = started(&first)[0];
    let second = core.handle(Event::ChildClaimed {
        subject: Subject::Source("web".into()),
        child: scanner,
        at: secs(2),
    });
    let worker = started(&second)[0];
    let third = core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: worker,
        at: secs(3),
    });

    assert_eq!(kinds(&second), vec![Kind::Work]);
    assert_eq!(starts(&third), vec![]);
    assert_eq!(core.status("alpha").unwrap().running, 2);
}

#[test]
fn a_project_with_a_cap_of_one_runs_recover_security_research_and_work_one_at_a_time_in_that_order()
{
    let capped = ProjectConfig {
        cap: Some(1),
        ..project("alpha")
    };
    let (mut core, _) = core_at(config(4, vec![capped]), secs(0));
    let demand = Demand {
        recover: 1,
        security: 1,
        research: 1,
        work: 1,
    };
    let first = without_changes(core.handle(reading_of("alpha", secs(1), demand)));
    let mut kinds = Vec::new();
    let mut latest = first;
    let mut at = 2;
    while let [Action::StartChild { child, kind, .. }, ..] = latest[..] {
        kinds.push(kind);
        let claimed = core.handle(Event::ChildClaimed {
            child,
            at: secs(at),
            subject: Subject::Issue(at.to_string()),
        });
        assert_eq!(starts(&claimed), vec![]);
        latest = core.handle(Event::ChildEnded {
            child,
            at: secs(at + 1),
        });
        at += 2;
    }

    assert_eq!(
        kinds,
        vec![Kind::Recover, Kind::Security, Kind::Research, Kind::Work]
    );
}

/// Starts and claims the one Child of `kind` that a single unit of Demand calls for.
fn child_of(core: &mut Core, kind: Kind) -> ChildId {
    let mut demand = Demand {
        recover: 0,
        research: 0,
        work: 0,
        security: 0,
    };
    match kind {
        Kind::Recover => demand.recover = 1,
        Kind::Security => demand.security = 1,
        Kind::Research => demand.research = 1,
        Kind::Work => demand.work = 1,
        Kind::Unknown => unreachable!("no Demand starts a Child of a kind it does not know"),
    }
    let actions = core.handle(reading_of("alpha", secs(1), demand));
    let child = started(&actions)[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child,
        at: secs(2),
    });
    child
}

fn settled(child: ChildId, issue: &str, outcome: RecoverOutcome) -> Event {
    Event::RecoverSettled {
        child,
        issue: issue.into(),
        outcome,
        at: secs(10),
    }
}

#[test]
fn a_recover_child_that_settled_landed_writes_one_outcome_naming_its_project_and_issue() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let child = child_of(&mut core, Kind::Recover);

    let actions = core.handle(settled(child, "7", RecoverOutcome::Landed));

    assert_eq!(
        written(&actions),
        vec![publish(events::Event::RecoverOutcome {
            project: "alpha".into(),
            issue: "7".into(),
            outcome: "landed".into(),
        })]
    );
}

#[test]
fn a_recover_child_that_settled_released_or_parked_writes_that_outcome() {
    for (outcome, name) in [
        (RecoverOutcome::Released, "released"),
        (RecoverOutcome::Parked, "parked"),
    ] {
        let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
        let child = child_of(&mut core, Kind::Recover);

        let actions = core.handle(settled(child, "9", outcome));

        assert_eq!(
            written(&actions),
            vec![publish(events::Event::RecoverOutcome {
                project: "alpha".into(),
                issue: "9".into(),
                outcome: name.into(),
            })]
        );
    }
}

#[test]
fn a_recover_child_that_exits_without_settling_writes_no_outcome() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let child = child_of(&mut core, Kind::Recover);

    let actions = core.handle(Event::ChildEnded {
        child,
        at: secs(10),
    });

    assert!(
        !published(&actions)
            .iter()
            .any(|e| matches!(e, events::Event::RecoverOutcome { .. }))
    );
}

#[test]
fn a_research_or_work_child_writes_no_outcome_even_when_a_settle_was_reported() {
    for kind in [Kind::Research, Kind::Work] {
        let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
        let child = child_of(&mut core, kind);

        let actions = core.handle(settled(child, "7", RecoverOutcome::Landed));

        assert_eq!(written(&actions), vec![]);
    }
}

#[test]
fn after_a_settled_recover_child_ends_its_slot_goes_to_the_next_start() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let first = core.handle(reading_of(
        "alpha",
        secs(1),
        Demand {
            recover: 1,
            research: 0,
            work: 1,
            security: 0,
        },
    ));
    let recoverer = started(&first)[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: recoverer,
        at: secs(2),
    });
    core.handle(settled(recoverer, "7", RecoverOutcome::Landed));

    let after = core.handle(Event::ChildEnded {
        child: recoverer,
        at: secs(11),
    });

    assert_eq!(kinds(&after), vec![Kind::Work]);
}

#[test]
fn a_settle_arriving_after_the_recover_child_ended_writes_no_outcome() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let child = child_of(&mut core, Kind::Recover);
    core.handle(Event::ChildEnded {
        child,
        at: secs(10),
    });

    let actions = core.handle(settled(child, "7", RecoverOutcome::Landed));

    assert_eq!(written(&actions), vec![]);
}

fn next_probes_after_idle_readings(core: &mut Core, count: usize) -> Vec<Duration> {
    let mut at = secs(0);
    (0..count)
        .map(|_| {
            core.handle(reading("alpha", at, 0));
            let next = core.status("alpha").unwrap().next_probe.unwrap();
            let gap = next - at;
            at = next;
            gap
        })
        .collect()
}

#[test]
fn successive_empty_readings_space_the_probes_out_to_the_idle_ceiling() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    let gaps = next_probes_after_idle_readings(&mut core, 8);

    assert_eq!(
        gaps,
        [60, 120, 240, 480, 600, 600, 600, 600].map(secs).to_vec()
    );
}

#[test]
fn a_reading_with_demand_returns_the_probe_interval_to_the_base() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let idle = next_probes_after_idle_readings(&mut core, 3);
    assert_eq!(idle, [60, 120, 240].map(secs).to_vec());

    core.handle(reading_of(
        "alpha",
        secs(1000),
        Demand {
            recover: 0,
            research: 1,
            work: 0,
            security: 0,
        },
    ));
    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(1060)));

    core.handle(reading("alpha", secs(1060), 0));
    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(1120)));
    core.handle(reading("alpha", secs(1120), 0));
    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(1240)));
}

#[test]
fn a_reading_with_demand_while_the_pool_is_full_times_the_next_probe_one_idle_ceiling_on() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let first = core.handle(reading("alpha", secs(1), 2));
    let actions = claiming_each(&mut core, first, secs(2));
    assert_eq!(started(&actions).len(), 2);

    core.handle(reading("alpha", secs(100), 1));

    let status = core.status("alpha").unwrap();
    assert_eq!(status.next_probe, Some(secs(700)));
    assert_eq!(status.probe_interval, Some(secs(600)));
}

#[test]
fn a_project_with_a_longer_idle_ceiling_of_its_own_is_slowed_to_it_while_the_pool_is_full() {
    let patient = ProjectConfig {
        idle_ceiling: Some(secs(1800)),
        ..project("alpha")
    };
    let (mut core, _) = core_at(config(2, vec![patient]), secs(0));
    let first = core.handle(reading("alpha", secs(1), 2));
    claiming_each(&mut core, first, secs(2));

    core.handle(reading("alpha", secs(100), 1));

    let status = core.status("alpha").unwrap();
    assert_eq!(status.next_probe, Some(secs(1900)));
    assert_eq!(status.probe_interval, Some(secs(1800)));
}

#[test]
fn a_reading_with_demand_once_a_slot_is_free_returns_a_slowed_probe_interval_to_the_base() {
    let (mut core, _) = core_at(config(3, vec![project("alpha"), project("beta")]), secs(0));
    let first = core.handle(reading("beta", secs(1), 3));
    let betas = started(&claiming_each(&mut core, first, secs(2)));
    assert_eq!(betas.len(), 3);

    core.handle(reading("alpha", secs(100), 1));
    assert_eq!(
        core.status("alpha").unwrap().probe_interval,
        Some(secs(600))
    );

    // The first freed Slot goes to alpha's Child, the second stays free.
    for (child, at) in betas.into_iter().zip([150, 160]) {
        core.handle(Event::ChildEnded {
            child,
            at: secs(at),
        });
    }
    core.handle(reading("alpha", secs(200), 1));

    let status = core.status("alpha").unwrap();
    assert_eq!(status.next_probe, Some(secs(260)));
    assert_eq!(status.probe_interval, Some(secs(60)));
}

/// Fills a Pool of one with a Child of `beta`, claimed, so the Pool is full.
fn fill_the_pool_with_beta(core: &mut Core, at: Duration) {
    let first = core.handle(reading("beta", at, 1));
    assert_eq!(started(&claiming_each(core, first, at + secs(1))).len(), 1);
}

fn two_projects_in_a_pool_of_one() -> Config {
    config(1, vec![project("alpha"), project("beta")])
}

#[test]
fn readings_with_no_demand_while_the_pool_is_full_still_space_the_probes_out_gradually() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let first = core.handle(reading("alpha", secs(1), 1));
    claiming_each(&mut core, first, secs(2));
    let mut at = secs(100);

    let gaps: Vec<Duration> = (0..6)
        .map(|_| {
            core.handle(reading("alpha", at, 0));
            let next = core.status("alpha").unwrap().next_probe.unwrap();
            let gap = next - at;
            at = next;
            gap
        })
        .collect();

    assert_eq!(gaps, [60, 120, 240, 480, 600, 600].map(secs).to_vec());
}

#[test]
fn an_empty_reading_after_a_slowed_one_keeps_the_ceiling_interval() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let first = core.handle(reading("alpha", secs(1), 1));
    claiming_each(&mut core, first, secs(2));
    core.handle(reading("alpha", secs(100), 1));
    assert_eq!(
        core.status("alpha").unwrap().probe_interval,
        Some(secs(600))
    );

    core.handle(reading("alpha", secs(700), 0));

    let status = core.status("alpha").unwrap();
    assert_eq!(status.next_probe, Some(secs(1300)));
    assert_eq!(status.probe_interval, Some(secs(600)));
}

#[test]
fn a_held_project_keeps_the_base_probe_interval_while_the_pool_is_full() {
    let (mut core, _) = core_at(two_projects_in_a_pool_of_one(), secs(0));
    fill_the_pool_with_beta(&mut core, secs(1));
    core.handle(held("alpha", "quota", secs(50)));

    core.handle(reading("alpha", secs(100), 1));

    let status = core.status("alpha").unwrap();
    assert_eq!(status.next_probe, Some(secs(160)));
    assert_eq!(status.probe_interval, Some(secs(60)));
}

#[test]
fn a_backing_off_project_keeps_the_base_probe_interval_while_the_pool_is_full() {
    let (mut core, _) = core_at(two_projects_in_a_pool_of_one(), secs(0));
    backing_off_alpha(&mut core, work_demand(10));
    assert!(core.status("alpha").unwrap().backing_off);
    fill_the_pool_with_beta(&mut core, secs(40));

    core.handle(reading("alpha", secs(100), 1));

    let status = core.status("alpha").unwrap();
    assert_eq!(status.next_probe, Some(secs(160)));
    assert_eq!(status.probe_interval, Some(secs(60)));
}

#[test]
fn failed_probes_while_the_pool_is_full_keep_their_own_doubling_and_a_reset_is_still_waited_for() {
    let (mut core, _) = core_at(two_projects_in_a_pool_of_one(), secs(0));
    fill_the_pool_with_beta(&mut core, secs(1));
    let mut at = secs(100);

    let gaps: Vec<Duration> = (0..5)
        .map(|_| {
            core.handle(failed_probe("alpha", at));
            let next = core.status("alpha").unwrap().next_probe.unwrap();
            let gap = next - at;
            at = next;
            gap
        })
        .collect();
    assert_eq!(gaps, [60, 120, 240, 300, 300].map(secs).to_vec());

    core.handle(refused_probe("alpha", at, Some(at + secs(4000))));
    assert_eq!(
        core.status("alpha").unwrap().next_probe,
        Some(at + secs(4000))
    );
}

#[test]
fn an_asleep_project_stays_unprobed_while_the_pool_is_full() {
    let sleeper = ProjectConfig {
        awake_window: daily(9, 17),
        ..project("alpha")
    };
    let config = Config {
        wall_origin: hours(10),
        ..config(1, vec![sleeper, project("beta")])
    };
    let (mut core, _) = core_at(config, secs(0));
    fill_the_pool_with_beta(&mut core, secs(1));
    core.handle(reading("alpha", secs(100), 1));
    core.handle(fired(window("alpha"), hours(7)));
    assert!(core.status("alpha").unwrap().asleep);

    let actions = core.handle(fired(Timer::Probe("alpha".into()), hours(8)));

    assert_eq!(actions, vec![]);
}

#[test]
fn a_project_at_its_cap_with_room_in_the_pool_keeps_the_base_probe_interval() {
    let capped = ProjectConfig {
        cap: Some(1),
        ..project("alpha")
    };
    let (mut core, _) = core_at(config(3, vec![capped]), secs(0));
    let first = core.handle(reading("alpha", secs(1), 3));
    assert_eq!(started(&claiming_each(&mut core, first, secs(2))).len(), 1);

    core.handle(reading("alpha", secs(100), 3));

    let status = core.status("alpha").unwrap();
    assert_eq!(status.running, 1);
    assert_eq!(status.next_probe, Some(secs(160)));
    assert_eq!(status.probe_interval, Some(secs(60)));
}

#[test]
fn a_child_starting_for_a_slowed_project_returns_its_probe_interval_to_the_base() {
    let (mut core, _) = core_at(config(2, vec![project("alpha"), project("beta")]), secs(0));
    let first = core.handle(reading("beta", secs(1), 2));
    let betas = started(&claiming_each(&mut core, first, secs(2)));
    core.handle(reading("alpha", secs(100), 1));
    let slowed = core.status("alpha").unwrap();
    assert_eq!(slowed.next_probe, Some(secs(700)));
    assert_eq!(slowed.probe_interval, Some(secs(600)));

    let actions = core.handle(Event::ChildEnded {
        child: betas[0],
        at: secs(150),
    });

    assert_eq!(starts(&actions), vec![("alpha".to_string(), 0)]);
    let status = core.status("alpha").unwrap();
    assert_eq!(status.next_probe, Some(secs(210)));
    assert_eq!(status.probe_interval, Some(secs(60)));
    assert!(actions.contains(&Action::SetTimer {
        timer: Timer::Probe("alpha".to_string()),
        at: secs(210),
    }));
}

#[test]
fn a_childs_exit_returns_its_slowed_projects_probe_interval_to_the_base() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let first = core.handle(reading("alpha", secs(1), 1));
    let child = started(&claiming_each(&mut core, first, secs(2)))[0];
    core.handle(reading("alpha", secs(100), 1));
    let slowed = core.status("alpha").unwrap();
    assert_eq!(slowed.next_probe, Some(secs(700)));
    // Held, so that the exit's own reset is the only change to the interval.
    core.handle(held("alpha", "quota", secs(150)));

    let actions = core.handle(Event::ChildEnded {
        child,
        at: secs(200),
    });

    let status = core.status("alpha").unwrap();
    assert_eq!(starts(&actions), vec![]);
    assert_eq!(status.next_probe, Some(secs(260)));
    assert_eq!(status.probe_interval, Some(secs(60)));
    assert!(actions.contains(&Action::SetTimer {
        timer: Timer::Probe("alpha".to_string()),
        at: secs(260),
    }));
}

/// A Pool of one filled by beta, alpha's reading slowed and alpha then Held, so
/// that beta's exit frees a Slot nobody may fill.
fn a_slot_nobody_may_fill(core: &mut Core) -> ChildId {
    let first = core.handle(reading("beta", secs(1), 1));
    let child = started(&claiming_each(core, first, secs(2)))[0];
    core.handle(reading("alpha", secs(100), 1));
    core.handle(held("alpha", "quota", secs(150)));
    child
}

#[test]
fn a_childs_exit_with_no_project_to_fill_the_slot_probes_the_slowed_projects_at_once() {
    let config = config(
        1,
        vec![
            project("alpha"),
            project("beta"),
            project("gamma"),
            project("delta"),
        ],
    );
    let (mut core, _) = core_at(config, secs(0));
    let child = a_slot_nobody_may_fill(&mut core);
    core.handle(reading("gamma", secs(101), 0));
    core.handle(held("delta", "quota", secs(102)));
    core.handle(reading("delta", secs(103), 1));

    let actions = core.handle(Event::ChildEnded {
        child,
        at: secs(200),
    });

    assert_eq!(starts(&actions), vec![]);
    assert_eq!(probes(&actions), vec!["alpha".to_string()]);
}

#[test]
fn a_childs_exit_that_leaves_a_slot_a_project_can_fill_makes_no_early_probe() {
    let (mut core, _) = core_at(two_projects_in_a_pool_of_one(), secs(0));
    let first = core.handle(reading("beta", secs(1), 1));
    let child = started(&claiming_each(&mut core, first, secs(2)))[0];
    core.handle(reading("alpha", secs(100), 1));

    let actions = core.handle(Event::ChildEnded {
        child,
        at: secs(200),
    });

    assert_eq!(starts(&actions), vec![("alpha".to_string(), 0)]);
    assert_eq!(probes(&actions), Vec::<String>::new());
}

#[test]
fn a_childs_exit_after_starting_was_stopped_makes_no_early_probe() {
    let (mut core, _) = core_at(two_projects_in_a_pool_of_one(), secs(0));
    let child = a_slot_nobody_may_fill(&mut core);
    core.handle(Event::StopStarting { at: secs(160) });

    let actions = core.handle(Event::ChildEnded {
        child,
        at: secs(200),
    });

    assert_eq!(probes(&actions), Vec::<String>::new());
}

#[test]
fn a_childs_exit_while_another_child_is_in_its_starting_turn_defers_the_early_probe_to_its_claim() {
    let config = config(3, vec![project("alpha"), project("beta"), project("gamma")]);
    let (mut core, _) = core_at(config, secs(0));
    let first = core.handle(reading("beta", secs(1), 3));
    let betas = started(&claiming_each(&mut core, first, secs(2)));
    assert_eq!(betas.len(), 3);
    core.handle(reading("alpha", secs(100), 1));
    core.handle(reading("gamma", secs(101), 1));
    core.handle(held("alpha", "quota", secs(150)));
    let filled = core.handle(Event::ChildEnded {
        child: betas[0],
        at: secs(200),
    });
    let gammas = started(&filled);
    assert_eq!(starts(&filled), vec![("gamma".to_string(), 0)]);

    let actions = core.handle(Event::ChildEnded {
        child: betas[1],
        at: secs(201),
    });

    assert_eq!(starts(&actions), vec![]);
    assert_eq!(probes(&actions), Vec::<String>::new());

    let claimed = core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: gammas[0],
        at: secs(202),
    });

    // Gamma is not probed: its start reset its slowed mark.
    assert_eq!(probes(&claimed), vec!["alpha".to_string()]);
}

#[test]
fn a_slowed_project_with_a_probe_in_flight_is_not_probed_again_by_a_childs_exit() {
    let (mut core, _) = core_at(two_projects_in_a_pool_of_one(), secs(0));
    let child = a_slot_nobody_may_fill(&mut core);
    let due = core.handle(fired(Timer::Probe("alpha".into()), secs(700)));
    assert_eq!(probes(&due), vec!["alpha".to_string()]);

    let actions = core.handle(Event::ChildEnded {
        child,
        at: secs(800),
    });

    assert_eq!(probes(&actions), Vec::<String>::new());
}

#[test]
fn a_slowed_project_that_is_asleep_is_not_probed_early() {
    let sleeper = ProjectConfig {
        awake_window: daily(9, 17),
        ..project("alpha")
    };
    let config = Config {
        wall_origin: hours(10),
        ..config(1, vec![sleeper, project("beta")])
    };
    let (mut core, _) = core_at(config, secs(0));
    let first = core.handle(reading("beta", secs(1), 1));
    let child = started(&claiming_each(&mut core, first, secs(2)))[0];
    core.handle(reading("alpha", secs(100), 1));
    core.handle(fired(window("alpha"), hours(7)));
    assert!(core.status("alpha").unwrap().asleep);

    let actions = core.handle(Event::ChildEnded {
        child,
        at: hours(7) + secs(10),
    });

    assert_eq!(probes(&actions), Vec::<String>::new());
}

#[test]
fn a_slowed_project_that_has_been_disabled_is_not_probed_early() {
    let (mut core, _) = core_at(two_projects_in_a_pool_of_one(), secs(0));
    let child = a_slot_nobody_may_fill(&mut core);
    configured(
        &mut core,
        config(1, vec![disabled("alpha"), project("beta")]),
        secs(160),
    );

    let actions = core.handle(Event::ChildEnded {
        child,
        at: secs(200),
    });

    assert_eq!(probes(&actions), Vec::<String>::new());
}

#[test]
fn an_early_probe_that_reads_nothing_does_not_bring_another_while_the_slot_stays_free() {
    let config = config(1, vec![project("alpha"), project("beta"), project("gamma")]);
    let (mut core, _) = core_at(config, secs(0));
    let child = a_slot_nobody_may_fill(&mut core);
    let ended = core.handle(Event::ChildEnded {
        child,
        at: secs(200),
    });
    assert_eq!(probes(&ended), vec!["alpha".to_string()]);

    let empty = core.handle(reading("alpha", secs(210), 0));
    let later = core.handle(reading("gamma", secs(220), 0));

    assert_eq!(probes(&empty), Vec::<String>::new());
    assert_eq!(probes(&later), Vec::<String>::new());
}

#[test]
fn an_early_probe_that_fails_does_not_bring_another_while_the_slot_stays_free() {
    let config = config(1, vec![project("alpha"), project("beta"), project("gamma")]);
    let (mut core, _) = core_at(config, secs(0));
    let child = a_slot_nobody_may_fill(&mut core);
    let ended = core.handle(Event::ChildEnded {
        child,
        at: secs(200),
    });
    assert_eq!(probes(&ended), vec!["alpha".to_string()]);

    let failed = core.handle(failed_probe("alpha", secs(210)));
    let later = core.handle(reading("gamma", secs(220), 0));

    assert_eq!(probes(&failed), Vec::<String>::new());
    assert_eq!(probes(&later), Vec::<String>::new());
}

#[test]
fn the_reading_from_an_early_probe_times_the_next_probe_one_base_interval_on_with_the_pool_not_full()
 {
    // Cap 0 rather than a hold: a Held reading is never slowed, which would
    // hide whether the Pool being full is what decides the interval.
    let capped = ProjectConfig {
        cap: Some(0),
        ..project("alpha")
    };
    let (mut core, _) = core_at(config(1, vec![capped, project("beta")]), secs(0));
    let first = core.handle(reading("beta", secs(1), 1));
    let child = started(&claiming_each(&mut core, first, secs(2)))[0];
    core.handle(reading("alpha", secs(100), 1));
    let ended = core.handle(Event::ChildEnded {
        child,
        at: secs(200),
    });
    assert_eq!(probes(&ended), vec!["alpha".to_string()]);

    core.handle(reading("alpha", secs(210), 1));

    let status = core.status("alpha").unwrap();
    assert_eq!(status.next_probe, Some(secs(270)));
    assert_eq!(status.probe_interval, Some(secs(60)));
}

#[test]
fn the_reading_from_an_early_probe_times_the_next_probe_one_idle_ceiling_on_if_the_pool_has_filled_again()
 {
    let config = config(1, vec![project("alpha"), project("beta"), project("gamma")]);
    let (mut core, _) = core_at(config, secs(0));
    let child = a_slot_nobody_may_fill(&mut core);
    let ended = core.handle(Event::ChildEnded {
        child,
        at: secs(200),
    });
    assert_eq!(probes(&ended), vec!["alpha".to_string()]);
    let first = core.handle(reading("gamma", secs(205), 1));
    assert_eq!(
        started(&claiming_each(&mut core, first, secs(206))).len(),
        1
    );
    core.handle(hold_ended("alpha", "quota", secs(207)));

    core.handle(reading("alpha", secs(210), 1));

    let status = core.status("alpha").unwrap();
    assert_eq!(status.next_probe, Some(secs(810)));
    assert_eq!(status.probe_interval, Some(secs(600)));
}

#[test]
fn freed_slots_go_to_slowed_projects_by_weight_from_their_latest_readings_without_a_probe() {
    let config = config(
        3,
        vec![weighted("alpha", 2), weighted("gamma", 1), project("beta")],
    );
    let (mut core, _) = core_at(config, secs(0));
    let first = core.handle(reading("beta", secs(1), 3));
    let betas = started(&claiming_each(&mut core, first, secs(2)));
    assert_eq!(betas.len(), 3);
    core.handle(reading("alpha", secs(100), 5));
    core.handle(reading("gamma", secs(101), 5));
    for project in ["alpha", "gamma"] {
        assert_eq!(
            core.status(project).unwrap().probe_interval,
            Some(secs(600))
        );
    }

    let mut started_for = Vec::new();
    for (i, beta) in betas.into_iter().enumerate() {
        let at = 200 + 10 * i as u64;
        let actions = core.handle(Event::ChildEnded {
            child: beta,
            at: secs(at),
        });
        let claimed = claiming_each(&mut core, actions, secs(at + 1));
        assert!(!claimed.iter().any(|a| matches!(a, Action::Probe { .. })));
        started_for.extend(starts(&claimed).into_iter().map(|(project, _)| project));
    }

    started_for.sort();
    assert_eq!(started_for, ["alpha", "alpha", "gamma"]);
}

#[test]
fn a_foreign_claim_found_while_the_pool_is_full_holds_the_project_at_once() {
    let (mut core, _) = core_at(two_projects_in_a_pool_of_one(), secs(0));
    fill_the_pool_with_beta(&mut core, secs(1));

    let actions = core.handle(reading_with(
        "alpha",
        secs(100),
        1,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    assert_eq!(started(&actions), vec![]);
    let status = core.status("alpha").unwrap();
    assert_eq!(status.held, vec!["foreign-claim".to_string()]);
    assert_eq!(
        status.foreign_claims,
        vec![ForeignClaim {
            issue: "7".into(),
            kind: Kind::Work
        }]
    );
}

#[test]
fn a_project_with_a_longer_idle_ceiling_of_its_own_keeps_backing_off_past_the_hosts() {
    let patient = ProjectConfig {
        idle_ceiling: Some(secs(1800)),
        model_acct: None,
        awake_window: Vec::new(),
        ..project("alpha")
    };
    let (mut core, _) = core_at(config(2, vec![patient]), secs(0));

    let gaps = next_probes_after_idle_readings(&mut core, 7);

    assert_eq!(
        gaps,
        [60, 120, 240, 480, 960, 1800, 1800].map(secs).to_vec()
    );
}

#[test]
fn an_idle_ceiling_shorter_than_the_base_interval_is_taken_as_the_base() {
    let (mut core, _) = core_at(
        Config {
            idle_ceiling: secs(30),
            ..config(2, vec![project("alpha")])
        },
        secs(0),
    );

    let gaps = next_probes_after_idle_readings(&mut core, 4);

    assert_eq!(gaps, [60, 60, 60, 60].map(secs).to_vec());
}

#[test]
fn the_status_shows_the_probe_interval_in_force() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let interval = |core: &Core| core.status("alpha").unwrap().probe_interval;
    assert_eq!(interval(&core), Some(secs(60)));

    core.handle(reading("alpha", secs(1), 0));
    assert_eq!(interval(&core), Some(secs(60)));

    core.handle(reading("alpha", secs(61), 0));
    assert_eq!(interval(&core), Some(secs(120)));

    core.handle(reading("alpha", secs(181), 1));
    assert_eq!(interval(&core), Some(secs(60)));
}

#[test]
fn a_child_of_the_project_exiting_returns_the_probe_interval_to_the_base() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let child = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(reading("alpha", secs(61), 0));
    core.handle(reading("alpha", secs(121), 0));
    assert_eq!(
        core.status("alpha").unwrap().probe_interval,
        Some(secs(120))
    );

    core.handle(Event::ChildEnded {
        child,
        at: secs(200),
    });
    assert_eq!(core.status("alpha").unwrap().probe_interval, Some(secs(60)));

    core.handle(reading("alpha", secs(300), 0));
    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(360)));
    core.handle(reading("alpha", secs(360), 0));
    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(480)));
}

#[test]
fn a_child_of_the_project_exiting_pulls_a_far_off_probe_in_to_one_base_interval() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let child = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(reading("alpha", secs(61), 0));
    core.handle(reading("alpha", secs(121), 0));
    core.handle(reading("alpha", secs(241), 0));
    assert!(core.status("alpha").unwrap().next_probe > Some(secs(310)));

    let actions = core.handle(Event::ChildEnded {
        child,
        at: secs(250),
    });

    assert!(actions.contains(&Action::SetTimer {
        timer: Timer::Probe("alpha".to_string()),
        at: secs(310),
    }));
    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(310)));
}

#[test]
fn a_probe_pulled_in_by_a_child_exiting_waits_a_quarter_longer_at_the_largest_draw() {
    let (mut core, _) = core_drawing(config(2, vec![project("alpha")]), secs(0), Fixed(u32::MAX));
    let child = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(reading("alpha", secs(61), 0));
    core.handle(reading("alpha", secs(121), 0));
    core.handle(reading("alpha", secs(241), 0));

    let actions = core.handle(Event::ChildEnded {
        child,
        at: secs(250),
    });

    assert!(actions.contains(&Action::SetTimer {
        timer: Timer::Probe("alpha".to_string()),
        at: secs(325),
    }));
    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(325)));
}

#[test]
fn a_repeated_end_of_a_child_leaves_the_probe_interval_alone() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let child = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    // Readings that predate the exit, so the ended Child is still remembered.
    let unseen_idle = |at| {
        let none = Demand {
            recover: 0,
            research: 0,
            work: 0,
            security: 0,
        };
        reading_seen("alpha", at, secs(40), none)
    };
    core.handle(Event::ChildEnded {
        child,
        at: secs(50),
    });
    core.handle(unseen_idle(secs(110)));
    core.handle(unseen_idle(secs(170)));
    core.handle(unseen_idle(secs(290)));
    let interval = core.status("alpha").unwrap().probe_interval;
    assert_eq!(interval, Some(secs(240)));

    let actions = core.handle(Event::ChildEnded {
        child,
        at: secs(300),
    });

    assert!(!actions.iter().any(|a| matches!(a, Action::SetTimer { .. })));
    assert_eq!(core.status("alpha").unwrap().probe_interval, interval);
}

#[test]
fn a_child_of_the_project_exiting_during_its_probe_sets_no_timer() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let child = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(reading("alpha", secs(61), 0));
    let fired = core.handle(Event::TimerFired {
        timer: Timer::Probe("alpha".to_string()),
        at: secs(121),
    });
    assert_eq!(
        fired,
        vec![Action::Probe {
            project: "alpha".to_string()
        }]
    );
    assert_eq!(core.status("alpha").unwrap().next_probe, None);

    let actions = core.handle(Event::ChildEnded {
        child,
        at: secs(130),
    });

    assert!(!actions.iter().any(|a| matches!(a, Action::SetTimer { .. })));
    assert_eq!(core.status("alpha").unwrap().next_probe, None);
    core.handle(reading("alpha", secs(140), 0));
    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(200)));
}

#[test]
fn a_child_being_started_for_the_project_leaves_its_probe_interval_at_the_base() {
    let (mut core, _) = core_at(config(1, vec![project("alpha"), project("beta")]), secs(0));
    let beta_child = started(&core.handle(reading("beta", secs(1), 1)))[0];
    core.handle(reading("alpha", secs(2), 0));
    core.handle(reading("alpha", secs(62), 0));
    assert_eq!(
        core.status("alpha").unwrap().probe_interval,
        Some(secs(120))
    );
    core.handle(reading("alpha", secs(182), 1));

    let actions = core.handle(Event::ChildEnded {
        child: beta_child,
        at: secs(200),
    });

    assert_eq!(starts(&actions), vec![("alpha".to_string(), 0)]);
    assert_eq!(core.status("alpha").unwrap().probe_interval, Some(secs(60)));
    core.handle(reading("alpha", secs(300), 0));
    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(360)));
}

#[test]
fn a_new_configuration_returns_every_projects_probe_interval_to_the_new_base() {
    let both = || vec![project("alpha"), project("beta")];
    let (mut core, _) = core_at(config(2, both()), secs(0));
    for name in ["alpha", "beta"] {
        core.handle(reading(name, secs(1), 0));
        core.handle(reading(name, secs(61), 0));
        assert_eq!(core.status(name).unwrap().probe_interval, Some(secs(120)));
    }

    core.handle(Event::Configured {
        config: Config {
            base_interval: secs(30),
            ..config(2, both())
        },
        at: secs(100),
    });

    for name in ["alpha", "beta"] {
        assert_eq!(core.status(name).unwrap().probe_interval, Some(secs(30)));
        core.handle(reading(name, secs(200), 0));
        assert_eq!(core.status(name).unwrap().next_probe, Some(secs(230)));
    }
}

#[test]
fn a_new_configuration_pulls_a_far_off_probe_in_to_one_new_base_interval() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(reading("alpha", secs(1), 0));
    core.handle(reading("alpha", secs(61), 0));
    assert!(core.status("alpha").unwrap().next_probe > Some(secs(130)));

    let actions = core.handle(Event::Configured {
        config: Config {
            base_interval: secs(30),
            ..config(2, vec![project("alpha"), project("beta")])
        },
        at: secs(100),
    });

    let timers: Vec<_> = actions
        .iter()
        .filter(|a| {
            matches!(
                a,
                Action::SetTimer {
                    timer: Timer::Probe(_),
                    ..
                }
            )
        })
        .collect();
    assert!(timers.contains(&&Action::SetTimer {
        timer: Timer::Probe("alpha".to_string()),
        at: secs(130),
    }));
    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(130)));
    // beta is newly enabled: it is probed at once, with no timer set.
    assert_eq!(timers.len(), 1);
    assert!(actions.contains(&Action::Probe {
        project: "beta".to_string()
    }));
}

#[test]
fn a_childs_exit_leaves_another_projects_probe_interval_unchanged() {
    let (mut core, _) = core_at(config(2, vec![project("alpha"), project("beta")]), secs(0));
    let child = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(reading("beta", secs(2), 0));
    core.handle(reading("beta", secs(62), 0));
    assert_eq!(core.status("beta").unwrap().probe_interval, Some(secs(120)));
    let beta_probe = core.status("beta").unwrap().next_probe;

    let actions = core.handle(Event::ChildEnded {
        child,
        at: secs(100),
    });

    assert_eq!(core.status("beta").unwrap().probe_interval, Some(secs(120)));
    assert_eq!(core.status("beta").unwrap().next_probe, beta_probe);
    assert!(!actions.iter().any(|a| matches!(
        a,
        Action::SetTimer { timer: Timer::Probe(p), .. } if p == "beta"
    )));
    core.handle(reading("beta", secs(182), 0));
    assert_eq!(core.status("beta").unwrap().next_probe, Some(secs(422)));
}

fn failed_probe(project: &str, at: Duration) -> Event {
    Event::ProbeFailed {
        project: project.to_string(),
        at,
        seen: at,
        failure: ProbeFailure::Failed {
            cause: ProbeCause::Undecodable,
            output: None,
        },
    }
}

fn refused_probe(project: &str, at: Duration, reset: Option<Duration>) -> Event {
    Event::ProbeFailed {
        project: project.to_string(),
        at,
        seen: at,
        failure: ProbeFailure::RateLimited {
            reset,
            said: None,
            output: String::new(),
        },
    }
}

fn probe_events(actions: &[Action]) -> Vec<events::Event> {
    published(actions)
        .into_iter()
        .filter(|e| {
            matches!(
                e,
                events::Event::ProbeFailed { .. }
                    | events::Event::ProbeRateLimited { .. }
                    | events::Event::ProbeRecovered { .. }
                    | events::Event::SweepFailed { .. }
                    | events::Event::SweepRecovered { .. }
            )
        })
        .collect()
}

fn failed_because(project: &str, at: Duration, cause: ProbeCause, output: Option<&str>) -> Event {
    Event::ProbeFailed {
        project: project.to_string(),
        at,
        seen: at,
        failure: ProbeFailure::Failed {
            cause,
            output: output.map(str::to_string),
        },
    }
}

/// An answer as the Program reports it: the marker, then the reading it carries.
fn answered(core: &mut Core, project: &str, at: Duration) -> Vec<Action> {
    let mut actions = core.handle(Event::ProbeAnswered {
        project: project.to_string(),
        at,
    });
    actions.extend(core.handle(reading(project, at, 0)));
    actions
}

fn probe_failed_published(cause: &str) -> events::Event {
    events::Event::ProbeFailed {
        project: "alpha".to_string(),
        cause: cause.to_string(),
        code: None,
        signal: None,
        class: None,
        message: None,
        time_limit_seconds: None,
        output: None,
    }
}

fn probe_recovered_published() -> events::Event {
    events::Event::ProbeRecovered {
        project: "alpha".to_string(),
    }
}

fn probe_rate_limited_published() -> events::Event {
    events::Event::ProbeRateLimited {
        project: "alpha".to_string(),
        reset: None,
        output: String::new(),
    }
}

#[test]
fn a_probe_that_keeps_failing_is_published_once_until_an_answer() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let mut written = Vec::new();

    written.extend(probe_events(&core.handle(failed_probe("alpha", secs(10)))));
    written.extend(probe_events(&core.handle(failed_probe("alpha", secs(70)))));
    written.extend(probe_events(&answered(&mut core, "alpha", secs(130))));
    written.extend(probe_events(&answered(&mut core, "alpha", secs(190))));
    written.extend(probe_events(&core.handle(failed_probe("alpha", secs(250)))));

    assert_eq!(
        written,
        vec![
            probe_failed_published("undecodable"),
            probe_recovered_published(),
            probe_failed_published("undecodable"),
        ]
    );
}

#[test]
fn a_refusal_neither_starts_nor_ends_a_failing_period() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    let refused = core.handle(refused_probe("alpha", secs(10), None));
    let failed = core.handle(failed_probe("alpha", secs(70)));
    let refused_again = core.handle(refused_probe("alpha", secs(130), None));
    let failed_again = core.handle(failed_probe("alpha", secs(190)));

    assert_eq!(probe_events(&refused), vec![probe_rate_limited_published()]);
    assert_eq!(
        probe_events(&failed),
        vec![probe_failed_published("undecodable")]
    );
    assert_eq!(
        probe_events(&refused_again),
        vec![probe_rate_limited_published()]
    );
    assert_eq!(probe_events(&failed_again), vec![]);
}

#[test]
fn an_answer_after_a_refusal_in_a_failing_period_still_publishes_the_recovery() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let mut written = Vec::new();

    written.extend(probe_events(&core.handle(failed_probe("alpha", secs(10)))));
    written.extend(probe_events(&core.handle(refused_probe(
        "alpha",
        secs(70),
        None,
    ))));
    written.extend(probe_events(&core.handle(failed_probe("alpha", secs(130)))));
    written.extend(probe_events(&core.handle(refused_probe(
        "alpha",
        secs(190),
        None,
    ))));
    written.extend(probe_events(&answered(&mut core, "alpha", secs(250))));
    written.extend(probe_events(&core.handle(refused_probe(
        "alpha",
        secs(310),
        None,
    ))));
    written.extend(probe_events(&core.handle(failed_probe("alpha", secs(370)))));

    assert_eq!(
        written,
        vec![
            probe_failed_published("undecodable"),
            probe_rate_limited_published(),
            probe_rate_limited_published(),
            probe_recovered_published(),
            probe_rate_limited_published(),
            probe_failed_published("undecodable"),
        ]
    );
}

#[test]
fn only_the_first_answer_after_a_failure_publishes_the_recovery() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(failed_probe("alpha", secs(10)));

    let first = answered(&mut core, "alpha", secs(70));
    let second = answered(&mut core, "alpha", secs(130));

    assert_eq!(probe_events(&first), vec![probe_recovered_published()]);
    assert_eq!(probe_events(&second), vec![]);
}

#[test]
fn a_repeated_refusal_publishes_nothing_but_an_answer_between_two_refusals_resets_it() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    let first = core.handle(refused_probe("alpha", secs(10), None));
    let repeated = core.handle(refused_probe("alpha", secs(70), None));
    answered(&mut core, "alpha", secs(130));
    let after_answer = core.handle(refused_probe("alpha", secs(190), None));

    assert_eq!(probe_events(&first), vec![probe_rate_limited_published()]);
    assert_eq!(probe_events(&repeated), vec![]);
    assert_eq!(
        probe_events(&after_answer),
        vec![probe_rate_limited_published()]
    );
}

#[test]
fn a_probe_that_exited_publishes_its_code_and_the_launchers_words_and_output() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let cause = ProbeCause::Exited {
        code: Some(3),
        signal: None,
        class: Some("auth".to_string()),
        message: Some("token expired".to_string()),
    };

    let actions = core.handle(failed_because(
        "alpha",
        secs(10),
        cause,
        Some("/state/alpha/probe.log"),
    ));

    assert_eq!(
        probe_events(&actions),
        vec![events::Event::ProbeFailed {
            project: "alpha".to_string(),
            cause: "exited".to_string(),
            code: Some(3),
            signal: None,
            class: Some("auth".to_string()),
            message: Some("token expired".to_string()),
            time_limit_seconds: None,
            output: Some("/state/alpha/probe.log".to_string()),
        }]
    );
}

#[test]
fn a_probe_that_timed_out_publishes_its_time_limit() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    let actions = core.handle(failed_because(
        "alpha",
        secs(10),
        ProbeCause::TimedOut {
            time_limit: Duration::from_millis(90_500),
        },
        None,
    ));

    assert_eq!(
        probe_events(&actions),
        vec![events::Event::ProbeFailed {
            project: "alpha".to_string(),
            cause: "timed-out".to_string(),
            code: None,
            signal: None,
            class: None,
            message: None,
            time_limit_seconds: Some(90),
            output: None,
        }]
    );
}

#[test]
fn a_probe_killed_by_a_signal_publishes_the_signal_and_the_output() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    let actions = core.handle(failed_because(
        "alpha",
        secs(10),
        ProbeCause::Exited {
            code: None,
            signal: Some(9),
            class: None,
            message: None,
        },
        Some("/state/alpha/probe.log"),
    ));

    assert_eq!(
        probe_events(&actions),
        vec![events::Event::ProbeFailed {
            project: "alpha".to_string(),
            cause: "exited".to_string(),
            code: None,
            signal: Some(9),
            class: None,
            message: None,
            time_limit_seconds: None,
            output: Some("/state/alpha/probe.log".to_string()),
        }]
    );
}

#[test]
fn a_launchers_class_and_message_are_clipped_to_4096_bytes_on_a_character_boundary() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    let actions = core.handle(failed_because(
        "alpha",
        secs(10),
        ProbeCause::Exited {
            code: Some(1),
            signal: None,
            class: Some("x".repeat(5000)),
            message: Some("é".repeat(2100)),
        },
        None,
    ));

    let published = probe_events(&actions);
    let [events::Event::ProbeFailed { class, message, .. }] = published.as_slice() else {
        panic!("expected one probe-failed, got {published:?}");
    };
    assert_eq!(class.as_deref(), Some("x".repeat(4096).as_str()));
    assert_eq!(message.as_deref(), Some("é".repeat(2048).as_str()));
}

#[test]
fn a_refusal_publishes_the_reset_as_the_tracker_said_it_and_the_output() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    let actions = core.handle(Event::ProbeFailed {
        project: "alpha".to_string(),
        at: secs(10),
        seen: secs(10),
        failure: ProbeFailure::RateLimited {
            reset: Some(secs(4000)),
            said: Some("2025-12-17T20:00:00Z".to_string()),
            output: "/state/alpha/probe.log".to_string(),
        },
    });

    assert_eq!(
        probe_events(&actions),
        vec![events::Event::ProbeRateLimited {
            project: "alpha".to_string(),
            reset: Some("2025-12-17T20:00:00Z".to_string()),
            output: "/state/alpha/probe.log".to_string(),
        }]
    );
}

#[test]
fn a_stale_failure_still_publishes_probe_failed_when_no_failing_period_is_open() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(reading("alpha", secs(100), 0));

    let actions = core.handle(Event::ProbeFailed {
        project: "alpha".to_string(),
        at: secs(110),
        seen: secs(50),
        failure: ProbeFailure::Failed {
            cause: ProbeCause::Undecodable,
            output: None,
        },
    });

    assert_eq!(
        probe_events(&actions),
        vec![probe_failed_published("undecodable")]
    );
}

#[test]
fn the_probe_event_comes_before_the_timer_the_failure_sets() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    let actions = core.handle(failed_probe("alpha", secs(10)));

    let publish = actions
        .iter()
        .position(|a| matches!(a, Action::Publish(_)))
        .expect("a publish");
    let timer = actions
        .iter()
        .position(|a| matches!(a, Action::SetTimer { .. }))
        .expect("a timer");
    assert!(publish < timer);
}

#[test]
fn the_status_shows_a_failing_probe_from_the_failure_until_the_next_answer() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    assert!(!core.probe_failed("alpha"));

    core.handle(failed_probe("alpha", secs(10)));
    assert!(core.probe_failed("alpha"));

    core.handle(refused_probe("alpha", secs(70), None));
    assert!(core.probe_failed("alpha"));

    answered(&mut core, "alpha", secs(130));
    assert!(!core.probe_failed("alpha"));
}

#[test]
fn a_refusal_alone_does_not_show_a_failing_probe() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    core.handle(refused_probe("alpha", secs(10), None));

    assert!(!core.probe_failed("alpha"));
}
#[test]
fn a_refused_probe_with_a_reset_time_puts_the_next_probe_at_that_time() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(failed_probe("alpha", secs(0)));
    core.handle(failed_probe("alpha", secs(60)));

    let actions = core.handle(refused_probe("alpha", secs(180), Some(secs(4180))));

    let status = core.status("alpha").unwrap();
    assert_eq!(status.next_probe, Some(secs(4180)));
    assert_eq!(status.probe_interval, Some(secs(240)));
    assert!(actions.contains(&Action::SetTimer {
        timer: Timer::Probe("alpha".to_string()),
        at: secs(4180),
    }));
}

#[test]
fn successive_failed_probes_space_the_next_probes_out_to_the_backing_off_ceiling() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let mut at = secs(0);

    let gaps: Vec<Duration> = (0..6)
        .map(|_| {
            core.handle(failed_probe("alpha", at));
            let next = core.status("alpha").unwrap().next_probe.unwrap();
            let gap = next - at;
            at = next;
            gap
        })
        .collect();

    assert_eq!(gaps, [60, 120, 240, 300, 300, 300].map(secs).to_vec());
}

#[test]
fn a_reading_after_failed_probes_puts_the_next_probe_one_base_interval_on() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(failed_probe("alpha", secs(0)));
    core.handle(failed_probe("alpha", secs(60)));
    core.handle(failed_probe("alpha", secs(180)));
    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(420)));

    core.handle(reading("alpha", secs(420), 1));
    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(480)));

    core.handle(reading("alpha", secs(480), 0));
    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(540)));
    core.handle(reading("alpha", secs(540), 0));
    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(660)));
}

#[test]
fn a_child_exiting_while_the_latest_probe_failed_leaves_the_probe_interval_alone() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let child = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(failed_probe("alpha", secs(61)));
    core.handle(failed_probe("alpha", secs(121)));
    assert_eq!(
        core.status("alpha").unwrap().probe_interval,
        Some(secs(120))
    );
    let due = core.status("alpha").unwrap().next_probe;

    let actions = core.handle(Event::ChildEnded {
        child,
        at: secs(130),
    });

    assert_eq!(
        core.status("alpha").unwrap().probe_interval,
        Some(secs(120))
    );
    assert_eq!(core.status("alpha").unwrap().next_probe, due);
    assert!(!actions.iter().any(|a| matches!(
        a,
        Action::SetTimer {
            timer: Timer::Probe(_),
            ..
        }
    )));
}

#[test]
fn a_project_whose_latest_probe_failed_starts_nothing_until_a_success_reports_demand() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let child = started(&core.handle(reading("alpha", secs(1), 2)))[0];
    core.handle(failed_probe("alpha", secs(61)));

    let freed = core.handle(Event::ChildEnded {
        child,
        at: secs(70),
    });
    assert_eq!(starts(&freed), vec![]);

    let recovered = core.handle(reading("alpha", secs(121), 1));
    assert_eq!(starts(&recovered), vec![("alpha".to_string(), 0)]);
}

#[test]
fn a_failed_probe_leaves_a_running_child_alone() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(reading("alpha", secs(1), 1));

    let actions = core.handle(failed_probe("alpha", secs(61)));

    assert_eq!(
        actions,
        vec![
            Action::Publish(Box::new(probe_failed_published("undecodable"))),
            Action::SetTimer {
                timer: Timer::Probe("alpha".to_string()),
                at: secs(121),
            }
        ]
    );
    assert_eq!(core.status("alpha").unwrap().running, 1);
}

#[test]
fn the_status_shows_a_project_failing_to_probe_without_holding_it() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(reading("alpha", secs(1), 1));
    assert!(!core.status("alpha").unwrap().probe_failing);

    core.handle(failed_probe("alpha", secs(61)));
    let failing = core.status("alpha").unwrap();
    assert!(failing.probe_failing);
    assert_eq!(failing.held, Vec::<String>::new());

    core.handle(reading("alpha", secs(121), 0));
    assert!(!core.status("alpha").unwrap().probe_failing);
}

#[test]
fn a_held_project_whose_probe_fails_shows_both_and_ending_the_hold_leaves_it_failing() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(held("alpha", "quota", secs(1)));
    core.handle(failed_probe("alpha", secs(2)));

    let both = core.status("alpha").unwrap();
    assert_eq!(both.held, vec!["quota"]);
    assert!(both.probe_failing);

    core.handle(hold_ended("alpha", "quota", secs(3)));
    let failing = core.status("alpha").unwrap();
    assert_eq!(failing.held, Vec::<String>::new());
    assert!(failing.probe_failing);
}

#[test]
fn one_projects_failed_probe_leaves_what_is_started_for_another_unchanged() {
    let (mut core, _) = core_at(config(1, vec![project("alpha"), project("beta")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 2)))[0];
    core.handle(reading("beta", secs(2), 1));
    core.handle(failed_probe("beta", secs(3)));

    let freed = core.handle(Event::ChildEnded {
        child: first,
        at: secs(10),
    });

    assert_eq!(starts(&freed), vec![("alpha".to_string(), 0)]);
}

#[test]
fn a_new_configuration_leaves_a_failing_project_failing_and_without_demand() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(failed_probe("alpha", secs(0)));
    core.handle(failed_probe("alpha", secs(60)));
    let before = core.status("alpha").unwrap();

    let actions = core.handle(Event::Configured {
        config: config(2, vec![project("alpha")]),
        at: secs(70),
    });

    let status = core.status("alpha").unwrap();
    assert!(status.probe_failing);
    assert_eq!(status.probe_interval, before.probe_interval);
    assert_eq!(status.next_probe, before.next_probe);
    assert_eq!(starts(&actions), vec![]);
}

#[test]
fn a_probe_pulled_in_by_a_new_configuration_waits_a_quarter_longer_at_the_largest_draw() {
    let (mut core, _) = core_drawing(config(2, vec![project("alpha")]), secs(0), Fixed(u32::MAX));
    core.handle(reading("alpha", secs(1), 0));
    core.handle(reading("alpha", secs(61), 0));

    let actions = core.handle(Event::Configured {
        config: Config {
            base_interval: secs(40),
            ..config(2, vec![project("alpha")])
        },
        at: secs(100),
    });

    assert!(actions.contains(&Action::SetTimer {
        timer: Timer::Probe("alpha".to_string()),
        at: secs(150),
    }));
    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(150)));
}

#[test]
fn a_new_configuration_does_not_pull_in_a_rate_limit_wait() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(refused_probe("alpha", secs(0), Some(secs(3600))));

    let actions = core.handle(Event::Configured {
        config: config(2, vec![project("alpha")]),
        at: secs(70),
    });

    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(3600)));
    assert!(!actions.iter().any(|a| matches!(
        a,
        Action::SetTimer {
            timer: Timer::Probe(_),
            ..
        }
    )));
}

#[test]
fn a_refused_probe_with_no_reset_time_is_a_failed_reading() {
    let (mut refused, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let (mut failed, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    for at in [0, 60] {
        failed.handle(failed_probe("alpha", secs(at)));
        refused.handle(refused_probe("alpha", secs(at), None));
    }

    assert_eq!(refused.status("alpha"), failed.status("alpha"));
    assert_eq!(refused.status("alpha").unwrap().next_probe, Some(secs(180)));
}

#[test]
fn a_refused_probe_whose_reset_time_is_not_after_the_refusal_waits_the_failure_interval() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    for (at, reset, due) in [(100, 100, 160), (160, 90, 280)] {
        core.handle(refused_probe("alpha", secs(at), Some(secs(reset))));
        assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(due)));
    }
}

#[test]
fn a_refused_probe_with_a_reset_beyond_the_ceiling_still_waits_for_the_reset() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    core.handle(refused_probe("alpha", secs(0), Some(secs(3600))));

    let status = core.status("alpha").unwrap();
    assert_eq!(status.next_probe, Some(secs(3600)));
    assert_eq!(status.probe_interval, Some(secs(60)));
}

#[test]
fn a_work_child_that_finds_nothing_leaves_no_work_child_started_on_the_old_reading() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 2)));

    core.handle(Event::ChildFoundNothing {
        child: first[0],
        at: secs(10),
    });
    let actions = core.handle(Event::ChildEnded {
        child: first[0],
        at: secs(10),
    });

    assert_eq!(started(&actions), vec![]);
}

#[test]
fn a_research_child_that_finds_nothing_stops_research_while_others_still_run() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    let mut next = started(&core.handle(reading_of("alpha", secs(1), research_demand(5))));
    for at in [secs(2), secs(3)] {
        next = started(&core.handle(Event::ChildClaimed {
            subject: Subject::Issue("1".into()),
            child: next[0],
            at,
        }));
    }

    core.handle(Event::ChildFoundNothing {
        child: next[0],
        at: secs(10),
    });
    let actions = core.handle(Event::ChildEnded {
        child: next[0],
        at: secs(10),
    });

    assert_eq!(started(&actions), vec![]);
    assert_eq!(core.status("alpha").unwrap().running, 2);
}

/// Starts one work Child, which finds nothing and exits at 10s, with the reading of 1s still
/// holding Demand.
fn core_with_work_spent() -> Core {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 2)));
    core.handle(Event::ChildFoundNothing {
        child: first[0],
        at: secs(10),
    });
    core.handle(Event::ChildEnded {
        child: first[0],
        at: secs(10),
    });
    core
}

#[test]
fn a_probe_taken_after_the_exit_that_shows_work_allows_work_children_again() {
    let mut core = core_with_work_spent();

    let actions = core.handle(reading("alpha", secs(70), 1));

    assert_eq!(kinds(&actions), vec![Kind::Work]);
}

#[test]
fn a_probe_taken_before_the_exit_and_delivered_after_it_does_not_allow_work_children() {
    let mut core = core_with_work_spent();

    let actions = core.handle(reading_seen(
        "alpha",
        secs(12),
        secs(5),
        Demand {
            recover: 0,
            research: 0,
            work: 2,
            security: 0,
        },
    ));

    assert_eq!(started(&actions), vec![]);
}

#[test]
fn a_new_configuration_does_not_allow_work_children_again() {
    let mut core = core_with_work_spent();

    let actions = core.handle(Event::Configured {
        config: config(1, vec![project("alpha")]),
        at: secs(20),
    });

    assert_eq!(started(&actions), vec![]);
}

#[test]
fn an_empty_recover_start_stops_recover_children_and_leaves_research_and_work_alone() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let demand = Demand {
        recover: 2,
        research: 1,
        work: 1,
        security: 0,
    };
    let recover = core.handle(reading_of("alpha", secs(1), demand));
    assert_eq!(kinds(&recover), vec![Kind::Recover]);
    core.handle(Event::ChildFoundNothing {
        child: started(&recover)[0],
        at: secs(5),
    });

    let actions = core.handle(Event::ChildEnded {
        child: started(&recover)[0],
        at: secs(5),
    });
    assert_eq!(kinds(&actions), vec![Kind::Research]);

    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: started(&actions)[0],
        at: secs(6),
    });
    let actions = core.handle(Event::ChildEnded {
        child: started(&actions)[0],
        at: secs(7),
    });
    assert_eq!(kinds(&actions), vec![Kind::Work]);
}

#[test]
fn a_work_child_that_finds_nothing_leaves_research_children_starting() {
    let mut core = core_with_work_spent();

    let actions = core.handle(reading_seen(
        "alpha",
        secs(12),
        secs(5),
        Demand {
            recover: 0,
            research: 1,
            work: 1,
            security: 0,
        },
    ));

    assert_eq!(kinds(&actions), vec![Kind::Research]);
}

#[test]
fn a_claim_after_a_found_nothing_report_keeps_the_kind_open() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 2)));
    core.handle(Event::ChildFoundNothing {
        child: first[0],
        at: secs(10),
    });
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first[0],
        at: secs(11),
    });

    let actions = core.handle(Event::ChildEnded {
        child: first[0],
        at: secs(12),
    });

    assert_eq!(kinds(&actions), vec![Kind::Work]);
}

#[test]
fn a_child_that_finds_nothing_doubles_the_probe_interval_on_its_exit_without_a_new_probe() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 2)));
    core.handle(Event::ChildFoundNothing {
        child: first[0],
        at: secs(10),
    });

    let actions = core.handle(Event::ChildEnded {
        child: first[0],
        at: secs(10),
    });

    let status = core.status("alpha").unwrap();
    assert_eq!(status.probe_interval, Some(secs(120)));
    assert_eq!(status.next_probe, Some(secs(61)));
    assert!(!actions.iter().any(|a| matches!(
        a,
        Action::SetTimer {
            timer: Timer::Probe(_),
            ..
        }
    )));
}

#[test]
fn an_empty_reading_after_a_found_nothing_exit_doubles_the_interval_again() {
    let mut core = core_with_work_spent();

    core.handle(reading("alpha", secs(70), 0));

    assert_eq!(
        core.status("alpha").unwrap().probe_interval,
        Some(secs(240))
    );
}

#[test]
fn a_plain_exit_still_returns_the_probe_interval_to_the_base() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 1)));
    core.handle(Event::ChildEnded {
        child: first[0],
        at: secs(10),
    });
    core.handle(reading("alpha", secs(70), 0));

    assert_eq!(core.status("alpha").unwrap().probe_interval, Some(secs(60)));
}

#[test]
fn found_nothing_exits_in_a_row_are_counted_and_a_claim_resets_the_count() {
    let empty_exits = |core: &Core| core.status("alpha").unwrap().empty_exits;
    let mut core = core_with_work_spent();
    assert_eq!(empty_exits(&core), 1);

    let again = started(&core.handle(reading("alpha", secs(70), 2)));
    core.handle(Event::ChildFoundNothing {
        child: again[0],
        at: secs(80),
    });
    core.handle(Event::ChildEnded {
        child: again[0],
        at: secs(80),
    });
    assert_eq!(empty_exits(&core), 2);

    let third = started(&core.handle(reading("alpha", secs(140), 2)));
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: third[0],
        at: secs(141),
    });
    assert_eq!(empty_exits(&core), 0);
}

#[test]
fn a_recover_child_that_finds_nothing_leaves_the_count_unchanged_and_its_claim_does_not_reset_it() {
    let empty_exits = |core: &Core| core.status("alpha").unwrap().empty_exits;
    let mut core = core_with_work_spent();
    let demand = Demand {
        recover: 1,
        research: 0,
        work: 0,
        security: 0,
    };
    let recover = started(&core.handle(reading_of("alpha", secs(70), demand.clone())));
    core.handle(Event::ChildFoundNothing {
        child: recover[0],
        at: secs(80),
    });
    core.handle(Event::ChildEnded {
        child: recover[0],
        at: secs(80),
    });
    assert_eq!(empty_exits(&core), 1);

    let recover = started(&core.handle(reading_of("alpha", secs(130), demand)));
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: recover[0],
        at: secs(131),
    });
    assert_eq!(empty_exits(&core), 1);
}

#[test]
fn a_claim_stamped_after_its_childs_exit_does_not_reset_the_count() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 2)));
    core.handle(Event::ChildFoundNothing {
        child: first[0],
        at: secs(10),
    });
    core.handle(Event::ChildEnded {
        child: first[0],
        at: secs(10),
    });

    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first[0],
        at: secs(11),
    });

    assert_eq!(core.status("alpha").unwrap().empty_exits, 1);
}

#[test]
fn a_claim_stamped_before_a_later_found_nothing_exit_does_not_reset_the_count() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let earlier = started(&core.handle(reading("alpha", secs(1), 3)));
    let later = started(&core.handle(Event::ChildEnded {
        child: earlier[0],
        at: secs(10),
    }));
    core.handle(Event::ChildFoundNothing {
        child: later[0],
        at: secs(20),
    });
    core.handle(Event::ChildEnded {
        child: later[0],
        at: secs(20),
    });
    assert_eq!(core.status("alpha").unwrap().empty_exits, 1);

    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: earlier[0],
        at: secs(5),
    });

    assert_eq!(core.status("alpha").unwrap().empty_exits, 1);
}

#[test]
fn a_late_claim_between_two_found_nothing_exits_leaves_only_the_later_one_counted() {
    let (mut core, _) = core_at(short_gap_config(3, vec![project("alpha")]), secs(0));
    let a = started(&core.handle(reading("alpha", secs(1), 3)));
    core.handle(Event::ChildFoundNothing {
        child: a[0],
        at: secs(10),
    });
    core.handle(Event::ChildEnded {
        child: a[0],
        at: secs(10),
    });
    let b = started(&core.handle(reading("alpha", secs(11), 3)));
    core.handle(Event::ChildFoundNothing {
        child: b[0],
        at: secs(20),
    });
    core.handle(Event::ChildEnded {
        child: b[0],
        at: secs(20),
    });
    let y = started(&core.handle(reading("alpha", secs(21), 3)));
    assert_eq!(core.status("alpha").unwrap().empty_exits, 2);

    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: y[0],
        at: secs(15),
    });

    assert_eq!(core.status("alpha").unwrap().empty_exits, 1);
}

#[test]
fn a_found_nothing_exit_stamped_before_a_claim_already_seen_is_not_counted() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    let a = started(&core.handle(reading("alpha", secs(1), 3)));
    let b = started(&expires(&mut core, a[0], 2));
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: a[0],
        at: secs(30),
    });

    core.handle(Event::ChildFoundNothing {
        child: b[0],
        at: secs(25),
    });
    core.handle(Event::ChildEnded {
        child: b[0],
        at: secs(25),
    });

    assert_eq!(core.status("alpha").unwrap().empty_exits, 0);
}

#[test]
fn a_found_nothing_exit_leaves_a_failing_projects_probe_interval_alone() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 2)));
    core.handle(failed_probe("alpha", secs(61)));
    let interval = core.status("alpha").unwrap().probe_interval;
    core.handle(Event::ChildFoundNothing {
        child: first[0],
        at: secs(70),
    });

    core.handle(Event::ChildEnded {
        child: first[0],
        at: secs(70),
    });

    let status = core.status("alpha").unwrap();
    assert!(status.probe_failing);
    assert_eq!(status.probe_interval, interval);
}

#[test]
fn a_found_nothing_report_for_a_child_that_claimed_does_not_spend_its_kind() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 2)));
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first[0],
        at: secs(5),
    });
    core.handle(Event::ChildFoundNothing {
        child: first[0],
        at: secs(10),
    });

    let actions = core.handle(Event::ChildEnded {
        child: first[0],
        at: secs(10),
    });

    assert_eq!(kinds(&actions), vec![Kind::Work]);
    assert_eq!(core.status("alpha").unwrap().empty_exits, 0);
}

#[test]
fn a_probe_taken_at_the_exit_time_does_not_allow_work_children() {
    let mut core = core_with_work_spent();

    let actions = core.handle(reading_seen(
        "alpha",
        secs(12),
        secs(10),
        Demand {
            recover: 0,
            research: 0,
            work: 2,
            security: 0,
        },
    ));

    assert_eq!(started(&actions), vec![]);
}

#[test]
fn found_nothing_exits_double_the_probe_interval_only_up_to_the_ceiling() {
    // Expiring each turn is how five Children start in a row; it must not back the Project off.
    let config = Config {
        backing_off_threshold: 10,
        ..config(5, vec![project("alpha")])
    };
    let (mut core, _) = core_at(config, secs(0));
    let mut children = started(&core.handle(reading("alpha", secs(1), 5)));
    while children.len() < 5 {
        let last = *children.last().unwrap();
        children.extend(started(&expires(&mut core, last, 2)));
    }
    for child in &children {
        core.handle(Event::ChildFoundNothing {
            child: *child,
            at: secs(10),
        });
    }

    let mut intervals = Vec::new();
    for child in children {
        core.handle(Event::ChildEnded {
            child,
            at: secs(10),
        });
        intervals.push(core.status("alpha").unwrap().probe_interval);
    }

    assert_eq!(
        intervals,
        [120, 240, 480, 600, 600].map(|n| Some(secs(n))).to_vec()
    );
}

/// Fires each `Timer::Retry` that `actions` set, at its due time, and returns what firing them
/// did: the next Child starts once the gap a failure leaves is over.
fn gap_over(core: &mut Core, actions: &[Action]) -> Vec<Action> {
    actions
        .iter()
        .filter_map(|action| match action {
            Action::SetTimer {
                timer: timer @ Timer::Retry(_),
                at,
            } => Some(Event::TimerFired {
                timer: timer.clone(),
                at: *at,
            }),
            _ => None,
        })
        .flat_map(|event| core.handle(event))
        .collect()
}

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

/// Ends `child` as `ending` and returns the actions of its end, and of the next start
/// once the gap after a failure is over.
fn ends(core: &mut Core, child: ChildId, ending: Ending, at: Duration) -> Vec<Action> {
    let mut gap = core.handle(Event::ChildEndReported {
        child,
        end: end_as(ending),
        at,
    });
    let mut actions = core.handle(Event::ChildEnded { child, at });
    gap.extend(actions.clone());
    actions.extend(gap_over(core, &gap));
    actions
}

#[test]
fn a_project_whose_children_fail_three_times_in_a_row_starts_nothing_more_and_writes_one_backing_off_record()
 {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let mut next = started(&core.handle(reading("alpha", secs(1), 10)))[0];
    for at in [10, 20] {
        let actions = ends(&mut core, next, Ending::Failed, secs(at));
        assert_eq!(backing_off_records(&actions), vec![]);
        next = started(&actions)[0];
    }

    let third = ends(&mut core, next, Ending::Failed, secs(30));

    assert_eq!(started(&third), vec![]);
    assert_eq!(
        backing_off_records(&third),
        vec![events::Event::BackingOff {
            project: "alpha".into()
        }]
    );
    assert_eq!(
        started(&core.handle(reading("alpha", secs(40), 10))),
        vec![]
    );
    let status = core.status("alpha").unwrap();
    assert_eq!(status.failures, 3);
    assert!(status.backing_off);
}

#[test]
fn a_project_whose_child_failed_starts_no_more_until_a_base_interval_later() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 5)))[0];

    core.handle(Event::ChildEndReported {
        child: first,
        end: end_as(Ending::Failed),
        at: secs(10),
    });
    let ended = core.handle(Event::ChildEnded {
        child: first,
        at: secs(10),
    });

    assert_eq!(started(&ended), vec![]);
    assert!(ended.contains(&Action::SetTimer {
        timer: Timer::Retry("alpha".into()),
        at: secs(70)
    }));
    let early = core.handle(Event::TimerFired {
        timer: Timer::Retry("alpha".into()),
        at: secs(69),
    });
    assert_eq!(started(&early), vec![]);
    let due = core.handle(Event::TimerFired {
        timer: Timer::Retry("alpha".into()),
        at: secs(70),
    });
    assert_eq!(starts(&due), vec![("alpha".to_string(), 0)]);
}

#[test]
fn a_new_configuration_ends_the_wait_a_failure_left_before_the_next_start() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 5)))[0];
    core.handle(Event::ChildEndReported {
        child: first,
        end: end_as(Ending::Failed),
        at: secs(10),
    });
    let ended = core.handle(Event::ChildEnded {
        child: first,
        at: secs(10),
    });
    assert_eq!(started(&ended), vec![]);

    let configured = core.handle(Event::Configured {
        config: config(2, vec![project("alpha")]),
        at: secs(15),
    });

    assert_eq!(starts(&configured), vec![("alpha".to_string(), 0)]);
}

fn backing_off_records(actions: &[Action]) -> Vec<events::Event> {
    published(actions)
        .into_iter()
        .filter(|e| matches!(e, events::Event::BackingOff { .. }))
        .collect()
}

#[test]
fn failures_of_different_kinds_add_up_to_backing_off() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 10)))[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first,
        at: secs(2),
    });
    let second = started(&ends(&mut core, first, Ending::SettledFailing, secs(10)))[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: second,
        at: secs(11),
    });
    let third = started(&ends(&mut core, second, Ending::Failed, secs(20)))[0];

    let last = ends(&mut core, third, Ending::Failed, secs(30));

    assert_eq!(started(&last), vec![]);
    assert_eq!(
        backing_off_records(&last),
        vec![events::Event::BackingOff {
            project: "alpha".into()
        }]
    );
}

/// Ends the Child just started, and each Child that starts after it, with `endings` in turn.
/// Returns the actions of the last end and the Child it started, if any.
fn ending_each(
    core: &mut Core,
    mut child: ChildId,
    endings: &[Ending],
) -> (Vec<Action>, Option<ChildId>) {
    let mut actions = Vec::new();
    for (i, ending) in endings.iter().enumerate() {
        actions = ends(core, child, *ending, secs(10 * (i as u64 + 1)));
        match started(&actions).first() {
            Some(next) => child = *next,
            None if i + 1 < endings.len() => panic!("no Child started after end {i}"),
            None => return (actions, None),
        }
    }
    (actions, Some(child))
}

#[test]
fn a_complete_between_failures_returns_the_count_to_zero() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 10)))[0];

    let (actions, _) = ending_each(
        &mut core,
        first,
        &[
            Ending::Failed,
            Ending::Failed,
            Ending::Complete,
            Ending::Failed,
            Ending::Failed,
        ],
    );

    assert_eq!(backing_off_records(&actions), vec![]);
    assert_eq!(started(&actions).len(), 1);
    let status = core.status("alpha").unwrap();
    assert_eq!(status.failures, 2);
    assert!(!status.backing_off);
}

#[test]
fn spent_excused_and_unmarked_ends_between_failures_leave_the_run_unbroken_and_unadvanced() {
    let (mut core, _) = core_at(short_gap_config(1, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 10)))[0];
    let (_, last) = ending_each(
        &mut core,
        first,
        &[
            Ending::Failed,
            Ending::SettledSpent,
            Ending::Failed,
            Ending::Excused,
        ],
    );
    // An end with no `ChildEndReported` before it counts neither way.
    let unmarked = core.handle(Event::ChildEnded {
        child: last.unwrap(),
        at: secs(50),
    });
    let status = core.status("alpha").unwrap();
    assert_eq!(status.failures, 2);
    assert!(!status.backing_off);

    let next = started(&unmarked)[0];
    let third = ends(&mut core, next, Ending::Failed, secs(60));

    assert_eq!(
        backing_off_records(&third),
        vec![events::Event::BackingOff {
            project: "alpha".into()
        }]
    );
}

#[test]
fn a_child_running_as_its_project_starts_backing_off_is_left_alone_and_its_complete_ends_it() {
    let (mut core, _) = core_at(short_gap_config(2, vec![project("alpha")]), secs(0));
    let runner = started(&core.handle(reading("alpha", secs(1), 10)))[0];
    let first_failing = started(&core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: runner,
        at: secs(2),
    }))[0];

    let (last, next) = ending_each(&mut core, first_failing, &[Ending::Failed; 3]);

    assert_eq!(next, None);
    assert_eq!(
        last,
        vec![
            Action::SetTimer {
                timer: Timer::Retry("alpha".into()),
                at: secs(31)
            },
            Action::Publish(Box::new(events::Event::BackingOff {
                project: "alpha".into()
            })),
            Action::SetTimer {
                timer: Timer::Trial("alpha".into()),
                at: secs(330)
            }
        ]
    );
    let status = core.status("alpha").unwrap();
    assert_eq!((status.running, status.backing_off), (1, true));

    let done = ends(&mut core, runner, Ending::Complete, secs(100));

    let status = core.status("alpha").unwrap();
    assert_eq!((status.failures, status.backing_off), (0, false));
    assert_eq!(
        backing_off_ended_records(&done),
        vec![events::Event::BackingOffEnded {
            project: "alpha".into()
        }]
    );
    assert_eq!(started(&done).len(), 1);
}

#[test]
fn one_project_backing_off_changes_nothing_for_another() {
    let (mut core, _) = core_at(config(1, vec![project("alpha"), project("beta")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 10)))[0];
    let (_, next) = ending_each(&mut core, first, &[Ending::Failed; 3]);
    assert_eq!(next, None);
    assert!(core.status("alpha").unwrap().backing_off);

    let beta = started(&core.handle(reading("beta", secs(40), 10)));
    assert_eq!(beta.len(), 1);
    let (_, beta_next) = ending_each(&mut core, beta[0], &[Ending::Failed]);

    assert!(beta_next.is_some());
    assert!(!core.status("beta").unwrap().backing_off);
    assert_eq!(core.status("beta").unwrap().running, 1);
}

#[test]
fn a_project_backing_off_is_still_probed() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 10)))[0];
    ending_each(&mut core, first, &[Ending::Failed; 3]);
    assert!(core.status("alpha").unwrap().backing_off);
    let due = core.status("alpha").unwrap().next_probe.unwrap();

    let actions = core.handle(Event::TimerFired {
        timer: Timer::Probe("alpha".into()),
        at: due,
    });

    assert_eq!(
        actions,
        vec![Action::Probe {
            project: "alpha".into()
        }]
    );
}

#[test]
fn a_further_failure_while_backing_off_grows_the_count_and_writes_no_second_record() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let runner = started(&core.handle(reading("alpha", secs(1), 10)))[0];
    let failing = started(&core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: runner,
        at: secs(2),
    }))[0];
    ending_each(&mut core, failing, &[Ending::Failed; 3]);
    assert_eq!(core.status("alpha").unwrap().failures, 3);

    let actions = ends(&mut core, runner, Ending::Failed, secs(100));

    assert_eq!(backing_off_records(&actions), vec![]);
    assert_eq!(core.status("alpha").unwrap().failures, 4);
    assert!(core.status("alpha").unwrap().backing_off);
}

fn recover_demand(n: usize) -> Demand {
    Demand {
        recover: n,
        research: 0,
        work: 0,
        security: 0,
    }
}

#[test]
fn a_recover_child_that_settled_counts_neither_way_but_one_that_failed_counts() {
    let (mut core, _) = core_at(short_gap_config(1, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading_of("alpha", secs(1), recover_demand(10))))[0];

    let (actions, last) = ending_each(
        &mut core,
        first,
        &[
            Ending::Failed,
            Ending::Failed,
            Ending::SettledFailing,
            Ending::Complete,
            Ending::SettledSpent,
        ],
    );

    assert_eq!(backing_off_records(&actions), vec![]);
    let status = core.status("alpha").unwrap();
    assert_eq!(status.failures, 2);
    assert!(!status.backing_off);

    let last = last.expect("a recover Child started");
    let third = ends(&mut core, last, Ending::Failed, secs(100));
    assert_eq!(backing_off_records(&third).len(), 1);
}

#[test]
fn a_recover_complete_does_not_end_backing_off() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let demand = Demand {
        work: 10,
        ..recover_demand(1)
    };
    let runner = started(&core.handle(reading_of("alpha", secs(1), demand)))[0];
    let failing = started(&core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: runner,
        at: secs(2),
    }))[0];
    ending_each(&mut core, failing, &[Ending::Failed; 3]);
    assert!(core.status("alpha").unwrap().backing_off);

    ends(&mut core, runner, Ending::Complete, secs(100));

    let status = core.status("alpha").unwrap();
    assert!(status.backing_off);
    assert_eq!(status.failures, 3);
}

#[test]
fn a_backing_off_threshold_of_zero_is_taken_as_one() {
    let config = Config {
        backing_off_threshold: 0,
        ..config(1, vec![project("alpha")])
    };
    let (mut core, _) = core_at(config, secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 10)))[0];
    assert!(!core.status("alpha").unwrap().backing_off);
    assert_eq!(core.status("alpha").unwrap().failures, 0);

    let actions = ends(&mut core, first, Ending::Failed, secs(10));

    assert_eq!(started(&actions), vec![]);
    assert_eq!(
        backing_off_records(&actions),
        vec![events::Event::BackingOff {
            project: "alpha".into()
        }]
    );
    assert!(core.status("alpha").unwrap().backing_off);
}

#[test]
fn a_recover_child_that_finds_nothing_twice_never_counts_and_leaves_the_run_unbroken() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading_of("alpha", secs(1), recover_demand(10))))[0];
    let (_, last) = ending_each(&mut core, first, &[Ending::Failed, Ending::Failed]);
    let mut recover = last.expect("a recover Child started");
    assert_eq!(core.status("alpha").unwrap().failures, 2);

    for at in [100, 200] {
        core.handle(Event::ChildFoundNothing {
            child: recover,
            at: secs(at),
        });
        let actions = core.handle(Event::ChildEnded {
            child: recover,
            at: secs(at),
        });
        assert_eq!(backing_off_records(&actions), vec![]);
        recover = started(&core.handle(reading_of("alpha", secs(at + 60), recover_demand(10))))[0];
        let status = core.status("alpha").unwrap();
        assert_eq!(status.failures, 2);
        assert!(!status.backing_off);
    }

    let last = ends(&mut core, recover, Ending::Failed, secs(300));

    assert_eq!(backing_off_records(&last).len(), 1);
    let status = core.status("alpha").unwrap();
    assert_eq!(status.failures, 3);
    assert!(status.backing_off);
}

/// Reports `child` as not started, the failed start counted when `failed` is set.
fn not_started(core: &mut Core, child: ChildId, failed: bool, at: Duration) -> Vec<Action> {
    let mut gap = Vec::new();
    if failed {
        gap = core.handle(Event::ChildEndReported {
            child,
            end: end_as(Ending::Failed),
            at,
        });
    }
    let mut actions = core.handle(Event::ChildNotStarted { child, at });
    gap.extend(actions.clone());
    actions.extend(gap_over(core, &gap));
    actions
}

#[test]
fn a_child_that_could_not_be_started_counts_as_a_failure() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let mut next = started(&core.handle(reading("alpha", secs(1), 10)))[0];
    for at in [2, 3] {
        let actions = not_started(&mut core, next, true, secs(at));
        assert_eq!(backing_off_records(&actions), vec![]);
        next = started(&actions)[0];
    }

    let third = not_started(&mut core, next, true, secs(4));

    assert_eq!(started(&third), vec![]);
    assert_eq!(
        backing_off_records(&third),
        vec![events::Event::BackingOff {
            project: "alpha".into()
        }]
    );
    assert_eq!(core.status("alpha").unwrap().failures, 3);
}

#[test]
fn a_child_given_back_without_an_ending_counts_neither_way() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let mut next = started(&core.handle(reading("alpha", secs(1), 10)))[0];
    for at in [2, 3, 4, 5] {
        let actions = not_started(&mut core, next, false, secs(at));
        next = started(&actions)[0];
    }

    let status = core.status("alpha").unwrap();
    assert_eq!(status.failures, 0);
    assert!(!status.backing_off);
}

#[test]
fn three_starting_turns_expiring_in_a_row_put_a_project_into_backing_off() {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));
    let mut holder = started(&core.handle(reading("alpha", secs(10), 10)))[0];
    for at in [130, 250] {
        let actions = expires(&mut core, holder, at);
        assert_eq!(backing_off_records(&actions), vec![]);
        holder = started(&actions)[0];
    }

    let third = expires(&mut core, holder, 370);

    assert_eq!(started(&third), vec![]);
    assert_eq!(
        backing_off_records(&third),
        vec![events::Event::BackingOff {
            project: "alpha".into()
        }]
    );
}

#[test]
fn an_expired_child_that_later_fails_is_not_counted_a_second_time() {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));
    let expired = started(&core.handle(reading("alpha", secs(10), 10)))[0];
    let second = started(&expires(&mut core, expired, 130))[0];
    assert_eq!(core.status("alpha").unwrap().failures, 1);

    ends(&mut core, expired, Ending::Failed, secs(140));
    assert_eq!(core.status("alpha").unwrap().failures, 1);

    let third = started(&ends(&mut core, second, Ending::Failed, secs(150)))[0];
    let status = core.status("alpha").unwrap();
    assert_eq!(status.failures, 2);
    assert!(!status.backing_off);

    let actions = ends(&mut core, third, Ending::Failed, secs(160));
    assert_eq!(backing_off_records(&actions).len(), 1);
}

#[test]
fn an_expired_child_that_then_finds_nothing_a_second_time_in_a_row_is_not_counted_again() {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 5)))[0];
    let second = finds_nothing_then_reads(&mut core, first, 10).unwrap();
    core.handle(turn_timer(second, 190));
    assert_eq!(core.status("alpha").unwrap().failures, 1);

    core.handle(Event::ChildFoundNothing {
        child: second,
        at: secs(200),
    });
    core.handle(Event::ChildEnded {
        child: second,
        at: secs(200),
    });

    let status = core.status("alpha").unwrap();
    assert_eq!(status.failures, 1);
    assert!(!status.backing_off);
}

#[test]
fn an_expired_child_that_later_completes_still_returns_the_count_to_zero() {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));
    let expired = started(&core.handle(reading("alpha", secs(10), 10)))[0];
    core.handle(turn_timer(expired, 130));
    assert_eq!(core.status("alpha").unwrap().failures, 1);

    ends(&mut core, expired, Ending::Complete, secs(140));

    assert_eq!(core.status("alpha").unwrap().failures, 0);
}

#[test]
fn an_expired_child_that_later_ends_unmarked_or_settled_spent_changes_nothing() {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(10), 10)))[0];
    let second = started(&expires(&mut core, first, 130))[0];
    core.handle(turn_timer(second, 250));

    core.handle(Event::ChildEnded {
        child: first,
        at: secs(260),
    });
    ends(&mut core, second, Ending::SettledSpent, secs(270));

    assert_eq!(core.status("alpha").unwrap().failures, 2);
}

/// Has `child` find nothing and exit at `at`, then gives a fresh reading a minute on;
/// returns the Child it starts, if any.
fn finds_nothing_then_reads(core: &mut Core, child: ChildId, at: u64) -> Option<ChildId> {
    core.handle(Event::ChildFoundNothing {
        child,
        at: secs(at),
    });
    core.handle(Event::ChildEnded {
        child,
        at: secs(at),
    });
    started(&core.handle(reading("alpha", secs(at + 60), 5)))
        .first()
        .copied()
}

#[test]
fn found_nothing_a_second_time_in_a_row_counts_as_a_failure_and_the_first_does_not() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 5)))[0];

    let second = finds_nothing_then_reads(&mut core, first, 10).unwrap();
    assert_eq!(core.status("alpha").unwrap().failures, 0);

    let third = finds_nothing_then_reads(&mut core, second, 100).unwrap();
    assert_eq!(core.status("alpha").unwrap().failures, 1);

    finds_nothing_then_reads(&mut core, third, 200).unwrap();
    assert_eq!(core.status("alpha").unwrap().failures, 2);
}

#[test]
fn repeated_found_nothing_after_a_failed_child_puts_the_project_into_backing_off() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let failed = started(&core.handle(reading("alpha", secs(1), 5)))[0];
    let first = started(&ends(&mut core, failed, Ending::Failed, secs(5)))[0];
    let second = finds_nothing_then_reads(&mut core, first, 10).unwrap();
    let third = finds_nothing_then_reads(&mut core, second, 100).unwrap();
    assert!(!core.status("alpha").unwrap().backing_off);

    core.handle(Event::ChildFoundNothing {
        child: third,
        at: secs(200),
    });
    let actions = core.handle(Event::ChildEnded {
        child: third,
        at: secs(200),
    });

    assert_eq!(
        backing_off_records(&actions),
        vec![events::Event::BackingOff {
            project: "alpha".into()
        }]
    );
    assert_eq!(
        started(&core.handle(reading("alpha", secs(260), 5))),
        vec![]
    );
}

#[test]
fn a_claim_by_another_child_between_two_found_nothing_exits_leaves_both_uncounted() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 5)))[0];
    let claiming = started(&core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first,
        at: secs(2),
    }))[0];
    core.handle(Event::ChildFoundNothing {
        child: claiming,
        at: secs(10),
    });
    core.handle(Event::ChildEnded {
        child: claiming,
        at: secs(10),
    });
    let other = started(&core.handle(reading("alpha", secs(70), 5)))[0];
    let again = started(&core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: other,
        at: secs(71),
    }))[0];
    core.handle(Event::ChildFoundNothing {
        child: again,
        at: secs(140),
    });
    core.handle(Event::ChildEnded {
        child: again,
        at: secs(140),
    });

    assert_eq!(core.status("alpha").unwrap().failures, 0);
}

#[test]
fn a_failed_probe_between_failures_changes_the_count_neither_way() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 10)))[0];
    let second = started(&ends(&mut core, first, Ending::Failed, secs(10)))[0];

    core.handle(failed_probe("alpha", secs(20)));
    core.handle(failed_probe("alpha", secs(80)));
    assert_eq!(core.status("alpha").unwrap().failures, 1);

    core.handle(reading("alpha", secs(200), 10));
    let third = started(&ends(&mut core, second, Ending::Failed, secs(210)))[0];
    assert_eq!(core.status("alpha").unwrap().failures, 2);

    let actions = ends(&mut core, third, Ending::Failed, secs(220));
    assert_eq!(backing_off_records(&actions).len(), 1);
}

/// Starts one Child and fails it until `alpha` is Backing off; returns the actions of the
/// failure that entered it. The third failure is at `secs(30)`.
fn backing_off_alpha(core: &mut Core, demand: Demand) -> Vec<Action> {
    let mut next = started(&core.handle(reading_of("alpha", secs(1), demand)))[0];
    for at in [10, 20] {
        next = started(&ends(core, next, Ending::Failed, secs(at)))[0];
    }
    ends(core, next, Ending::Failed, secs(30))
}

fn work_demand(work: usize) -> Demand {
    Demand {
        recover: 0,
        research: 0,
        work,
        security: 0,
    }
}

fn research_demand(research: usize) -> Demand {
    Demand {
        recover: 0,
        research,
        work: 0,
        security: 0,
    }
}

fn trial_timers(actions: &[Action]) -> Vec<(String, Duration)> {
    actions
        .iter()
        .filter_map(|a| match a {
            Action::SetTimer {
                timer: Timer::Trial(project),
                at,
            } => Some((project.clone(), *at)),
            _ => None,
        })
        .collect()
}

#[test]
fn entering_backing_off_sets_a_trial_timer_one_first_wait_after_the_failure() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));

    let third = backing_off_alpha(&mut core, work_demand(10));

    assert_eq!(trial_timers(&third), vec![("alpha".to_string(), secs(330))]);
    assert_eq!(core.status("alpha").unwrap().next_trial, Some(secs(330)));
}

fn trial_fired(at: Duration) -> Event {
    Event::TimerFired {
        timer: Timer::Trial("alpha".into()),
        at,
    }
}

#[test]
fn once_the_wait_is_over_one_trial_child_starts_and_no_second_while_it_runs() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    backing_off_alpha(&mut core, work_demand(10));

    let fired = core.handle(trial_fired(secs(330)));

    assert_eq!(started(&fired).len(), 1);
    assert_eq!(core.status("alpha").unwrap().next_trial, None);
    assert_eq!(started(&core.handle(trial_fired(secs(340)))), vec![]);
    assert_eq!(
        started(&core.handle(reading("alpha", secs(350), 10))),
        vec![]
    );
}

#[test]
fn nothing_starts_before_the_wait_is_over() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    backing_off_alpha(&mut core, work_demand(10));

    assert_eq!(started(&core.handle(trial_fired(secs(329)))), vec![]);
    assert_eq!(
        started(&core.handle(reading("alpha", secs(200), 10))),
        vec![]
    );
    assert_eq!(core.status("alpha").unwrap().next_trial, Some(secs(330)));
}

#[test]
fn the_trial_child_is_research_while_research_demand_remains_never_recover() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    backing_off_alpha(
        &mut core,
        Demand {
            recover: 5,
            research: 5,
            work: 5,
            security: 0,
        },
    );

    let fired = core.handle(trial_fired(secs(330)));

    assert_eq!(kinds(&fired), vec![Kind::Research]);
}

#[test]
fn the_trial_child_is_work_when_no_research_demand_remains_never_recover() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    backing_off_alpha(
        &mut core,
        Demand {
            recover: 5,
            research: 0,
            work: 5,
            security: 0,
        },
    );

    let fired = core.handle(trial_fired(secs(330)));

    assert_eq!(kinds(&fired), vec![Kind::Work]);
}

#[test]
fn a_backing_off_project_with_only_recover_demand_starts_nothing_at_the_wait() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    backing_off_alpha(
        &mut core,
        Demand {
            recover: 10,
            research: 0,
            work: 0,
            security: 0,
        },
    );

    assert_eq!(kinds(&core.handle(trial_fired(secs(330)))), vec![]);
}

#[test]
fn a_failed_trial_child_is_followed_by_another_after_twice_the_first_wait() {
    let cfg = Config {
        backing_off_ceiling: secs(3600),
        ..config(3, vec![project("alpha")])
    };
    let (mut core, _) = core_at(cfg, secs(0));
    backing_off_alpha(&mut core, work_demand(10));
    let trial = started(&core.handle(trial_fired(secs(330))))[0];

    let failed = ends(&mut core, trial, Ending::Failed, secs(400));

    assert_eq!(
        trial_timers(&failed),
        vec![("alpha".to_string(), secs(1000))]
    );
    assert_eq!(core.status("alpha").unwrap().next_trial, Some(secs(1000)));
    assert_eq!(started(&core.handle(trial_fired(secs(999)))), vec![]);
    assert_eq!(started(&core.handle(trial_fired(secs(1000)))).len(), 1);
    assert_eq!(started(&core.handle(trial_fired(secs(1001)))), vec![]);
}

#[test]
fn a_backing_off_project_starts_no_recover_child_beside_its_trial_child() {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));
    backing_off_alpha(
        &mut core,
        Demand {
            recover: 5,
            research: 1,
            work: 0,
            security: 0,
        },
    );

    let fired = core.handle(trial_fired(secs(330)));
    let trial = started(&fired)[0];
    let claimed = core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: trial,
        at: secs(331),
    });
    let later = core.handle(trial_fired(secs(400)));

    assert_eq!(kinds(&fired), vec![Kind::Research]);
    assert_eq!(kinds(&claimed), vec![]);
    assert_eq!(kinds(&later), vec![]);
}

#[test]
fn the_wait_stops_growing_at_the_backing_off_ceiling() {
    let cfg = Config {
        backing_off_ceiling: secs(900),
        ..config(3, vec![project("alpha")])
    };
    let (mut core, _) = core_at(cfg, secs(0));
    backing_off_alpha(&mut core, work_demand(50));
    let mut now = secs(330);

    for wait in [600, 900, 900] {
        let trial = started(&core.handle(trial_fired(now)))[0];
        now += secs(10);
        let failed = ends(&mut core, trial, Ending::Failed, now);
        assert_eq!(
            trial_timers(&failed),
            vec![("alpha".to_string(), now + secs(wait))]
        );
        now += secs(wait);
    }
}

#[test]
fn a_trial_child_that_counts_neither_way_is_followed_by_another_after_the_same_wait() {
    for ending in [Ending::SettledSpent, Ending::Excused] {
        let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
        backing_off_alpha(&mut core, work_demand(10));
        let trial = started(&core.handle(trial_fired(secs(330))))[0];

        let done = ends(&mut core, trial, ending, secs(400));

        assert_eq!(trial_timers(&done), vec![("alpha".to_string(), secs(700))]);
        let status = core.status("alpha").unwrap();
        assert_eq!((status.backing_off, status.failures), (true, 3));
        assert_eq!(status.next_trial, Some(secs(700)));
        assert_eq!(started(&core.handle(trial_fired(secs(699)))), vec![]);
        assert_eq!(started(&core.handle(trial_fired(secs(700)))).len(), 1);
    }
}

fn backing_off_ended_records(actions: &[Action]) -> Vec<events::Event> {
    published(actions)
        .into_iter()
        .filter(|e| matches!(e, events::Event::BackingOffEnded { .. }))
        .collect()
}

#[test]
fn a_trial_child_that_completes_ends_backing_off_and_the_project_fills_its_slots_again() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    backing_off_alpha(&mut core, work_demand(10));
    let trial = started(&core.handle(trial_fired(secs(330))))[0];

    let done = ends(&mut core, trial, Ending::Complete, secs(400));

    assert_eq!(
        backing_off_ended_records(&done),
        vec![events::Event::BackingOffEnded {
            project: "alpha".into()
        }]
    );
    assert_eq!(trial_timers(&done), vec![]);
    let status = core.status("alpha").unwrap();
    assert_eq!(
        (status.backing_off, status.failures, status.next_trial),
        (false, 0, None)
    );
    assert_eq!(started(&claiming_each(&mut core, done, secs(401))).len(), 3);
}

#[test]
fn a_trial_child_waits_its_turn_behind_a_project_with_fewer_children_running() {
    let projects = vec![project("alpha"), project("beta"), project("gamma")];
    let (mut core, _) = core_at(config(2, projects), secs(0));
    let runner = started(&core.handle(reading("alpha", secs(1), 10)))[0];
    let failing = started(&core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: runner,
        at: secs(2),
    }))[0];
    ending_each(&mut core, failing, &[Ending::Failed; 3]);
    let occupier = started(&core.handle(reading("gamma", secs(100), 1)))[0];
    assert_eq!(started(&core.handle(reading("beta", secs(110), 1))), vec![]);
    assert_eq!(started(&core.handle(trial_fired(secs(330)))), vec![]);

    let freed = ends(&mut core, occupier, Ending::Excused, secs(340));

    assert_eq!(starts(&freed), vec![("beta".to_string(), 1)]);
    let beta_child = started(&freed)[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: beta_child,
        at: secs(341),
    });
    let freed = ends(&mut core, beta_child, Ending::Excused, secs(350));
    assert_eq!(starts(&freed), vec![("alpha".to_string(), 1)]);
    assert_eq!(core.status("alpha").unwrap().next_trial, None);
}

#[test]
fn a_held_project_starts_no_trial_child_at_the_wait_and_one_when_the_hold_ends() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    backing_off_alpha(&mut core, work_demand(10));
    core.handle(held("alpha", "someone", secs(100)));

    assert_eq!(started(&core.handle(trial_fired(secs(330)))), vec![]);
    assert_eq!(core.status("alpha").unwrap().next_trial, Some(secs(330)));

    let ended = core.handle(hold_ended("alpha", "someone", secs(400)));

    assert_eq!(started(&ended).len(), 1);
    assert_eq!(trial_timers(&ended), vec![]);
}

#[test]
fn a_failure_during_the_wait_from_an_earlier_child_doubles_it_and_restarts_it() {
    let cfg = Config {
        backing_off_ceiling: secs(3600),
        ..config(2, vec![project("alpha")])
    };
    let (mut core, _) = core_at(cfg, secs(0));
    let runner = started(&core.handle(reading("alpha", secs(1), 10)))[0];
    let failing = started(&core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: runner,
        at: secs(2),
    }))[0];
    ending_each(&mut core, failing, &[Ending::Failed; 3]);

    let failed = ends(&mut core, runner, Ending::Failed, secs(100));

    assert_eq!(
        trial_timers(&failed),
        vec![("alpha".to_string(), secs(700))]
    );
    assert_eq!(started(&failed), vec![]);
    assert_eq!(core.status("alpha").unwrap().next_trial, Some(secs(700)));
    assert_eq!(started(&core.handle(trial_fired(secs(330)))), vec![]);
    assert_eq!(started(&core.handle(trial_fired(secs(700)))).len(), 1);
}

#[test]
fn a_trial_child_that_could_not_be_started_and_failed_is_followed_by_another_after_twice_the_wait()
{
    let cfg = Config {
        backing_off_ceiling: secs(3600),
        ..config(3, vec![project("alpha")])
    };
    let (mut core, _) = core_at(cfg, secs(0));
    backing_off_alpha(&mut core, work_demand(10));
    let trial = started(&core.handle(trial_fired(secs(330))))[0];

    let gone = not_started(&mut core, trial, true, secs(340));

    assert_eq!(trial_timers(&gone), vec![("alpha".to_string(), secs(940))]);
    assert_eq!(core.status("alpha").unwrap().next_trial, Some(secs(940)));
    assert_eq!(started(&gone), vec![]);
}

#[test]
fn a_trial_child_whose_turn_expired_doubles_the_wait_once_and_its_end_counts_nothing_more() {
    let cfg = Config {
        backing_off_ceiling: secs(3600),
        ..config(3, vec![project("alpha")])
    };
    let (mut core, _) = core_at(cfg, secs(0));
    backing_off_alpha(&mut core, work_demand(10));
    let trial = started(&core.handle(trial_fired(secs(330))))[0];

    let expired = core.handle(turn_timer(trial, 450));

    assert_eq!(trial_timers(&expired), vec![]);
    assert_eq!(core.status("alpha").unwrap().failures, 4);

    let failed = ends(&mut core, trial, Ending::Failed, secs(500));

    assert_eq!(
        trial_timers(&failed),
        vec![("alpha".to_string(), secs(1100))]
    );
    assert_eq!(core.status("alpha").unwrap().failures, 4);
}

#[test]
fn a_new_configuration_ends_every_backing_off_and_returns_every_failure_count_to_zero() {
    let both = || vec![project("alpha"), project("beta")];
    let (mut core, _) = core_at(config(3, both()), secs(0));
    backing_off_alpha(&mut core, work_demand(10));
    let mut beta = started(&core.handle(reading_of("beta", secs(40), work_demand(3))))[0];
    for at in [50, 60] {
        beta = started(&ends(&mut core, beta, Ending::Failed, secs(at)))[0];
    }
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: beta,
        at: secs(70),
    });
    assert_eq!(core.status("beta").unwrap().failures, 2);

    // Alpha asks for no more than the two Children the new configuration starts, so a Slot
    // beta frees by failing is left for beta's next Child.
    core.handle(reading_of("alpha", secs(95), work_demand(2)));
    let configured = core.handle(Event::Configured {
        config: config(3, both()),
        at: secs(100),
    });

    assert_eq!(
        backing_off_ended_records(&configured),
        vec![events::Event::BackingOffEnded {
            project: "alpha".into()
        }]
    );
    let alpha = core.status("alpha").unwrap();
    assert_eq!(
        (alpha.failures, alpha.backing_off, alpha.next_trial),
        (0, false, None)
    );
    assert_eq!(core.status("beta").unwrap().failures, 0);
    let filled = claiming_each(&mut core, configured, secs(101));
    assert_eq!(starts(&filled).len(), 2);
    assert!(starts(&filled).iter().all(|(name, _)| name == "alpha"));

    core.handle(reading_of("beta", secs(110), work_demand(10)));
    for at in [120, 130] {
        let next = ends(&mut core, beta, Ending::Failed, secs(at));
        beta = started(&next)[0];
        core.handle(Event::ChildClaimed {
            subject: Subject::Issue("1".into()),
            child: beta,
            at: secs(at + 1),
        });
    }
    assert_eq!(core.status("beta").unwrap().failures, 2);
    assert!(!core.status("beta").unwrap().backing_off);
    ends(&mut core, beta, Ending::Failed, secs(140));
    assert!(core.status("beta").unwrap().backing_off);
}

#[test]
fn a_first_wait_above_the_ceiling_is_kept_not_cut_down_to_it() {
    let cfg = Config {
        backing_off_first_wait: secs(7200),
        backing_off_ceiling: secs(3600),
        ..config(3, vec![project("alpha")])
    };
    let (mut core, _) = core_at(cfg, secs(0));
    backing_off_alpha(&mut core, work_demand(10));
    assert_eq!(core.status("alpha").unwrap().next_trial, Some(secs(7230)));
    let trial = started(&core.handle(trial_fired(secs(7230))))[0];

    let failed = ends(&mut core, trial, Ending::Failed, secs(7300));

    assert_eq!(
        trial_timers(&failed),
        vec![("alpha".to_string(), secs(14500))]
    );
}

#[test]
fn a_trial_child_that_finds_nothing_keeps_the_wait_the_first_time_and_doubles_it_the_second() {
    let cfg = Config {
        backing_off_ceiling: secs(3600),
        ..config(3, vec![project("alpha")])
    };
    let (mut core, _) = core_at(cfg, secs(0));
    backing_off_alpha(&mut core, work_demand(10));
    let first = started(&core.handle(trial_fired(secs(330))))[0];
    core.handle(Event::ChildFoundNothing {
        child: first,
        at: secs(400),
    });
    let ended = core.handle(Event::ChildEnded {
        child: first,
        at: secs(400),
    });

    assert_eq!(trial_timers(&ended), vec![("alpha".to_string(), secs(700))]);
    assert_eq!(core.status("alpha").unwrap().failures, 3);

    core.handle(reading("alpha", secs(450), 10));
    let second = started(&core.handle(trial_fired(secs(700))))[0];
    core.handle(Event::ChildFoundNothing {
        child: second,
        at: secs(800),
    });
    let ended = core.handle(Event::ChildEnded {
        child: second,
        at: secs(800),
    });

    assert_eq!(
        trial_timers(&ended),
        vec![("alpha".to_string(), secs(1400))]
    );
    assert_eq!(core.status("alpha").unwrap().failures, 4);
}

#[test]
fn a_trial_child_that_settles_failing_is_followed_by_another_after_twice_the_wait() {
    let cfg = Config {
        backing_off_ceiling: secs(3600),
        ..config(3, vec![project("alpha")])
    };
    let (mut core, _) = core_at(cfg, secs(0));
    backing_off_alpha(&mut core, work_demand(10));
    let trial = started(&core.handle(trial_fired(secs(330))))[0];

    let failed = ends(&mut core, trial, Ending::SettledFailing, secs(400));

    assert_eq!(
        trial_timers(&failed),
        vec![("alpha".to_string(), secs(1000))]
    );
    assert_eq!(core.status("alpha").unwrap().failures, 4);
    assert_eq!(core.status("alpha").unwrap().next_trial, Some(secs(1000)));
}

#[test]
fn a_new_configuration_during_a_trial_child_leaves_it_running_as_an_ordinary_child() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    backing_off_alpha(&mut core, work_demand(10));
    let trial = started(&core.handle(trial_fired(secs(330))))[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: trial,
        at: secs(331),
    });

    let configured = core.handle(Event::Configured {
        config: config(3, vec![project("alpha")]),
        at: secs(340),
    });

    assert_eq!(
        backing_off_ended_records(&configured),
        vec![events::Event::BackingOffEnded {
            project: "alpha".into()
        }]
    );
    let status = core.status("alpha").unwrap();
    assert_eq!(
        (status.backing_off, status.failures, status.next_trial),
        (false, 0, None)
    );
    let filled = claiming_each(&mut core, configured, secs(341));
    assert_eq!(started(&filled).len(), 2);

    let done = ends(&mut core, trial, Ending::Complete, secs(400));

    assert_eq!(backing_off_ended_records(&done), vec![]);
    assert_eq!(trial_timers(&done), vec![]);
    assert_eq!(started(&done).len(), 1);
}

#[test]
fn a_probe_after_a_failure_waits_a_quarter_longer_at_the_largest_draw() {
    let (mut core, _) = core_drawing(config(2, vec![project("alpha")]), secs(0), Fixed(u32::MAX));

    let actions = core.handle(failed_probe("alpha", secs(10)));

    assert!(actions.contains(&Action::SetTimer {
        timer: Timer::Probe("alpha".to_string()),
        at: secs(85),
    }));
    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(85)));
    assert_eq!(core.status("alpha").unwrap().probe_interval, Some(secs(60)));
}

#[test]
fn a_probe_after_a_rate_limit_waits_a_quarter_longer_than_the_time_to_the_reset() {
    let (mut core, _) = core_drawing(config(2, vec![project("alpha")]), secs(0), Fixed(u32::MAX));

    let actions = core.handle(refused_probe("alpha", secs(0), Some(secs(120))));

    assert!(actions.contains(&Action::SetTimer {
        timer: Timer::Probe("alpha".to_string()),
        at: secs(150),
    }));
    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(150)));
}

#[test]
fn a_probe_after_a_rate_limit_is_never_set_before_the_reset() {
    let (mut core, _) = core_drawing(config(2, vec![project("alpha")]), secs(0), Fixed(0));

    core.handle(refused_probe("alpha", secs(0), Some(secs(120))));

    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(120)));
}

#[test]
fn a_rate_limit_reset_closer_than_the_base_interval_waits_the_base_interval() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    core.handle(refused_probe("alpha", secs(100), Some(secs(105))));

    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(160)));
}

#[test]
fn the_first_trial_wait_is_a_quarter_longer_at_the_largest_draw() {
    let (mut core, _) = core_drawing(config(3, vec![project("alpha")]), secs(0), Fixed(u32::MAX));

    let third = backing_off_alpha(&mut core, work_demand(10));

    assert_eq!(trial_timers(&third), vec![("alpha".to_string(), secs(405))]);
    assert_eq!(core.status("alpha").unwrap().next_trial, Some(secs(405)));
    assert_eq!(started(&core.handle(trial_fired(secs(404)))), vec![]);
    assert_eq!(started(&core.handle(trial_fired(secs(405)))).len(), 1);
}

#[test]
fn the_first_trial_wait_is_as_declared_at_the_smallest_draw() {
    let (mut core, _) = core_drawing(config(3, vec![project("alpha")]), secs(0), Fixed(0));

    backing_off_alpha(&mut core, work_demand(10));

    assert_eq!(core.status("alpha").unwrap().next_trial, Some(secs(330)));
}

fn quick_first_wait(pool_size: usize) -> Config {
    Config {
        backing_off_first_wait: secs(60),
        ..config(pool_size, vec![project("alpha")])
    }
}

#[test]
fn the_wait_after_a_failed_trial_child_is_a_quarter_longer_at_the_largest_draw() {
    let (mut core, _) = core_drawing(short_gap(quick_first_wait(3)), secs(0), Fixed(u32::MAX));
    backing_off_alpha(&mut core, work_demand(10));
    let trial = started(&core.handle(trial_fired(secs(105))))[0];

    let failed = ends(&mut core, trial, Ending::Failed, secs(110));

    assert_eq!(
        trial_timers(&failed),
        vec![("alpha".to_string(), secs(260))]
    );
    assert_eq!(core.status("alpha").unwrap().next_trial, Some(secs(260)));
}

#[test]
fn the_idle_ceiling_bounds_the_wait_before_the_largest_draw_is_added() {
    let (mut core, _) = core_drawing(config(2, vec![project("alpha")]), secs(0), Fixed(u32::MAX));

    let gaps = next_probes_after_idle_readings(&mut core, 8);

    assert_eq!(
        gaps,
        [75, 150, 300, 600, 750, 750, 750, 750].map(secs).to_vec()
    );
}

#[test]
fn the_backing_off_ceiling_bounds_a_failing_probes_wait_before_the_largest_draw_is_added() {
    let (mut core, _) = core_drawing(config(2, vec![project("alpha")]), secs(0), Fixed(u32::MAX));
    let mut at = secs(0);

    let gaps: Vec<_> = (0..6)
        .map(|_| {
            core.handle(failed_probe("alpha", at));
            let next = core.status("alpha").unwrap().next_probe.unwrap();
            let gap = next - at;
            at = next;
            gap
        })
        .collect();

    assert_eq!(gaps, [75, 150, 300, 375, 375, 375].map(secs).to_vec());
}

#[test]
fn the_backing_off_ceiling_bounds_the_trial_wait_before_the_largest_draw_is_added() {
    let (mut core, _) = core_drawing(short_gap(quick_first_wait(3)), secs(0), Fixed(u32::MAX));
    backing_off_alpha(&mut core, work_demand(50));
    let mut at = secs(30);

    let gaps: Vec<_> = (0..6)
        .map(|_| {
            let due = core.status("alpha").unwrap().next_trial.unwrap();
            let gap = due - at;
            let trial = started(&core.handle(trial_fired(due)))[0];
            at = due + secs(5);
            ends(&mut core, trial, Ending::Failed, at);
            gap
        })
        .collect();

    assert_eq!(gaps, [75, 150, 300, 375, 375, 375].map(secs).to_vec());
}

/// Gives its draws in turn, then starts over.
struct Draws {
    values: Vec<u32>,
    next: usize,
}

impl Source for Draws {
    fn draw(&mut self) -> u32 {
        let value = self.values[self.next % self.values.len()];
        self.next += 1;
        value
    }
}

#[test]
fn two_consecutive_waits_of_the_same_kind_draw_separately() {
    let draws = Draws {
        values: vec![0, 0, u32::MAX, 0],
        next: 0,
    };
    let (mut core, _) = core_drawing(config(2, vec![project("alpha")]), secs(0), draws);

    let gaps = next_probes_after_idle_readings(&mut core, 2);

    // The start takes two draws, the probe offset and the sweep jitter. Declared waits are 60s
    // then 120s; the first gets the largest draw, the second none.
    assert_eq!(gaps, [75, 120].map(secs).to_vec());
}

/// A xorshift32 generator: arbitrary-looking draws that are the same every run.
struct Xorshift(u32);

impl Source for Xorshift {
    fn draw(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
}

#[test]
fn over_generated_draws_no_wait_is_shorter_than_declared_or_over_a_quarter_longer() {
    let (mut core, _) = core_drawing(quick_first_wait(3), secs(0), Xorshift(0x2545_F491));
    let within = |gap: Duration, declared: u64| {
        let declared = secs(declared);
        assert!(
            declared <= gap && gap <= declared + declared / 4,
            "{gap:?} is not within a quarter above {declared:?}"
        );
    };

    // Idle readings: declared waits 60, 120, 240, 480, then the 600 ceiling.
    let mut at = secs(0);
    for declared in [60, 120, 240, 480, 600, 600] {
        core.handle(reading("alpha", at, 0));
        let next = core.status("alpha").unwrap().next_probe.unwrap();
        within(next - at, declared);
        at = next;
    }

    // Failed probes: declared waits 60, 120, 240, then the 300 ceiling.
    for declared in [60, 120, 240, 300, 300] {
        core.handle(failed_probe("alpha", at));
        let next = core.status("alpha").unwrap().next_probe.unwrap();
        within(next - at, declared);
        at = next;
    }

    // A rate limit's wait runs to its reset.
    core.handle(refused_probe("alpha", at, Some(at + secs(120))));
    let next = core.status("alpha").unwrap().next_probe.unwrap();
    within(next - at, 120);
}

#[test]
fn over_generated_draws_no_trial_wait_is_shorter_than_declared_or_over_a_quarter_longer() {
    let (mut core, _) = core_drawing(quick_first_wait(3), secs(0), Xorshift(0x2545_F491));
    backing_off_alpha(&mut core, work_demand(50));
    let mut at = secs(30);

    // Declared waits double from 60 to the 300 ceiling.
    for declared in [60, 120, 240, 300, 300, 300] {
        let declared = secs(declared);
        let due = core.status("alpha").unwrap().next_trial.unwrap();
        assert!(
            declared <= due - at && due - at <= declared + declared / 4,
            "{:?} is not within a quarter above {declared:?}",
            due - at
        );
        let trial = started(&core.handle(trial_fired(due)))[0];
        at = due + secs(5);
        ends(&mut core, trial, Ending::Failed, at);
    }
}

/// u32::MAX is divisible by 3, so these draws place a 60s base interval at exactly 20s,
/// 40s and 60s.
fn thirds() -> Draws {
    Draws {
        values: vec![u32::MAX / 3, u32::MAX / 3 * 2, u32::MAX],
        next: 0,
    }
}

fn first_probe_timer(project: &str, at: Duration) -> Action {
    Action::SetTimer {
        timer: Timer::Probe(project.to_string()),
        at,
    }
}

#[test]
fn after_a_start_the_first_probes_fall_at_the_points_the_source_dictates() {
    let projects = vec![project("alpha"), project("beta"), project("gamma")];
    // Each Project draws its probe offset, then its sweep jitter.
    let draws = Draws {
        values: vec![u32::MAX / 3, 0, u32::MAX / 3 * 2, 0, u32::MAX, 0],
        next: 0,
    };

    let (core, actions) = core_drawing(config(2, projects), secs(100), draws);

    assert_eq!(
        actions,
        vec![
            first_probe_timer("alpha", secs(120)),
            sweep_timer("alpha", secs(700)),
            first_probe_timer("beta", secs(140)),
            sweep_timer("beta", secs(700)),
            first_probe_timer("gamma", secs(160)),
            sweep_timer("gamma", secs(700)),
        ]
    );
    assert_eq!(core.status("beta").unwrap().next_probe, Some(secs(140)));
}

#[test]
fn a_first_probe_timer_probes_its_project_when_due_and_not_before() {
    let (mut core, _) = core_drawing(config(2, vec![project("alpha")]), secs(0), thirds());
    let fired = |at| Event::TimerFired {
        timer: Timer::Probe("alpha".to_string()),
        at,
    };

    assert_eq!(core.handle(fired(secs(19))), vec![]);
    assert_eq!(
        core.handle(fired(secs(20))),
        vec![Action::Probe {
            project: "alpha".to_string()
        }]
    );
}

#[test]
fn after_a_new_configuration_the_first_probes_of_new_projects_are_spread_the_same_way() {
    // The start takes two draws (alpha's probe and sweep), the already known alpha one more,
    // and each new Project a probe draw then a sweep draw.
    let draws = Draws {
        values: vec![0, 0, 0, u32::MAX / 3, 0, u32::MAX / 3 * 2, 0],
        next: 0,
    };
    let (mut core, _) = core_drawing(config(2, vec![project("alpha")]), secs(0), draws);

    let actions = core.handle(Event::Configured {
        config: config(2, vec![project("alpha"), project("beta"), project("gamma")]),
        at: secs(100),
    });

    let timers: Vec<_> = actions
        .into_iter()
        .filter(|a| {
            matches!(
                a,
                Action::SetTimer {
                    timer: Timer::Probe(_),
                    ..
                }
            )
        })
        .collect();
    assert_eq!(
        timers,
        vec![
            first_probe_timer("beta", secs(120)),
            first_probe_timer("gamma", secs(140)),
        ]
    );
    assert_eq!(core.status("gamma").unwrap().next_probe, Some(secs(140)));
}

#[test]
fn the_same_events_with_the_same_source_give_the_same_actions() {
    let story = || {
        let (mut core, mut actions) = core_drawing(
            config(2, vec![project("alpha"), project("beta")]),
            secs(0),
            Xorshift(0x2545_F491),
        );
        for event in [
            Event::TimerFired {
                timer: Timer::Probe("alpha".to_string()),
                at: secs(60),
            },
            reading("alpha", secs(61), 2),
            failed_probe("beta", secs(90)),
            Event::Configured {
                config: config(2, vec![project("alpha"), project("beta"), project("gamma")]),
                at: secs(100),
            },
            reading("alpha", secs(200), 0),
        ] {
            actions.extend(core.handle(event));
        }
        actions
    };

    let first = story();

    assert!(first.iter().any(|a| matches!(a, Action::SetTimer { .. })));
    assert_eq!(first, story());
}

fn stop_starting(at: u64) -> Event {
    Event::StopStarting { at: secs(at) }
}

#[test]
fn told_to_start_nothing_new_the_core_starts_no_child_though_slots_are_free_and_demand_remains() {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 4)))[0];

    assert_eq!(core.handle(stop_starting(2)), vec![]);
    let claimed = core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first,
        at: secs(3),
    });
    let later = core.handle(reading("alpha", secs(4), 4));

    assert_eq!(started(&claimed), vec![]);
    assert_eq!(started(&later), vec![]);
    assert_eq!(core.starting_turn(), None);
}

#[test]
fn after_stop_starting_the_holder_keeps_the_turn_until_it_claims() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 3)))[0];

    core.handle(stop_starting(2));
    assert_eq!(core.starting_turn(), Some(first));

    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: first,
        at: secs(3),
    });
    assert_eq!(core.starting_turn(), None);
}

#[test]
fn after_stop_starting_the_holder_exiting_frees_the_turn() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 3)))[0];

    core.handle(stop_starting(2));
    let actions = core.handle(Event::ChildEnded {
        child: first,
        at: secs(3),
    });

    assert_eq!(started(&actions), vec![]);
    assert_eq!(core.starting_turn(), None);
}

#[test]
fn after_stop_starting_the_turn_bound_frees_the_turn() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(10), 3)))[0];

    core.handle(stop_starting(11));
    let actions = core.handle(turn_timer(first, 130));

    assert_eq!(started(&actions), vec![]);
    assert_eq!(core.starting_turn(), None);
}

#[test]
fn after_stop_starting_a_hold_ending_starts_no_child() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(held("alpha", "quota", secs(1)));
    assert_eq!(started(&core.handle(reading("alpha", secs(2), 2))), vec![]);

    core.handle(stop_starting(3));
    let actions = core.handle(hold_ended("alpha", "quota", secs(4)));

    assert_eq!(started(&actions), vec![]);
}

#[test]
fn after_stop_starting_probes_are_still_asked_for() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(stop_starting(1));

    let reading = core.handle(reading("alpha", secs(2), 2));
    let due = core.handle(Event::TimerFired {
        timer: Timer::Probe("alpha".to_string()),
        at: secs(200),
    });

    assert_eq!(started(&reading), vec![]);
    assert!(
        reading
            .iter()
            .any(|a| matches!(a, Action::SetTimer { timer: Timer::Probe(p), .. } if p == "alpha"))
    );
    assert_eq!(
        due,
        vec![Action::Probe {
            project: "alpha".to_string()
        }]
    );
}

fn handed(id: u64, project: &str, kind: Kind, slot: usize, claimed: bool) -> Handed {
    Handed {
        child: ChildId(id),
        project: project.to_string(),
        kind,
        slot,
        claimed,
        issue: None,
        waiting: false,
        acct: None,
    }
}

#[test]
fn a_core_created_with_a_full_pool_of_handed_children_starts_nothing_until_one_exits() {
    let (mut core, _) = core_handed(
        config(2, vec![project("alpha")]),
        secs(0),
        vec![
            handed(0, "alpha", Kind::Work, 0, true),
            handed(1, "alpha", Kind::Work, 1, true),
        ],
    );

    let full = core.handle(reading("alpha", secs(1), 4));
    let freed = core.handle(Event::ChildEnded {
        child: ChildId(0),
        at: secs(2),
    });

    assert_eq!(started(&full), vec![]);
    assert_eq!(starts(&freed), vec![("alpha".to_string(), 0)]);
}

#[test]
fn a_handed_childs_failure_is_counted_for_its_project_and_its_exit_frees_the_slot() {
    let (mut core, _) = core_handed(
        config(2, vec![project("alpha")]),
        secs(0),
        vec![handed(4, "alpha", Kind::Work, 1, true)],
    );
    assert_eq!(core.status("alpha").unwrap().running, 1);

    ends(&mut core, ChildId(4), Ending::Failed, secs(1));

    let status = core.status("alpha").unwrap();
    assert_eq!(status.running, 0);
    assert_eq!(status.failures, 1);
}
#[test]
fn a_handed_child_of_an_unknown_kind_holds_its_slot_and_its_failure_is_not_counted() {
    let (mut core, _) = core_handed(
        config(2, vec![project("alpha")]),
        secs(0),
        vec![handed(4, "alpha", Kind::Unknown, 1, true)],
    );
    assert_eq!(core.status("alpha").unwrap().running, 1);

    ends(&mut core, ChildId(4), Ending::Failed, secs(1));

    let status = core.status("alpha").unwrap();
    assert_eq!(status.running, 0);
    assert_eq!(status.failures, 0);
}

#[test]
fn a_project_with_handed_children_is_behind_an_equal_project_with_none_when_a_slot_comes_free() {
    let (mut core, _) = core_handed(
        config(2, vec![project("alpha"), project("beta")]),
        secs(0),
        vec![
            handed(0, "alpha", Kind::Work, 0, true),
            handed(1, "alpha", Kind::Work, 1, true),
        ],
    );
    core.handle(reading("alpha", secs(1), 4));
    core.handle(reading("beta", secs(1), 4));

    let freed = core.handle(Event::ChildEnded {
        child: ChildId(0),
        at: secs(2),
    });

    assert_eq!(starts(&freed), vec![("beta".to_string(), 0)]);
}

#[test]
fn a_handed_research_child_puts_work_first_and_a_second_research_child_after_it() {
    let (mut core, _) = core_handed(
        config(3, vec![project("alpha")]),
        secs(0),
        vec![handed(0, "alpha", Kind::Research, 0, true)],
    );

    let actions = core.handle(reading_of(
        "alpha",
        secs(1),
        Demand {
            recover: 0,
            research: 2,
            work: 1,
            security: 0,
        },
    ));
    let after_work = core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: started(&actions)[0],
        at: secs(2),
    });

    assert_eq!(kinds(&actions), vec![Kind::Work]);
    assert_eq!(kinds(&after_work), vec![Kind::Research]);
}

#[test]
fn a_handed_recover_child_puts_the_later_kinds_first_and_a_second_recover_child_after_them() {
    let (mut core, _) = core_handed(
        config(4, vec![project("alpha")]),
        secs(0),
        vec![handed(0, "alpha", Kind::Recover, 0, true)],
    );

    let first = core.handle(reading_of(
        "alpha",
        secs(1),
        Demand {
            recover: 2,
            research: 1,
            work: 1,
            security: 0,
        },
    ));
    let actions = claiming_each(&mut core, first, secs(2));

    assert_eq!(
        kinds(&actions),
        vec![Kind::Research, Kind::Work, Kind::Recover]
    );
}

#[test]
fn an_unclaimed_handed_child_counts_as_started_for_remaining_demand_and_holds_no_turn() {
    let (mut core, _) = core_handed(
        config(3, vec![project("alpha"), project("beta")]),
        secs(0),
        vec![handed(0, "alpha", Kind::Work, 0, false)],
    );
    assert_eq!(core.starting_turn(), None);

    let covered = core.handle(reading_of("alpha", secs(1), work_demand(1)));
    let other = core.handle(reading_of("beta", secs(1), work_demand(1)));

    assert_eq!(started(&covered), vec![]);
    assert_eq!(starts(&other), vec![("beta".to_string(), 1)]);
}

#[test]
fn a_new_core_with_handed_children_begins_with_no_failures_no_backing_off_and_the_base_interval() {
    let (mut core, _) = core_handed(
        config(3, vec![project("alpha")]),
        secs(0),
        vec![handed(0, "alpha", Kind::Work, 0, true)],
    );
    core.handle(reading("alpha", secs(1), 0));

    let status = core.status("alpha").unwrap();

    assert_eq!(status.failures, 0);
    assert!(!status.backing_off);
    assert_eq!(status.probe_interval, Some(secs(60)));
}

#[test]
fn a_child_started_after_a_handover_does_not_reuse_a_handed_id() {
    let (mut core, _) = core_handed(
        config(4, vec![project("alpha")]),
        secs(0),
        vec![
            handed(7, "alpha", Kind::Work, 0, true),
            handed(3, "alpha", Kind::Work, 1, true),
        ],
    );

    let new = started(&core.handle(reading("alpha", secs(1), 4)))[0];

    assert!(new > ChildId(7));
}

#[test]
fn a_project_is_swept_one_sweep_interval_after_it_is_enabled_and_not_before() {
    let (mut core, actions) = core_at(config(2, vec![project("alpha")]), secs(10));

    assert!(actions.contains(&Action::SetTimer {
        timer: Timer::Sweep("alpha".to_string()),
        at: secs(610),
    }));
    let early = core.handle(Event::TimerFired {
        timer: Timer::Sweep("alpha".to_string()),
        at: secs(609),
    });
    assert!(early.is_empty());
    let due = core.handle(Event::TimerFired {
        timer: Timer::Sweep("alpha".to_string()),
        at: secs(610),
    });
    assert!(due.contains(&Action::Sweep {
        project: "alpha".to_string()
    }));
}

#[test]
fn a_sweep_asks_the_next_one_interval_after_the_firing() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    let actions = core.handle(Event::TimerFired {
        timer: Timer::Sweep("alpha".to_string()),
        at: secs(650),
    });

    assert!(actions.contains(&Action::SetTimer {
        timer: Timer::Sweep("alpha".to_string()),
        at: secs(1250),
    }));
    let again = core.handle(Event::TimerFired {
        timer: Timer::Sweep("alpha".to_string()),
        at: secs(1249),
    });
    assert!(again.is_empty());
}

fn sweep_timer(project: &str, at: Duration) -> Action {
    Action::SetTimer {
        timer: Timer::Sweep(project.to_string()),
        at,
    }
}

fn sweep_fires(core: &mut Core, project: &str, at: u64) -> Vec<Action> {
    core.handle(Event::TimerFired {
        timer: Timer::Sweep(project.to_string()),
        at: secs(at),
    })
}

fn sweeps(actions: &[Action]) -> usize {
    actions
        .iter()
        .filter(|a| matches!(a, Action::Sweep { .. }))
        .count()
}

#[test]
fn a_sweep_still_running_when_the_next_falls_due_does_not_lead_to_a_second_being_asked_for() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    assert_eq!(sweeps(&sweep_fires(&mut core, "alpha", 600)), 1);

    let overlapping = sweep_fires(&mut core, "alpha", 1200);

    assert_eq!(sweeps(&overlapping), 0);
    assert!(overlapping.contains(&sweep_timer("alpha", secs(1800))));
    core.handle(Event::Swept {
        project: "alpha".to_string(),
        at: secs(1300),
    });
    assert_eq!(sweeps(&sweep_fires(&mut core, "alpha", 1800)), 1);
}

#[test]
fn the_wait_between_sweeps_is_lengthened_by_a_draw() {
    let draws = Draws {
        // The leading 0 is the first probe's spread draw in `enable`, taken before the sweep's.
        values: vec![0, u32::MAX, u32::MAX],
        next: 0,
    };
    let (mut core, started) = core_drawing(config(2, vec![project("alpha")]), secs(0), draws);

    // The largest draw adds a quarter to the 600s interval, at the start and after each firing.
    assert!(started.contains(&sweep_timer("alpha", secs(750))));
    assert!(sweep_fires(&mut core, "alpha", 750).contains(&sweep_timer("alpha", secs(1500))));
}

#[test]
fn a_new_sweep_interval_does_not_move_a_sweep_already_set_and_applies_from_the_next_due() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let shorter = Config {
        sweep_interval: secs(100),
        ..config(2, vec![project("alpha")])
    };

    let configured = core.handle(Event::Configured {
        config: shorter,
        at: secs(50),
    });

    assert!(!configured.iter().any(|a| matches!(
        a,
        Action::SetTimer {
            timer: Timer::Sweep(_),
            ..
        }
    )));
    assert_eq!(sweeps(&sweep_fires(&mut core, "alpha", 150)), 0);
    let due = sweep_fires(&mut core, "alpha", 600);
    assert_eq!(sweeps(&due), 1);
    assert!(due.contains(&sweep_timer("alpha", secs(700))));
}

#[test]
fn the_result_of_a_sweep_of_a_project_disabled_meanwhile_is_published_but_leaves_no_state() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    sweep_fires(&mut core, "alpha", 600);
    let disabled = ProjectConfig {
        enabled: false,
        ..project("alpha")
    };
    core.handle(Event::Configured {
        config: config(2, vec![disabled]),
        at: secs(700),
    });

    assert_eq!(
        core.handle(sweep_failed("alpha", 710)),
        vec![Action::Publish(Box::new(sweep_failed_published(None)))]
    );

    assert!(core.status("alpha").is_none());
    core.handle(Event::Configured {
        config: config(2, vec![project("alpha")]),
        at: secs(800),
    });
    assert!(!core.status("alpha").unwrap().sweep_failing);
}

fn sweep_failed(project: &str, at: u64) -> Event {
    Event::SweepFailed {
        project: project.to_string(),
        at: secs(at),
        output: None,
    }
}

#[test]
fn a_failed_sweep_leaves_the_projects_starts_and_failure_count_unchanged_and_shows_in_the_status() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let child = started(&core.handle(reading("alpha", secs(1), 10)))[0];
    let before = core.status("alpha").unwrap();
    sweep_fires(&mut core, "alpha", 600);

    let actions = core.handle(sweep_failed("alpha", 610));

    assert_eq!(
        actions,
        vec![Action::Publish(Box::new(events::Event::SweepFailed {
            project: "alpha".to_string(),
            output: None,
        }))]
    );
    let status = core.status("alpha").unwrap();
    assert!(status.sweep_failing);
    assert_eq!(status.held, Vec::<String>::new());
    assert_eq!(
        ProjectStatus {
            sweep_failing: false,
            ..status
        },
        before
    );
    assert_eq!(core.starting_turn(), Some(child));
    core.handle(Event::Swept {
        project: "alpha".to_string(),
        at: secs(1210),
    });
    assert!(!core.status("alpha").unwrap().sweep_failing);
}

#[test]
fn the_sweep_after_a_failed_one_is_still_asked_for_on_the_interval() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    sweep_fires(&mut core, "alpha", 600);
    core.handle(sweep_failed("alpha", 601));

    let actions = sweep_fires(&mut core, "alpha", 1200);

    assert_eq!(sweeps(&actions), 1);
    assert!(actions.contains(&sweep_timer("alpha", secs(1800))));
}

#[test]
fn a_sweep_is_asked_for_while_a_started_child_holds_the_turn() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let holder = started(&core.handle(reading("alpha", secs(1), 2)))[0];

    let actions = sweep_fires(&mut core, "alpha", 600);

    assert_eq!(sweeps(&actions), 1);
    assert_eq!(starts(&actions), vec![]);
    assert_eq!(core.starting_turn(), Some(holder));
}

#[test]
fn a_sweep_is_asked_for_while_every_slot_is_busy() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let child = started(&core.handle(reading("alpha", secs(1), 5)))[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child,
        at: secs(2),
    });

    let actions = sweep_fires(&mut core, "alpha", 600);

    assert_eq!(sweeps(&actions), 1);
    assert_eq!(starts(&actions), vec![]);
    assert_eq!(core.status("alpha").unwrap().running, 1);
}

#[test]
fn a_sweep_is_asked_for_while_the_project_is_held() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(held("alpha", "quota", secs(1)));

    let actions = sweep_fires(&mut core, "alpha", 600);

    assert_eq!(sweeps(&actions), 1);
    assert_eq!(core.status("alpha").unwrap().held, vec!["quota"]);
}

#[test]
fn a_sweep_is_asked_for_while_the_project_is_backing_off() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let mut next = started(&core.handle(reading("alpha", secs(1), 10)))[0];
    for at in [10, 20] {
        next = started(&ends(&mut core, next, Ending::Failed, secs(at)))[0];
    }
    ends(&mut core, next, Ending::Failed, secs(30));
    assert!(core.status("alpha").unwrap().backing_off);

    let actions = sweep_fires(&mut core, "alpha", 600);

    assert_eq!(sweeps(&actions), 1);
    assert_eq!(starts(&actions), vec![]);
    assert_eq!(core.status("alpha").unwrap().failures, 3);
}

#[test]
fn a_sweep_is_asked_for_whether_or_not_the_project_has_demand() {
    let (mut core, _) = core_at(config(2, vec![project("alpha"), project("beta")]), secs(0));
    core.handle(reading("alpha", secs(1), 0));
    core.handle(reading("beta", secs(1), 3));

    assert_eq!(sweeps(&sweep_fires(&mut core, "alpha", 600)), 1);
    assert_eq!(sweeps(&sweep_fires(&mut core, "beta", 600)), 1);
}

#[test]
fn no_sweep_is_asked_for_once_starting_has_stopped() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(Event::StopStarting { at: secs(5) });

    let actions = sweep_fires(&mut core, "alpha", 600);

    assert_eq!(sweeps(&actions), 0);
}

fn box_built(project: &str, result: BoxResult, at: Duration) -> Event {
    Event::BoxBuilt {
        project: project.to_string(),
        result,
        output: format!("{project}-build.log"),
        seconds: 0,
        at,
    }
}

fn build_box(project: &str) -> Action {
    Action::BuildBox {
        project: project.to_string(),
    }
}

/// A core as it starts, its Runtime checks passed and its Boxes not yet built.
fn unbuilt(config: Config, at: Duration) -> (Core, Vec<Action>) {
    checked(unchecked(config, at), at)
}

/// A core whose every asked Runtime check passes at once, leaving the Boxes it then asks for
/// unbuilt.
fn checked((mut core, first): (Core, Vec<Action>), at: Duration) -> (Core, Vec<Action>) {
    let mut actions = first;
    let checks: Vec<_> = actions
        .iter()
        .filter_map(|a| match a {
            Action::CheckRuntime { project } => Some(project.clone()),
            _ => None,
        })
        .collect();
    for project in checks {
        actions.extend(core.handle(runtime_checked(&project, RuntimeCheckResult::Passed, at)));
    }
    (core, actions)
}

#[test]
fn a_project_is_held_for_its_box_from_the_start_and_its_build_is_asked() {
    let (core, actions) = unbuilt(config(2, vec![project("alpha")]), secs(0));

    assert!(actions.contains(&box_held("alpha")));
    assert!(actions.contains(&build_box("alpha")));
    assert_eq!(core.status("alpha").unwrap().held, vec![BOX_CAUSE]);
}

#[test]
fn a_passing_build_releases_the_project_and_its_waiting_demand_is_acted_on() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));
    let held = core.handle(reading("alpha", secs(1), 1));
    assert_eq!(starts(&held), vec![]);

    let actions = core.handle(box_built("alpha", BoxResult::Passed, secs(2)));

    assert_eq!(starts(&actions), vec![("alpha".to_string(), 0)]);
    assert!(actions.contains(&box_hold_ended("alpha")));
    assert_eq!(core.status("alpha").unwrap().held, Vec::<String>::new());
}

#[test]
fn a_failed_or_timed_out_build_leaves_the_project_held_and_is_recorded() {
    let both_at_once = Config {
        box_builds: 2,
        ..config(2, vec![project("alpha"), project("beta")])
    };
    let (mut core, _) = unbuilt(both_at_once, secs(0));
    core.handle(reading("alpha", secs(1), 1));
    core.handle(reading("beta", secs(1), 1));

    let failed = core.handle(box_built("alpha", BoxResult::Failed, secs(2)));
    let timed_out = core.handle(box_built("beta", BoxResult::TimedOut, secs(2)));

    for (actions, project, result) in [
        (failed, "alpha", BoxResult::Failed),
        (timed_out, "beta", BoxResult::TimedOut),
    ] {
        assert_eq!(actions[0], box_built_record(project, result, 0));
        assert!(
            actions[1..]
                .iter()
                .all(|a| matches!(a, Action::SetTimer { .. }))
        );
    }
    assert_eq!(core.status("alpha").unwrap().held, vec![BOX_CAUSE]);
    assert_eq!(core.status("beta").unwrap().held, vec![BOX_CAUSE]);
}

#[test]
fn a_failed_build_falls_due_again_one_check_interval_later() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));

    let actions = core.handle(box_built("alpha", BoxResult::Failed, secs(2)));

    assert_eq!(
        actions,
        vec![
            box_built_record("alpha", BoxResult::Failed, 0),
            Action::SetTimer {
                timer: Timer::BoxBuild("alpha".to_string()),
                at: secs(902)
            }
        ]
    );
}

/// A config whose Backing off ceiling is four check intervals, so a Box wait has room to grow.
fn roomy_ceiling() -> Config {
    Config {
        backing_off_ceiling: secs(3600),
        ..config(2, vec![project("alpha")])
    }
}

/// Ends the Project's build as `result` at `at` and answers when the next one falls due.
fn next_build_due(core: &mut Core, result: BoxResult, at: Duration) -> Duration {
    let actions = core.handle(box_built("alpha", result, at));
    actions
        .iter()
        .find_map(|a| match a {
            Action::SetTimer {
                timer: Timer::BoxBuild(_),
                at,
            } => Some(*at),
            _ => None,
        })
        .expect("the build ending sets the next build's timer")
}

fn run_a_build_again(core: &mut Core, at: Duration) {
    core.handle(Event::TimerFired {
        timer: Timer::BoxBuild("alpha".to_string()),
        at,
    });
}

#[test]
fn successive_failed_builds_double_the_wait_up_to_the_ceiling() {
    let (mut core, _) = unbuilt(roomy_ceiling(), secs(0));
    let mut at = secs(0);
    let mut waits = Vec::new();

    for _ in 0..5 {
        let due = next_build_due(&mut core, BoxResult::Failed, at);
        waits.push(due - at);
        at = due;
        run_a_build_again(&mut core, at);
    }

    assert_eq!(waits, [900, 1800, 3600, 3600, 3600].map(secs).to_vec());
}

#[test]
fn a_build_ended_by_its_time_limit_lengthens_the_wait_as_a_failed_build_does() {
    let (mut core, _) = unbuilt(roomy_ceiling(), secs(0));
    let first = next_build_due(&mut core, BoxResult::TimedOut, secs(0));
    run_a_build_again(&mut core, first);

    let second = next_build_due(&mut core, BoxResult::TimedOut, first);

    assert_eq!((first, second - first), (secs(900), secs(1800)));
}

#[test]
fn a_passed_build_returns_the_wait_to_one_check_interval() {
    let (mut core, _) = unbuilt(roomy_ceiling(), secs(0));
    let mut at = secs(0);
    for result in [BoxResult::Failed, BoxResult::Failed, BoxResult::Passed] {
        at = next_build_due(&mut core, result, at);
        run_a_build_again(&mut core, at);
    }

    let due = next_build_due(&mut core, BoxResult::Failed, at);

    assert_eq!(due - at, secs(900));
}

#[test]
fn a_new_configuration_returns_the_wait_to_one_check_interval() {
    let (mut core, _) = unbuilt(roomy_ceiling(), secs(0));
    let mut at = secs(0);
    for _ in 0..3 {
        at = next_build_due(&mut core, BoxResult::Failed, at);
        run_a_build_again(&mut core, at);
    }
    pass_checks(
        &mut core,
        Event::Configured {
            config: roomy_ceiling(),
            at,
        },
    );

    let due = next_build_due(&mut core, BoxResult::Failed, at);

    assert_eq!(due - at, secs(900));
}

#[test]
fn a_new_configuration_pulls_a_failing_builds_later_due_in_to_one_check_interval() {
    let (mut core, _) = unbuilt(roomy_ceiling(), secs(0));
    let mut at = secs(0);
    for _ in 0..2 {
        at = next_build_due(&mut core, BoxResult::Failed, at);
        run_a_build_again(&mut core, at);
    }
    // The third failure, at 2700s, waits 3600s: the next build is due at 6300s.
    next_build_due(&mut core, BoxResult::Failed, at);
    let configured = secs(2800);

    let actions = reconfigured(&mut core, roomy_ceiling(), configured);

    assert!(actions.contains(&Action::SetTimer {
        timer: Timer::BoxBuild("alpha".to_string()),
        at: configured + secs(900)
    }));
    let fired = core.handle(Event::TimerFired {
        timer: Timer::BoxBuild("alpha".to_string()),
        at: configured + secs(900),
    });
    assert_eq!(fired, vec![build_box("alpha")]);
    assert_eq!(core.status("alpha").unwrap().held, vec![BOX_CAUSE]);
}

#[test]
fn a_new_configuration_keeps_a_failing_builds_sooner_due() {
    let (mut core, _) = unbuilt(roomy_ceiling(), secs(0));
    let due = next_build_due(&mut core, BoxResult::Failed, secs(0));
    assert_eq!(due, secs(900));

    let actions = reconfigured(&mut core, roomy_ceiling(), secs(500));

    assert!(!actions.iter().any(|a| matches!(
        a,
        Action::SetTimer {
            timer: Timer::BoxBuild(_),
            ..
        }
    )));
    let fired = core.handle(Event::TimerFired {
        timer: Timer::BoxBuild("alpha".to_string()),
        at: due,
    });
    assert_eq!(fired, vec![build_box("alpha")]);
}

#[test]
fn successive_failed_builds_keep_the_project_held_until_one_passes() {
    let (mut core, _) = unbuilt(roomy_ceiling(), secs(0));
    let held = box_held("alpha");
    let mut at = secs(0);
    let mut records = Vec::new();

    for result in [BoxResult::Failed, BoxResult::Failed, BoxResult::Passed] {
        let actions = core.handle(box_built("alpha", result, at));
        at = actions
            .iter()
            .find_map(|a| match a {
                Action::SetTimer {
                    timer: Timer::BoxBuild(_),
                    at,
                } => Some(*at),
                _ => None,
            })
            .unwrap();
        records.extend(
            actions
                .into_iter()
                .filter(|a| matches!(a, Action::Publish(_))),
        );
        run_a_build_again(&mut core, at);
    }

    assert!(!records.contains(&held));
    assert_eq!(
        records,
        vec![
            box_built_record("alpha", BoxResult::Failed, 0),
            box_built_record("alpha", BoxResult::Failed, 0),
            box_built_record("alpha", BoxResult::Passed, 0),
            box_hold_ended("alpha")
        ]
    );
}

#[test]
fn failed_builds_leave_the_failure_count_and_probe_interval_alone() {
    let (mut core, _) = unbuilt(roomy_ceiling(), secs(0));
    core.handle(failed_probe("alpha", secs(0)));
    core.handle(failed_probe("alpha", secs(60)));
    let before = core.status("alpha").unwrap();
    let mut at = secs(100);

    for _ in 0..3 {
        at = next_build_due(&mut core, BoxResult::Failed, at);
        run_a_build_again(&mut core, at);
    }

    let after = core.status("alpha").unwrap();
    assert_eq!(after.failures, before.failures);
    assert_eq!(after.probe_interval, before.probe_interval);
    assert_eq!(after.probe_interval, Some(secs(120)));
}

#[test]
fn the_check_timer_asks_for_the_build_again() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));
    core.handle(box_built("alpha", BoxResult::TimedOut, secs(2)));

    let actions = core.handle(Event::TimerFired {
        timer: Timer::BoxBuild("alpha".to_string()),
        at: secs(902),
    });

    assert_eq!(actions, vec![build_box("alpha")]);
}

#[test]
fn a_failed_builds_wait_is_lengthened_by_the_draw() {
    let all = Draws {
        values: vec![u32::MAX],
        next: 0,
    };
    let (mut core, _) = checked(
        Core::new(
            config(2, vec![project("alpha")]),
            secs(0),
            Box::new(all),
            Vec::new(),
        ),
        secs(0),
    );

    let due = next_build_due(&mut core, BoxResult::Failed, secs(2));

    // A check interval of 900s lengthened by its full quarter.
    assert_eq!(due, secs(2 + 1125));
}

#[test]
fn a_failed_builds_doubling_wait_is_undrawn_so_the_largest_draw_does_not_compound() {
    let all = Draws {
        values: vec![u32::MAX],
        next: 0,
    };
    let (mut core, _) = checked(
        Core::new(roomy_ceiling(), secs(0), Box::new(all), Vec::new()),
        secs(0),
    );
    let mut at = secs(0);
    let mut waits = Vec::new();

    for _ in 0..3 {
        let due = next_build_due(&mut core, BoxResult::Failed, at);
        waits.push(due - at);
        at = due;
        run_a_build_again(&mut core, at);
    }

    // 900s, 1800s and 3600s, each lengthened by its full quarter.
    assert_eq!(waits, [1125, 2250, 4500].map(secs).to_vec());
}

#[test]
fn a_failed_builds_wait_is_never_below_a_check_interval_when_the_ceiling_is_lower() {
    // The ceiling of 300s is below the check interval of 900s.
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));
    let mut at = secs(0);
    let mut waits = Vec::new();

    for _ in 0..3 {
        let due = next_build_due(&mut core, BoxResult::Failed, at);
        waits.push(due - at);
        at = due;
        run_a_build_again(&mut core, at);
    }

    assert_eq!(waits, [900, 900, 900].map(secs).to_vec());
}

#[test]
fn a_build_is_asked_for_while_a_child_holds_the_starting_turn() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));
    core.handle(box_built("alpha", BoxResult::Passed, secs(0)));
    let begun = core.handle(reading("alpha", secs(899), 1));
    assert_eq!(started(&begun).len(), 1);

    let actions = core.handle(Event::TimerFired {
        timer: Timer::BoxBuild("alpha".to_string()),
        at: secs(900),
    });

    assert_eq!(actions, vec![build_box("alpha")]);
}

#[test]
fn a_passing_build_leaves_a_hold_an_edge_reported_in_force() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));
    core.handle(Event::Held {
        project: "alpha".to_string(),
        cause: "operator".to_string(),
        at: secs(1),
    });
    core.handle(reading("alpha", secs(1), 1));

    let actions = core.handle(box_built("alpha", BoxResult::Passed, secs(2)));

    assert_eq!(starts(&actions), vec![]);
    assert_eq!(core.status("alpha").unwrap().held, vec!["operator"]);
}

// The edge only reports builds the core asked for, so this path is effectively
// unreachable; the record it writes is incidental, not a feature.
#[test]
fn a_build_that_ends_for_a_project_the_core_does_not_know_changes_nothing_but_the_record() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));

    let actions = core.handle(box_built("gamma", BoxResult::Passed, secs(2)));

    assert_eq!(
        actions,
        vec![box_built_record("gamma", BoxResult::Passed, 0)]
    );
}

#[test]
fn a_project_enabled_again_is_held_for_its_box_again() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));
    core.handle(box_built("alpha", BoxResult::Passed, secs(1)));
    reconfigured(&mut core, config(2, vec![disabled("alpha")]), secs(2));

    let actions = reconfigured(&mut core, config(2, vec![project("alpha")]), secs(3));

    assert!(actions.contains(&build_box("alpha")));
    assert_eq!(core.status("alpha").unwrap().held, vec![BOX_CAUSE]);
}

#[test]
fn a_check_timer_from_before_the_project_was_enabled_again_does_nothing() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));
    core.handle(box_built("alpha", BoxResult::Failed, secs(1)));
    reconfigured(&mut core, config(2, vec![disabled("alpha")]), secs(2));
    reconfigured(&mut core, config(2, vec![project("alpha")]), secs(3));

    let actions = core.handle(Event::TimerFired {
        timer: Timer::BoxBuild("alpha".to_string()),
        at: secs(901),
    });

    assert_eq!(actions, vec![]);
}

#[test]
fn status_reports_the_last_build_and_when_the_next_falls_due() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));
    let running = core.status("alpha").unwrap();
    assert_eq!(running.last_box_build, None);
    assert_eq!(running.next_box_build, None);

    core.handle(box_built("alpha", BoxResult::TimedOut, secs(2)));

    let failed = core.status("alpha").unwrap();
    assert_eq!(
        failed.last_box_build,
        Some(BoxBuild {
            at: secs(2),
            result: BoxResult::TimedOut,
            output: "alpha-build.log".to_string()
        })
    );
    assert_eq!(failed.next_box_build, Some(secs(902)));

    core.handle(Event::TimerFired {
        timer: Timer::BoxBuild("alpha".to_string()),
        at: secs(902),
    });
    assert_eq!(core.status("alpha").unwrap().next_box_build, None);

    core.handle(box_built("alpha", BoxResult::Passed, secs(910)));
    let passed = core.status("alpha").unwrap();
    assert_eq!(passed.last_box_build.unwrap().result, BoxResult::Passed);
    assert_eq!(passed.next_box_build, Some(secs(1810)));
}

#[test]
fn a_passing_build_schedules_the_next_check_and_a_routine_pass_writes_nothing() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));
    let first = core.handle(box_built("alpha", BoxResult::Passed, secs(2)));
    assert!(first.contains(&Action::SetTimer {
        timer: Timer::BoxBuild("alpha".to_string()),
        at: secs(902)
    }));
    core.handle(Event::TimerFired {
        timer: Timer::BoxBuild("alpha".to_string()),
        at: secs(902),
    });

    let routine = core.handle(box_built("alpha", BoxResult::Passed, secs(910)));

    assert_eq!(
        routine,
        vec![Action::SetTimer {
            timer: Timer::BoxBuild("alpha".to_string()),
            at: secs(1810)
        }]
    );
}

fn box_built_in(project: &str, result: BoxResult, seconds: u64, at: Duration) -> Event {
    Event::BoxBuilt {
        project: project.to_string(),
        result,
        output: format!("{project}-build.log"),
        seconds,
        at,
    }
}

fn box_built_record(project: &str, result: BoxResult, seconds: u64) -> Action {
    Action::Publish(Box::new(events::Event::BoxBuilt {
        project: project.to_string(),
        result: match result {
            BoxResult::Passed => "passed",
            BoxResult::Failed => "failed",
            BoxResult::TimedOut => "timed-out",
        }
        .into(),
        output: format!("{project}-build.log"),
        seconds,
    }))
}

#[test]
fn the_first_build_since_start_is_recorded_with_its_seconds_and_a_rebuild_that_passes_is_not() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));

    let first = core.handle(box_built_in("alpha", BoxResult::Passed, 7, secs(2)));
    assert_eq!(first[0], box_built_record("alpha", BoxResult::Passed, 7));

    core.handle(Event::TimerFired {
        timer: Timer::BoxBuild("alpha".to_string()),
        at: secs(902),
    });
    let second = core.handle(box_built_in("alpha", BoxResult::Passed, 9, secs(910)));
    assert!(!second.iter().any(|a| matches!(a, Action::Publish(_))));
}

fn recorded_builds(actions: &[Action]) -> Vec<&Action> {
    actions.iter().filter(|a| is_box_built(a)).collect()
}

fn rebuild_fires(core: &mut Core, project: &str, at: u64) {
    core.handle(Event::TimerFired {
        timer: Timer::BoxBuild(project.to_string()),
        at: secs(at),
    });
}

#[test]
fn a_project_enabled_mid_run_has_its_first_build_recorded_but_another_rebuild_that_passes_is_not() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha"), disabled("beta")]), secs(0));
    core.handle(box_built("alpha", BoxResult::Passed, secs(2)));
    let enabled = pass_checks(
        &mut core,
        Event::Configured {
            config: config(2, vec![project("alpha"), project("beta")]),
            at: secs(3),
        },
    );
    assert!(enabled.contains(&build_box("beta")));

    let first = core.handle(box_built("beta", BoxResult::Passed, secs(5)));
    assert_eq!(first[0], box_built_record("beta", BoxResult::Passed, 0));

    rebuild_fires(&mut core, "alpha", 902);
    let routine = core.handle(box_built("alpha", BoxResult::Passed, secs(910)));
    assert_eq!(recorded_builds(&routine), Vec::<&Action>::new());
}

#[test]
fn a_project_enabled_again_has_its_next_build_recorded_even_after_a_pass() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));
    core.handle(box_built("alpha", BoxResult::Passed, secs(1)));
    reconfigured(&mut core, config(2, vec![disabled("alpha")]), secs(2));
    let asked = pass_checks(
        &mut core,
        Event::Configured {
            config: config(2, vec![project("alpha")]),
            at: secs(3),
        },
    );
    assert!(asked.contains(&build_box("alpha")));

    let again = core.handle(box_built("alpha", BoxResult::Passed, secs(4)));

    assert_eq!(again[0], box_built_record("alpha", BoxResult::Passed, 0));
}

#[test]
fn a_passing_build_asked_before_a_disable_is_no_first_but_a_failed_one_is_recorded() {
    for (result, recorded) in [(BoxResult::Passed, false), (BoxResult::TimedOut, true)] {
        let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));
        reconfigured(&mut core, config(2, vec![disabled("alpha")]), secs(1));

        let ended = core.handle(box_built("alpha", result, secs(2)));

        assert_eq!(recorded_builds(&ended).len(), usize::from(recorded));
    }
}

#[test]
fn a_failed_and_a_timed_out_build_are_recorded_and_so_is_the_first_pass_after_each() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));
    let mut at = 0;
    for failure in [BoxResult::Failed, BoxResult::TimedOut] {
        at += 1000;
        let failed = core.handle(box_built_in("alpha", failure, 3, secs(at)));
        assert_eq!(failed[0], box_built_record("alpha", failure, 3));
        rebuild_fires(&mut core, "alpha", at + 900);

        at += 1000;
        let passed = core.handle(box_built_in("alpha", BoxResult::Passed, 4, secs(at)));
        assert_eq!(passed[0], box_built_record("alpha", BoxResult::Passed, 4));
        rebuild_fires(&mut core, "alpha", at + 900);

        at += 1000;
        let routine = core.handle(box_built("alpha", BoxResult::Passed, secs(at)));
        assert_eq!(recorded_builds(&routine), Vec::<&Action>::new());
        rebuild_fires(&mut core, "alpha", at + 900);
    }
}

#[test]
fn a_recorded_build_comes_before_the_hold_records_of_the_same_build() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));
    let failed = core.handle(box_built("alpha", BoxResult::Failed, secs(1)));
    assert_eq!(failed[0], box_built_record("alpha", BoxResult::Failed, 0));
    rebuild_fires(&mut core, "alpha", 901);

    let passed = core.handle(box_built("alpha", BoxResult::Passed, secs(910)));

    let at = |wanted: &Action| passed.iter().position(|a| a == wanted).unwrap();
    assert_eq!(at(&box_built_record("alpha", BoxResult::Passed, 0)), 0);
    assert!(at(&box_hold_ended("alpha")) > 0);
}

/// A core whose Box is ready and whose routine rebuild has just been asked.
fn rebuilding() -> Core {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));
    core.handle(box_built("alpha", BoxResult::Passed, secs(2)));
    let asked = core.handle(Event::TimerFired {
        timer: Timer::BoxBuild("alpha".to_string()),
        at: secs(902),
    });
    assert_eq!(asked, vec![build_box("alpha")]);
    core
}

#[test]
fn a_routine_rebuild_does_not_hold_the_project_and_children_keep_starting() {
    let mut core = rebuilding();

    let actions = core.handle(reading("alpha", secs(905), 1));

    assert_eq!(starts(&actions), vec![("alpha".to_string(), 0)]);
    assert_eq!(core.status("alpha").unwrap().held, Vec::<String>::new());
}

#[test]
fn a_routine_rebuild_that_fails_holds_the_project_and_writes_its_build_then_one_hold() {
    let mut core = rebuilding();

    let failed = core.handle(box_built("alpha", BoxResult::Failed, secs(910)));

    assert_eq!(
        failed
            .iter()
            .filter(|a| matches!(a, Action::Publish(_)))
            .collect::<Vec<_>>(),
        vec![
            &box_built_record("alpha", BoxResult::Failed, 0),
            &box_held("alpha")
        ]
    );
    assert_eq!(core.status("alpha").unwrap().held, vec![BOX_CAUSE]);
    let blocked = core.handle(reading("alpha", secs(911), 1));
    assert_eq!(starts(&blocked), vec![]);
}

#[test]
fn a_routine_rebuild_that_keeps_failing_writes_no_second_hold_and_a_pass_ends_it() {
    let mut core = rebuilding();
    core.handle(box_built("alpha", BoxResult::Failed, secs(910)));
    core.handle(Event::TimerFired {
        timer: Timer::BoxBuild("alpha".to_string()),
        at: secs(1810),
    });

    let again = core.handle(box_built("alpha", BoxResult::TimedOut, secs(1820)));
    assert_eq!(
        again
            .iter()
            .filter(|a| matches!(a, Action::Publish(_)))
            .collect::<Vec<_>>(),
        vec![&box_built_record("alpha", BoxResult::TimedOut, 0)]
    );

    core.handle(Event::TimerFired {
        timer: Timer::BoxBuild("alpha".to_string()),
        at: secs(2720),
    });
    let passed = core.handle(box_built("alpha", BoxResult::Passed, secs(2730)));
    assert!(passed.contains(&box_hold_ended("alpha")));
    assert_eq!(core.status("alpha").unwrap().held, Vec::<String>::new());
}

#[test]
fn a_routine_check_that_falls_due_during_a_build_asks_for_no_second_build() {
    let mut core = rebuilding();

    let early = core.handle(Event::TimerFired {
        timer: Timer::BoxBuild("alpha".to_string()),
        at: secs(1810),
    });
    assert_eq!(early, vec![]);

    core.handle(box_built("alpha", BoxResult::Passed, secs(1900)));
    assert_eq!(
        core.status("alpha").unwrap().next_box_build,
        Some(secs(2800))
    );
}

#[test]
fn a_routine_rebuild_that_ends_for_a_disabled_project_sets_no_next_check() {
    let mut core = rebuilding();
    reconfigured(&mut core, config(2, vec![disabled("alpha")]), secs(905));

    let actions = core.handle(box_built("alpha", BoxResult::Passed, secs(910)));

    assert_eq!(actions, vec![]);
}

#[test]
fn failed_builds_count_toward_no_failure_streak_backoff_or_probe_interval() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));
    let before = core.status("alpha").unwrap();

    for n in 1..=4 {
        let at = secs(n * 1000);
        core.handle(box_built("alpha", BoxResult::Failed, at));
        core.handle(Event::TimerFired {
            timer: Timer::BoxBuild("alpha".to_string()),
            at: at + secs(900),
        });
    }

    let after = core.status("alpha").unwrap();
    assert_eq!(after.failures, 0);
    assert!(!after.backing_off);
    assert_eq!(after.probe_interval, before.probe_interval);
}

#[test]
fn only_as_many_builds_run_as_allowed_and_the_next_goes_to_the_first_project_configured() {
    let (mut core, actions) = unbuilt(
        config(2, vec![project("zeta"), project("alpha"), project("mid")]),
        secs(0),
    );
    let asked = |actions: &[Action]| -> Vec<Action> {
        actions
            .iter()
            .filter(|a| matches!(a, Action::BuildBox { .. }))
            .cloned()
            .collect()
    };
    assert_eq!(asked(&actions), vec![build_box("zeta")]);

    let after_first = core.handle(box_built("zeta", BoxResult::Passed, secs(5)));
    assert_eq!(asked(&after_first), vec![build_box("alpha")]);

    let after_second = core.handle(box_built("alpha", BoxResult::Failed, secs(6)));
    assert_eq!(asked(&after_second), vec![build_box("mid")]);
}

#[test]
fn a_build_that_falls_due_while_another_runs_waits_overdue_and_is_asked_when_it_ends() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha"), project("beta")]), secs(0));
    let waiting = core.status("beta").unwrap();
    assert_eq!(waiting.next_box_build, Some(secs(0)));
    core.handle(box_built("alpha", BoxResult::Failed, secs(2)));

    let early = core.handle(Event::TimerFired {
        timer: Timer::BoxBuild("alpha".to_string()),
        at: secs(902),
    });
    assert_eq!(early, vec![]);
    assert_eq!(
        core.status("alpha").unwrap().next_box_build,
        Some(secs(902))
    );

    let ended = core.handle(box_built("beta", BoxResult::Passed, secs(950)));
    assert!(ended.contains(&build_box("alpha")));
    assert_eq!(core.status("alpha").unwrap().next_box_build, None);
}

#[test]
fn a_build_is_asked_while_a_child_holds_the_turn_and_takes_no_slot() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let started = core.handle(reading("alpha", secs(1), 2));
    assert_eq!(starts(&started), vec![("alpha".to_string(), 0)]);

    let actions = reconfigured(
        &mut core,
        config(1, vec![project("alpha"), project("beta")]),
        secs(2),
    );
    assert!(actions.contains(&build_box("beta")));

    let released = core.handle(box_built("beta", BoxResult::Passed, secs(3)));
    assert_eq!(starts(&released), vec![]);
    assert_eq!(core.status("alpha").unwrap().running, 1);
    assert_eq!(core.status("beta").unwrap().running, 0);
}

#[test]
fn a_build_from_before_a_disable_ends_without_releasing_the_project_enabled_again() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));
    reconfigured(&mut core, config(2, vec![disabled("alpha")]), secs(2));
    let again = reconfigured(&mut core, config(2, vec![project("alpha")]), secs(3));
    assert!(again.iter().all(|a| !is_box_held(a)));
    assert!(!again.contains(&build_box("alpha")));

    let stale = core.handle(box_built("alpha", BoxResult::Passed, secs(4)));
    assert_eq!(stale.iter().filter(|a| is_box_hold_ended(a)).count(), 0);
    assert!(stale.contains(&build_box("alpha")));
    assert_eq!(core.status("alpha").unwrap().held, vec![BOX_CAUSE]);

    let fresh = core.handle(box_built("alpha", BoxResult::Passed, secs(5)));
    assert!(fresh.contains(&box_hold_ended("alpha")));
    assert_eq!(core.status("alpha").unwrap().held, Vec::<String>::new());
}

#[test]
fn a_project_enabled_again_while_its_old_build_runs_has_no_next_build_until_it_ends() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));
    reconfigured(&mut core, config(2, vec![disabled("alpha")]), secs(1));
    reconfigured(&mut core, config(2, vec![project("alpha")]), secs(2));
    assert_eq!(core.status("alpha").unwrap().next_box_build, None);

    let stale = core.handle(box_built("alpha", BoxResult::Passed, secs(3)));
    assert!(stale.contains(&build_box("alpha")));
}

#[test]
fn a_project_disabled_in_the_configuration_gets_no_build_at_start() {
    let (_core, actions) = unbuilt(config(2, vec![disabled("alpha"), project("beta")]), secs(0));

    let asked: Vec<&Action> = actions
        .iter()
        .filter(|a| matches!(a, Action::BuildBox { .. }))
        .collect();
    assert_eq!(asked, vec![&build_box("beta")]);
}

#[test]
fn a_project_disabled_while_its_build_waits_is_never_asked_and_records_nothing() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha"), project("beta")]), secs(0));

    let disabling = reconfigured(
        &mut core,
        config(2, vec![project("alpha"), disabled("beta")]),
        secs(1),
    );
    assert!(
        disabling
            .iter()
            .all(|a| !matches!(a, Action::Publish(_) | Action::BuildBox { .. }))
    );

    let ended = core.handle(box_built("alpha", BoxResult::Failed, secs(2)));
    assert!(!ended.contains(&build_box("beta")));
    let timer = core.handle(Event::TimerFired {
        timer: Timer::BoxBuild("beta".to_string()),
        at: secs(902),
    });
    assert!(!timer.contains(&build_box("beta")));
    assert_eq!(core.status("beta"), None);
}

#[test]
fn a_project_disabled_and_enabled_again_while_held_records_one_hold() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha"), project("beta")]), secs(0));
    reconfigured(
        &mut core,
        config(2, vec![project("alpha"), disabled("beta")]),
        secs(1),
    );

    let again = reconfigured(
        &mut core,
        config(2, vec![project("alpha"), project("beta")]),
        secs(2),
    );
    assert!(again.iter().all(|a| !is_box_held(a)));

    let ended = core.handle(box_built("alpha", BoxResult::Passed, secs(3)));
    assert!(ended.contains(&build_box("beta")));
    let released = core.handle(box_built("beta", BoxResult::Passed, secs(4)));
    assert_eq!(
        released,
        vec![
            box_built_record("beta", BoxResult::Passed, 0),
            Action::SetTimer {
                timer: Timer::BoxBuild("beta".to_string()),
                at: secs(904)
            },
            box_hold_ended("beta")
        ]
    );
}

#[test]
fn a_build_still_running_for_a_disabled_project_keeps_its_place_until_it_ends() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha"), project("beta")]), secs(0));

    let disabling = reconfigured(
        &mut core,
        config(2, vec![disabled("alpha"), project("beta")]),
        secs(1),
    );
    assert!(!disabling.contains(&build_box("beta")));

    let ended = core.handle(box_built("alpha", BoxResult::Passed, secs(2)));
    assert_eq!(ended, vec![build_box("beta")]);
}

#[test]
fn no_build_is_asked_once_starting_has_stopped() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));
    core.handle(box_built("alpha", BoxResult::Failed, secs(1)));
    core.handle(Event::StopStarting { at: secs(2) });

    let actions = core.handle(Event::TimerFired {
        timer: Timer::BoxBuild("alpha".to_string()),
        at: secs(901),
    });

    assert!(!actions.contains(&build_box("alpha")));
}

fn asked_builds(actions: &[Action]) -> Vec<Action> {
    actions
        .iter()
        .filter(|a| matches!(a, Action::BuildBox { .. }))
        .cloned()
        .collect()
}

#[test]
fn with_one_build_at_a_time_a_box_not_ready_goes_before_a_failed_build_before_a_routine_rebuild() {
    let all_at_once = Config {
        box_builds: 3,
        ..config(
            3,
            vec![project("rebuild"), project("failed"), project("blocker")],
        )
    };
    let (mut core, _) = unbuilt(all_at_once, secs(0));
    core.handle(box_built("rebuild", BoxResult::Passed, secs(1)));
    core.handle(box_built("failed", BoxResult::Failed, secs(2)));
    pass_checks(
        &mut core,
        Event::Configured {
            config: config(
                3,
                vec![
                    project("rebuild"),
                    project("failed"),
                    project("fresh"),
                    project("blocker"),
                ],
            ),
            at: secs(3),
        },
    );
    core.handle(Event::TimerFired {
        timer: Timer::BoxBuild("rebuild".to_string()),
        at: secs(901),
    });
    core.handle(Event::TimerFired {
        timer: Timer::BoxBuild("failed".to_string()),
        at: secs(902),
    });

    let first = core.handle(box_built("blocker", BoxResult::Passed, secs(1000)));
    let second = core.handle(box_built("fresh", BoxResult::Passed, secs(1001)));
    let third = core.handle(box_built("failed", BoxResult::Failed, secs(1002)));

    assert_eq!(asked_builds(&first), vec![build_box("fresh")]);
    assert_eq!(asked_builds(&second), vec![build_box("failed")]);
    assert_eq!(asked_builds(&third), vec![build_box("rebuild")]);
}

#[test]
fn within_a_group_a_project_with_demand_is_built_before_one_without_and_the_rest_keep_configuration_order()
 {
    let names = ["alpha", "beta", "gamma", "delta", "blocker"];
    let all_at_once = Config {
        box_builds: 5,
        ..config(3, names.iter().map(|n| project(n)).collect())
    };
    let (mut core, _) = unbuilt(all_at_once, secs(0));
    for name in &names[..4] {
        core.handle(box_built(name, BoxResult::Passed, secs(1)));
    }
    core.handle(reading("gamma", secs(2), 1));
    core.handle(reading("delta", secs(2), 1));
    reconfigured(
        &mut core,
        config(3, names.iter().map(|n| project(n)).collect()),
        secs(3),
    );
    for name in &names[..4] {
        core.handle(Event::TimerFired {
            timer: Timer::BoxBuild(name.to_string()),
            at: secs(901),
        });
    }

    let first = core.handle(box_built("blocker", BoxResult::Passed, secs(1000)));
    let second = core.handle(box_built("gamma", BoxResult::Passed, secs(1001)));
    let third = core.handle(box_built("delta", BoxResult::Passed, secs(1002)));
    let fourth = core.handle(box_built("alpha", BoxResult::Passed, secs(1003)));

    assert_eq!(asked_builds(&first), vec![build_box("gamma")]);
    assert_eq!(asked_builds(&second), vec![build_box("delta")]);
    assert_eq!(asked_builds(&third), vec![build_box("alpha")]);
    assert_eq!(asked_builds(&fourth), vec![build_box("beta")]);
}

#[test]
fn within_the_box_not_ready_group_a_project_with_demand_is_built_first() {
    let (mut core, _) = unbuilt(config(3, vec![project("blocker")]), secs(0));
    let names = ["blocker", "alpha", "beta", "gamma", "delta"];
    reconfigured(
        &mut core,
        config(3, names.iter().map(|n| project(n)).collect()),
        secs(1),
    );
    core.handle(reading("gamma", secs(2), 1));
    core.handle(reading("delta", secs(2), 1));

    let first = core.handle(box_built("blocker", BoxResult::Passed, secs(10)));
    let second = core.handle(box_built("gamma", BoxResult::Passed, secs(11)));
    let third = core.handle(box_built("delta", BoxResult::Passed, secs(12)));
    let fourth = core.handle(box_built("alpha", BoxResult::Passed, secs(13)));

    assert_eq!(asked_builds(&first), vec![build_box("gamma")]);
    assert_eq!(asked_builds(&second), vec![build_box("delta")]);
    assert_eq!(asked_builds(&third), vec![build_box("alpha")]);
    assert_eq!(asked_builds(&fourth), vec![build_box("beta")]);
}

#[test]
fn within_the_failed_group_a_project_with_demand_is_built_first() {
    let names = ["alpha", "beta", "gamma", "delta", "blocker"];
    let all_at_once = Config {
        box_builds: 5,
        ..config(3, names.iter().map(|n| project(n)).collect())
    };
    let (mut core, _) = unbuilt(all_at_once, secs(0));
    for name in &names[..4] {
        core.handle(box_built(name, BoxResult::Failed, secs(1)));
    }
    core.handle(reading("gamma", secs(2), 1));
    core.handle(reading("delta", secs(2), 1));
    reconfigured(
        &mut core,
        config(3, names.iter().map(|n| project(n)).collect()),
        secs(3),
    );

    let first = core.handle(box_built("blocker", BoxResult::Passed, secs(1000)));
    let second = core.handle(box_built("gamma", BoxResult::Failed, secs(1001)));
    let third = core.handle(box_built("delta", BoxResult::Failed, secs(1002)));
    let fourth = core.handle(box_built("alpha", BoxResult::Failed, secs(1003)));

    assert_eq!(asked_builds(&first), vec![build_box("gamma")]);
    assert_eq!(asked_builds(&second), vec![build_box("delta")]);
    assert_eq!(asked_builds(&third), vec![build_box("alpha")]);
    assert_eq!(asked_builds(&fourth), vec![build_box("beta")]);
}

#[test]
fn a_project_whose_rebuild_is_running_is_asked_for_no_second_build_while_a_place_is_free() {
    let two_places = Config {
        box_builds: 2,
        ..config(2, vec![project("alpha"), project("beta")])
    };
    let (mut core, _) = unbuilt(two_places, secs(0));
    core.handle(box_built("alpha", BoxResult::Passed, secs(1)));
    let rebuild = core.handle(Event::TimerFired {
        timer: Timer::BoxBuild("alpha".to_string()),
        at: secs(901),
    });
    assert_eq!(rebuild, vec![build_box("alpha")]);

    let other_ended = core.handle(box_built("beta", BoxResult::Passed, secs(905)));
    assert_eq!(asked_builds(&other_ended), vec![]);
    let again = core.handle(Event::TimerFired {
        timer: Timer::BoxBuild("alpha".to_string()),
        at: secs(906),
    });
    assert_eq!(again, vec![]);
}

#[test]
fn a_child_ending_with_its_box_absent_holds_its_project_and_its_build_goes_before_every_waiting_build()
 {
    let (mut core, _) = core_at(
        config(3, vec![project("blocker"), project("alpha")]),
        secs(0),
    );
    let child = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(reading("blocker", secs(1), 1));
    core.handle(Event::TimerFired {
        timer: Timer::BoxBuild("blocker".to_string()),
        at: secs(901),
    });
    pass_checks(
        &mut core,
        Event::Configured {
            config: config(
                3,
                vec![project("fresh"), project("alpha"), project("blocker")],
            ),
            at: secs(902),
        },
    );
    core.handle(reading("fresh", secs(902), 1));

    let absent = core.handle(Event::ChildBoxAbsent {
        child,
        at: secs(903),
    });
    core.handle(Event::ChildEnded {
        child,
        at: secs(903),
    });
    let freed = core.handle(box_built("blocker", BoxResult::Passed, secs(904)));

    assert!(absent.contains(&box_held("alpha")));
    assert_eq!(asked_builds(&freed), vec![build_box("alpha")]);
    assert_eq!(core.status("alpha").unwrap().held, vec![BOX_CAUSE]);
}

#[test]
fn a_child_ending_with_its_box_absent_releases_the_starting_turn_to_another_project() {
    let (mut core, _) = core_at(config(2, vec![project("alpha"), project("beta")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    let waiting = core.handle(reading("beta", secs(1), 1));
    assert_eq!(starts(&waiting), vec![]);

    core.handle(Event::ChildBoxAbsent {
        child: first,
        at: secs(2),
    });
    let ended = core.handle(Event::ChildEnded {
        child: first,
        at: secs(2),
    });

    assert_eq!(starts(&ended), vec![("beta".to_string(), 0)]);
    assert_eq!(core.status("alpha").unwrap().held, vec![BOX_CAUSE]);
}

#[test]
fn a_project_whose_child_found_no_box_starts_nothing_until_a_build_passes_and_then_acts_on_its_demand()
 {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));
    core.handle(box_built("alpha", BoxResult::Passed, secs(1)));
    let child = started(&core.handle(reading("alpha", secs(2), 2)))[0];
    core.handle(Event::ChildBoxAbsent { child, at: secs(3) });
    let ended = core.handle(Event::ChildEnded { child, at: secs(3) });
    let more = core.handle(reading("alpha", secs(4), 2));

    let passed = core.handle(box_built("alpha", BoxResult::Passed, secs(5)));

    assert_eq!(starts(&ended), vec![]);
    assert_eq!(starts(&more), vec![]);
    assert_eq!(starts(&passed), vec![("alpha".to_string(), 0)]);
    assert_eq!(core.status("alpha").unwrap().held, Vec::<String>::new());
}

#[test]
fn a_child_ending_box_absent_while_its_projects_build_runs_asks_for_no_second_build() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));
    core.handle(box_built("alpha", BoxResult::Passed, secs(1)));
    let child = started(&core.handle(reading("alpha", secs(2), 2)))[0];
    let rebuild = core.handle(Event::TimerFired {
        timer: Timer::BoxBuild("alpha".to_string()),
        at: secs(901),
    });
    assert_eq!(asked_builds(&rebuild), vec![build_box("alpha")]);

    let absent = core.handle(Event::ChildBoxAbsent {
        child,
        at: secs(902),
    });
    let ended = core.handle(Event::ChildEnded {
        child,
        at: secs(902),
    });
    let passed = core.handle(box_built("alpha", BoxResult::Passed, secs(903)));
    let later = core.handle(Event::TimerFired {
        timer: Timer::BoxBuild("alpha".to_string()),
        at: secs(903 + 900),
    });

    assert_eq!(asked_builds(&absent), vec![]);
    assert_eq!(asked_builds(&ended), vec![]);
    assert_eq!(asked_builds(&passed), vec![]);
    assert_eq!(starts(&passed), vec![("alpha".to_string(), 0)]);
    assert_eq!(asked_builds(&later), vec![build_box("alpha")]);
    assert_eq!(core.status("alpha").unwrap().held, Vec::<String>::new());
}

#[test]
fn a_box_absent_end_during_a_stale_build_keeps_its_place_at_the_front_of_the_queue() {
    let (mut core, _) = unbuilt(config(1, vec![project("alpha")]), secs(0));
    core.handle(box_built("alpha", BoxResult::Passed, secs(1)));
    let child = started(&core.handle(reading("alpha", secs(2), 2)))[0];
    let rebuild = core.handle(Event::TimerFired {
        timer: Timer::BoxBuild("alpha".to_string()),
        at: secs(901),
    });
    assert_eq!(asked_builds(&rebuild), vec![build_box("alpha")]);
    reconfigured(&mut core, config(1, vec![]), secs(902));
    reconfigured(
        &mut core,
        config(1, vec![project("gamma"), project("beta"), project("alpha")]),
        secs(903),
    );
    core.handle(Event::ChildBoxAbsent {
        child,
        at: secs(904),
    });
    core.handle(Event::ChildEnded {
        child,
        at: secs(904),
    });

    let freed = core.handle(box_built("alpha", BoxResult::Passed, secs(905)));

    assert_eq!(asked_builds(&freed), vec![build_box("alpha")]);
}

#[test]
fn a_box_absent_projects_failed_build_ends_its_place_at_the_front_of_the_queue() {
    let (mut core, _) = unbuilt(config(3, vec![project("alpha")]), secs(0));
    core.handle(box_built("alpha", BoxResult::Passed, secs(1)));
    let child = started(&core.handle(reading("alpha", secs(2), 2)))[0];
    let absent = core.handle(Event::ChildBoxAbsent { child, at: secs(3) });
    core.handle(Event::ChildEnded { child, at: secs(3) });
    assert_eq!(asked_builds(&absent), vec![build_box("alpha")]);
    core.handle(box_built("alpha", BoxResult::Failed, secs(4)));
    pass_checks(
        &mut core,
        Event::Configured {
            config: config(
                3,
                vec![project("alpha"), project("blocker"), project("fresh")],
            ),
            at: secs(5),
        },
    );
    core.handle(Event::TimerFired {
        timer: Timer::BoxBuild("alpha".to_string()),
        at: secs(904),
    });

    let freed = core.handle(box_built("blocker", BoxResult::Passed, secs(1000)));

    assert_eq!(asked_builds(&freed), vec![build_box("fresh")]);
}

#[test]
fn a_box_absent_project_disabled_and_enabled_again_waits_its_turn_in_the_queue() {
    let (mut core, _) = unbuilt(config(3, vec![project("alpha")]), secs(0));
    core.handle(box_built("alpha", BoxResult::Passed, secs(1)));
    let child = started(&core.handle(reading("alpha", secs(2), 2)))[0];
    let busy = reconfigured(
        &mut core,
        config(3, vec![project("alpha"), project("blocker")]),
        secs(3),
    );
    assert_eq!(asked_builds(&busy), vec![build_box("blocker")]);
    let absent = core.handle(Event::ChildBoxAbsent { child, at: secs(4) });
    core.handle(Event::ChildEnded { child, at: secs(4) });
    assert_eq!(asked_builds(&absent), vec![]);
    reconfigured(&mut core, config(3, vec![project("blocker")]), secs(5));
    pass_checks(
        &mut core,
        Event::Configured {
            config: config(
                3,
                vec![project("fresh"), project("alpha"), project("blocker")],
            ),
            at: secs(6),
        },
    );

    let freed = core.handle(box_built("blocker", BoxResult::Passed, secs(7)));

    assert_eq!(asked_builds(&freed), vec![build_box("fresh")]);
}

fn check_runtime(project: &str) -> Action {
    Action::CheckRuntime {
        project: project.to_string(),
    }
}

fn runtime_timer(project: &str, at: Duration) -> Action {
    Action::SetTimer {
        timer: Timer::RuntimeCheck(project.to_string()),
        at,
    }
}

#[test]
fn an_enabled_project_is_asked_for_a_runtime_check_each_check_interval() {
    let (mut core, start) = unbuilt(config(2, vec![project("alpha")]), secs(5));
    assert!(start.contains(&runtime_timer("alpha", secs(905))));

    let first = core.handle(Event::TimerFired {
        timer: Timer::RuntimeCheck("alpha".to_string()),
        at: secs(905),
    });
    core.handle(runtime_checked(
        "alpha",
        RuntimeCheckResult::Passed,
        secs(906),
    ));
    let second = core.handle(Event::TimerFired {
        timer: Timer::RuntimeCheck("alpha".to_string()),
        at: secs(1805),
    });

    assert_eq!(
        first,
        vec![check_runtime("alpha"), runtime_timer("alpha", secs(1805))]
    );
    assert_eq!(
        second,
        vec![check_runtime("alpha"), runtime_timer("alpha", secs(2705))]
    );
}

#[test]
fn a_disabled_project_is_never_asked_for_a_runtime_check() {
    let (mut core, start) = unbuilt(config(2, vec![project("alpha"), disabled("beta")]), secs(0));

    assert!(!start.iter().any(|a| matches!(
        a,
        Action::SetTimer { timer: Timer::RuntimeCheck(name), .. } if name == "beta"
    )));

    let actions = core.handle(Event::TimerFired {
        timer: Timer::RuntimeCheck("beta".to_string()),
        at: secs(900),
    });

    assert_eq!(actions, vec![]);
}

#[test]
fn an_early_runtime_timer_asks_nothing() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));

    let actions = core.handle(Event::TimerFired {
        timer: Timer::RuntimeCheck("alpha".to_string()),
        at: secs(899),
    });

    assert_eq!(actions, vec![]);
}

#[test]
fn no_runtime_check_is_asked_once_starting_has_stopped() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));
    core.handle(Event::StopStarting { at: secs(2) });

    let actions = core.handle(Event::TimerFired {
        timer: Timer::RuntimeCheck("alpha".to_string()),
        at: secs(900),
    });

    assert_eq!(actions, vec![]);
}

// Production never sends `Event::Configured` after startup, so the core
// holds this rule itself.
#[test]
fn enabling_a_project_while_starting_is_stopped_asks_no_runtime_check() {
    let (mut core, _) = unbuilt(config(2, vec![disabled("alpha")]), secs(0));
    core.handle(Event::StopStarting { at: secs(2) });

    let actions = core.handle(Event::Configured {
        config: config(2, vec![project("alpha")]),
        at: secs(3),
    });

    assert!(!actions.contains(&check_runtime("alpha")));
}

#[test]
fn a_project_enabled_while_starting_is_stopped_is_checked_when_starting_resumes() {
    let (mut core, _) = unbuilt(config(2, vec![project("beta"), disabled("alpha")]), secs(0));
    core.handle(Event::StopStarting { at: secs(2) });
    core.handle(Event::Configured {
        config: config(2, vec![project("beta"), project("alpha")]),
        at: secs(3),
    });

    let actions = core.handle(Event::ResumeStarting { at: secs(4) });

    let asked = actions
        .iter()
        .filter(|action| **action == check_runtime("alpha"))
        .count();
    assert_eq!(asked, 1);
    assert!(!actions.contains(&check_runtime("beta")));
}

#[test]
fn the_check_after_a_resume_check_falls_one_check_interval_later() {
    let (mut core, _) = unbuilt(config(2, vec![disabled("alpha")]), secs(0));
    core.handle(Event::StopStarting { at: secs(2) });
    core.handle(Event::Configured {
        config: config(2, vec![project("alpha")]),
        at: secs(3),
    });

    let resumed = core.handle(Event::ResumeStarting { at: secs(890) });
    let early = core.handle(fired(Timer::RuntimeCheck("alpha".into()), secs(903)));

    assert!(resumed.contains(&check_runtime("alpha")));
    assert!(resumed.contains(&runtime_timer("alpha", secs(1790))));
    assert_eq!(early, vec![]);
}

#[test]
fn an_asleep_project_enabled_while_starting_is_stopped_is_checked_when_it_wakes_not_at_resume() {
    let (mut core, _) = core_at(daytime_host(2, vec![disabled("alpha")]), secs(0));
    core.handle(Event::StopStarting { at: secs(2) });
    core.handle(Event::Configured {
        config: daytime_host(2, vec![project("alpha")]),
        at: secs(3),
    });

    let resumed = core.handle(Event::ResumeStarting { at: secs(4) });
    let woken = core.handle(fired(window("alpha"), hours(9)));

    assert!(!resumed.contains(&check_runtime("alpha")));
    assert!(woken.contains(&check_runtime("alpha")));
}

#[test]
fn a_project_whose_check_passed_while_starting_was_stopped_is_not_asked_again_at_resume() {
    let (mut core, _) = unchecked(config(2, vec![project("alpha")]), secs(0));
    core.handle(Event::Configured {
        config: config(2, vec![disabled("alpha")]),
        at: secs(1),
    });
    core.handle(Event::StopStarting { at: secs(2) });
    core.handle(Event::Configured {
        config: config(2, vec![project("alpha")]),
        at: secs(3),
    });
    core.handle(runtime_checked(
        "alpha",
        RuntimeCheckResult::Passed,
        secs(4),
    ));

    let actions = core.handle(Event::ResumeStarting { at: secs(5) });

    assert!(!actions.contains(&check_runtime("alpha")));
}

#[test]
fn a_project_enabled_then_disabled_while_starting_is_stopped_is_not_checked_at_resume() {
    let (mut core, _) = unbuilt(config(2, vec![disabled("alpha")]), secs(0));
    core.handle(Event::StopStarting { at: secs(2) });
    core.handle(Event::Configured {
        config: config(2, vec![project("alpha")]),
        at: secs(3),
    });
    core.handle(Event::Configured {
        config: config(2, vec![disabled("alpha")]),
        at: secs(4),
    });

    let actions = core.handle(Event::ResumeStarting { at: secs(5) });

    assert!(!actions.contains(&check_runtime("alpha")));
}

#[test]
fn a_runtime_check_is_asked_for_while_a_child_holds_the_starting_turn_and_takes_no_slot() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));
    core.handle(box_built("alpha", BoxResult::Passed, secs(0)));
    let begun = core.handle(reading("alpha", secs(899), 1));
    assert_eq!(started(&begun).len(), 1);

    let actions = core.handle(Event::TimerFired {
        timer: Timer::RuntimeCheck("alpha".to_string()),
        at: secs(900),
    });

    assert_eq!(
        actions,
        vec![check_runtime("alpha"), runtime_timer("alpha", secs(1800))]
    );
    assert_eq!(core.status("alpha").unwrap().running, 1);
}

#[test]
fn a_removed_project_enabled_again_is_asked_on_one_rhythm() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));
    reconfigured(&mut core, config(2, vec![disabled("alpha")]), secs(100));
    let enabled = reconfigured(&mut core, config(2, vec![project("alpha")]), secs(200));
    assert!(enabled.contains(&runtime_timer("alpha", secs(1100))));

    let old = core.handle(Event::TimerFired {
        timer: Timer::RuntimeCheck("alpha".to_string()),
        at: secs(900),
    });
    let new = core.handle(Event::TimerFired {
        timer: Timer::RuntimeCheck("alpha".to_string()),
        at: secs(1100),
    });

    assert_eq!(old, vec![]);
    assert_eq!(
        new,
        vec![check_runtime("alpha"), runtime_timer("alpha", secs(2000))]
    );
}

fn resume_starting(at: u64) -> Event {
    Event::ResumeStarting { at: secs(at) }
}

#[test]
fn told_to_start_again_the_core_starts_a_child_for_demand_that_waited() {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));
    core.handle(stop_starting(2));
    assert_eq!(started(&core.handle(reading("alpha", secs(3), 2))), vec![]);

    let actions = core.handle(resume_starting(4));

    assert_eq!(starts(&actions), vec![("alpha".to_string(), 0)]);
}

fn probes(actions: &[Action]) -> Vec<String> {
    actions
        .iter()
        .filter_map(|a| match a {
            Action::Probe { project } => Some(project.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn told_to_start_again_the_core_probes_a_project_whose_probe_was_ended_while_stopped() {
    let (mut core, started_at) = core_at(config(2, vec![project("alpha")]), secs(0));
    assert_eq!(probes(&started_at), ["alpha"]);
    core.handle(stop_starting(2));

    let actions = core.handle(resume_starting(4));

    assert_eq!(probes(&actions), ["alpha"]);
}

#[test]
fn told_to_start_again_a_probe_is_spread_as_at_a_start() {
    let (mut core, _) = core_drawing(config(2, vec![project("alpha")]), secs(0), Fixed(u32::MAX));
    core.handle(stop_starting(2));

    let actions = core.handle(resume_starting(4));

    assert_eq!(probes(&actions), Vec::<String>::new());
    assert!(actions.iter().any(|a| matches!(
        a,
        Action::SetTimer { timer: Timer::Probe(p), at } if p == "alpha" && *at > secs(4)
    )));
}

#[test]
fn told_to_start_again_a_sweep_asked_for_before_the_stop_is_asked_for_again() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    assert_eq!(sweeps(&sweep_fires(&mut core, "alpha", 600)), 1);
    core.handle(stop_starting(601));

    let resumed = core.handle(resume_starting(700));
    let due = resumed
        .iter()
        .find_map(|a| match a {
            Action::SetTimer {
                timer: Timer::Sweep(p),
                at,
            } if p == "alpha" => Some(*at),
            _ => None,
        })
        .expect("a sweep timer is set again");

    assert_eq!(
        sweeps(&core.handle(Event::TimerFired {
            timer: Timer::Sweep("alpha".to_string()),
            at: due,
        })),
        1
    );
}

fn timer_set(actions: &[Action], timer: Timer) -> Option<Duration> {
    actions.iter().find_map(|a| match a {
        Action::SetTimer { timer: t, at } if *t == timer => Some(*at),
        _ => None,
    })
}

#[test]
fn told_to_start_again_a_runtime_check_that_fell_due_while_stopped_has_a_timer_again() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(stop_starting(2));

    let late = core.handle(resume_starting(100_000));

    let due = timer_set(&late, Timer::RuntimeCheck("alpha".to_string()))
        .expect("a runtime check timer is set again");
    assert!(due >= secs(100_000));
}

#[test]
fn told_to_start_again_a_box_build_still_to_fall_due_has_a_timer_again() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(stop_starting(2));

    let actions = core.handle(resume_starting(4));

    assert_eq!(
        timer_set(&actions, Timer::BoxBuild("alpha".to_string())),
        Some(secs(900))
    );
}

#[test]
fn told_to_start_again_a_retry_wait_still_running_has_a_timer_again() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 5)))[0];
    core.handle(Event::ChildEndReported {
        child: first,
        end: end_as(Ending::Failed),
        at: secs(10),
    });
    core.handle(Event::ChildEnded {
        child: first,
        at: secs(10),
    });
    core.handle(stop_starting(11));

    let actions = core.handle(resume_starting(20));

    assert_eq!(
        timer_set(&actions, Timer::Retry("alpha".to_string())),
        Some(secs(70))
    );
    assert_eq!(started(&actions), vec![]);
}

#[test]
fn told_to_start_again_a_trial_wait_still_running_has_a_timer_again() {
    let (mut core, _) = core_at(short_gap_config(2, vec![project("alpha")]), secs(0));
    let runner = started(&core.handle(reading("alpha", secs(1), 10)))[0];
    let first_failing = started(&core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: runner,
        at: secs(2),
    }))[0];
    ending_each(&mut core, first_failing, &[Ending::Failed; 3]);
    core.handle(stop_starting(40));

    let actions = core.handle(resume_starting(50));

    assert_eq!(
        timer_set(&actions, Timer::Trial("alpha".to_string())),
        Some(secs(330))
    );
}

#[test]
fn told_to_start_again_without_having_stopped_the_core_does_nothing() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    assert_eq!(core.handle(resume_starting(4)), vec![]);
}

fn on_scope(scope: &str, project: ProjectConfig) -> ProjectConfig {
    ProjectConfig {
        scope: scope.to_string(),
        ..project
    }
}

fn live_group(issues: &[&str]) -> InProgress {
    InProgress {
        live: issues.iter().map(|i| i.to_string()).collect(),
        ..InProgress::default()
    }
}

fn same_scope_pair() -> Config {
    config(
        2,
        vec![
            on_scope("acme/app", project("alpha")),
            on_scope("acme/app", project("beta")),
        ],
    )
}

#[test]
fn a_sibling_on_the_same_scope_tracing_an_issue_live_means_no_foreign_claim_on_it() {
    let (mut core, _) = core_at(same_scope_pair(), secs(0));
    core.handle(reading_with(
        "beta",
        secs(1),
        0,
        vec![(Kind::Work, live_group(&["7"]))],
    ));

    let actions = core.handle(reading_with(
        "alpha",
        secs(2),
        1,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    assert_eq!(started(&actions).len(), 1);
    let status = core.status("alpha").unwrap();
    assert_eq!(status.held, Vec::<String>::new());
    assert_eq!(status.foreign_claims, vec![]);
}

#[test]
fn a_sibling_whose_scope_differs_only_in_letter_case_means_no_foreign_claim_on_it() {
    let config = config(
        2,
        vec![
            on_scope("Acme/App", project("alpha")),
            on_scope("acme/app", project("beta")),
        ],
    );
    let (mut core, _) = core_at(config, secs(0));
    core.handle(reading_with(
        "beta",
        secs(1),
        0,
        vec![(Kind::Work, live_group(&["7"]))],
    ));

    let actions = core.handle(reading_with(
        "alpha",
        secs(2),
        1,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    assert_eq!(started(&actions).len(), 1);
    let status = core.status("alpha").unwrap();
    assert_eq!(status.held, Vec::<String>::new());
    assert_eq!(status.foreign_claims, vec![]);
}

#[test]
fn a_handed_sibling_child_that_claimed_an_issue_means_no_foreign_claim_on_it() {
    let (mut core, _) = core_handed(
        same_scope_pair(),
        secs(0),
        vec![Handed {
            issue: Some("7".to_string()),
            ..handed(0, "beta", Kind::Work, 0, true)
        }],
    );

    let actions = core.handle(reading_with(
        "alpha",
        secs(2),
        1,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    assert_eq!(started(&actions).len(), 1);
    let status = core.status("alpha").unwrap();
    assert_eq!(status.held, Vec::<String>::new());
    assert_eq!(status.foreign_claims, vec![]);
}

#[test]
fn a_sibling_on_the_same_scope_tracing_an_issue_stranded_means_no_foreign_claim_on_it() {
    let (mut core, _) = core_at(same_scope_pair(), secs(0));
    core.handle(reading_with(
        "beta",
        secs(1),
        0,
        vec![(Kind::Work, stranded_group(&["7"]))],
    ));

    let actions = core.handle(reading_with(
        "alpha",
        secs(2),
        1,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    assert_eq!(started(&actions).len(), 1);
    assert_eq!(core.status("alpha").unwrap().foreign_claims, vec![]);
}

#[test]
fn projects_on_different_scopes_hold_each_other_for_the_issues_they_trace() {
    let (mut core, _) = core_at(
        config(
            2,
            vec![
                on_scope("acme/app", project("alpha")),
                on_scope("acme/site", project("beta")),
            ],
        ),
        secs(0),
    );
    core.handle(reading_with(
        "beta",
        secs(1),
        0,
        vec![(Kind::Work, live_group(&["7"]))],
    ));

    let actions = core.handle(reading_with(
        "alpha",
        secs(2),
        1,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    assert_eq!(
        written(&actions),
        vec![publish(foreign_held(
            "alpha",
            &[("work", "7")],
            "not-katabatic",
            None
        ))],
    );
    assert_eq!(
        core.status("alpha").unwrap().foreign_claims,
        vec![claim("7", Kind::Work)]
    );
}

fn on_tracker(tracker: &str, project: ProjectConfig) -> ProjectConfig {
    ProjectConfig {
        tracker: tracker.to_string(),
        ..project
    }
}

#[test]
fn projects_on_one_scope_of_different_trackers_hold_each_other_for_the_issues_they_trace() {
    let (mut core, _) = core_at(
        config(
            2,
            vec![
                on_tracker("github", on_scope("acme/app", project("alpha"))),
                on_tracker("jira", on_scope("acme/app", project("beta"))),
            ],
        ),
        secs(0),
    );
    core.handle(reading_with(
        "beta",
        secs(1),
        0,
        vec![(Kind::Work, live_group(&["7"]))],
    ));

    let actions = core.handle(reading_with(
        "alpha",
        secs(2),
        1,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    assert_eq!(
        written(&actions),
        vec![publish(foreign_held(
            "alpha",
            &[("work", "7")],
            "not-katabatic",
            None
        ))],
    );
    assert_eq!(
        core.status("alpha").unwrap().foreign_claims,
        vec![claim("7", Kind::Work)]
    );
}
#[test]
fn a_disabled_sibling_no_longer_subtracts_what_it_traced() {
    let (mut core, _) = core_at(same_scope_pair(), secs(0));
    core.handle(reading_with(
        "beta",
        secs(1),
        0,
        vec![(Kind::Work, live_group(&["7"]))],
    ));
    core.handle(Event::Configured {
        config: config(
            2,
            vec![
                on_scope("acme/app", project("alpha")),
                ProjectConfig {
                    enabled: false,
                    ..on_scope("acme/app", project("beta"))
                },
            ],
        ),
        at: secs(2),
    });

    core.handle(reading_with(
        "alpha",
        secs(3),
        1,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    assert_eq!(
        core.status("alpha").unwrap().foreign_claims,
        vec![claim("7", Kind::Work)]
    );
}

#[test]
fn a_sibling_on_the_same_scope_whose_running_child_claimed_an_issue_means_no_foreign_claim_on_it() {
    let (mut core, _) = core_at(same_scope_pair(), secs(0));
    let child = started(&core.handle(reading("beta", secs(1), 1)))[0];
    core.handle(Event::ChildClaimed {
        child,
        at: secs(2),
        subject: Subject::Issue("7".into()),
    });

    let actions = core.handle(reading_with(
        "alpha",
        secs(3),
        1,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    assert_eq!(started(&actions).len(), 1);
    let status = core.status("alpha").unwrap();
    assert_eq!(status.held, Vec::<String>::new());
    assert_eq!(status.foreign_claims, vec![]);
}

#[test]
fn a_sibling_whose_child_claimed_an_issue_and_ended_no_longer_subtracts_it() {
    let (mut core, _) = core_at(same_scope_pair(), secs(0));
    let child = started(&core.handle(reading("beta", secs(1), 1)))[0];
    core.handle(Event::ChildClaimed {
        child,
        at: secs(2),
        subject: Subject::Issue("7".into()),
    });
    core.handle(Event::ChildEnded { child, at: secs(3) });

    let actions = core.handle(reading_with(
        "alpha",
        secs(4),
        1,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    assert_eq!(started(&actions), vec![]);
    let status = core.status("alpha").unwrap();
    assert_eq!(status.held, vec!["foreign-claim".to_string()]);
    assert_eq!(status.foreign_claims, vec![claim("7", Kind::Work)]);
}

#[test]
fn a_child_of_a_sibling_on_another_scope_that_claimed_an_issue_does_not_subtract_it() {
    let (mut core, _) = core_at(
        config(
            2,
            vec![
                on_scope("acme/app", project("alpha")),
                on_scope("acme/site", project("beta")),
            ],
        ),
        secs(0),
    );
    let child = started(&core.handle(reading("beta", secs(1), 1)))[0];
    core.handle(Event::ChildClaimed {
        child,
        at: secs(2),
        subject: Subject::Issue("7".into()),
    });

    core.handle(reading_with(
        "alpha",
        secs(3),
        1,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    assert_eq!(
        core.status("alpha").unwrap().foreign_claims,
        vec![claim("7", Kind::Work)]
    );
}

fn claims_matched(actions: &[Action]) -> Vec<Record> {
    records(actions)
        .into_iter()
        .filter(|r| matches!(r, Record::ClaimsMatched { .. }))
        .collect()
}

fn matched(issue: &str, sibling: &str) -> Matched {
    Matched {
        issue: issue.into(),
        sibling: sibling.into(),
    }
}

#[test]
fn an_issue_in_one_projects_lists_that_a_sibling_traces_is_matched_without_a_hold() {
    let (mut core, _) = core_at(same_scope_pair(), secs(0));
    core.handle(reading_with(
        "beta",
        secs(1),
        0,
        vec![(Kind::Work, live_group(&["7"]))],
    ));

    let actions = core.handle(reading_with(
        "alpha",
        secs(2),
        0,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    assert_eq!(
        claims_matched(&actions),
        vec![Record::ClaimsMatched {
            project: "alpha".into(),
            matched: vec![matched("7", "beta")],
        }]
    );
    assert_eq!(core.status("alpha").unwrap().held, Vec::<String>::new());
}

#[test]
fn a_match_that_stays_is_not_written_again_by_either_project() {
    let (mut core, _) = core_at(same_scope_pair(), secs(0));
    core.handle(reading_with(
        "beta",
        secs(1),
        0,
        vec![(Kind::Work, live_group(&["7"]))],
    ));
    core.handle(reading_with(
        "alpha",
        secs(2),
        0,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    let alpha_again = core.handle(reading_with(
        "alpha",
        secs(3),
        0,
        vec![(Kind::Work, untraced(&["7"]))],
    ));
    let beta_again = core.handle(reading_with(
        "beta",
        secs(4),
        3,
        vec![(Kind::Work, live_group(&["7"]))],
    ));

    assert_eq!(claims_matched(&alpha_again), vec![]);
    assert_eq!(claims_matched(&beta_again), vec![]);
}

#[test]
fn an_issue_both_projects_trace_is_written_once_whichever_reads_second() {
    let (mut core, _) = core_at(same_scope_pair(), secs(0));
    let first = core.handle(reading_with(
        "beta",
        secs(1),
        0,
        vec![(Kind::Work, live_group(&["7"]))],
    ));
    let second = core.handle(reading_with(
        "alpha",
        secs(2),
        0,
        vec![(Kind::Work, live_group(&["7"]))],
    ));
    let third = core.handle(reading_with(
        "beta",
        secs(3),
        2,
        vec![(Kind::Work, live_group(&["7"]))],
    ));

    assert_eq!(claims_matched(&first), vec![]);
    assert_eq!(claims_matched(&second).len(), 1);
    assert_eq!(claims_matched(&third), vec![]);
}

#[test]
fn a_match_is_written_again_after_it_stops_and_starts_being_matched() {
    let (mut core, _) = core_at(same_scope_pair(), secs(0));
    core.handle(reading_with(
        "beta",
        secs(1),
        0,
        vec![(Kind::Work, live_group(&["7"]))],
    ));
    core.handle(reading_with(
        "alpha",
        secs(2),
        0,
        vec![(Kind::Work, untraced(&["7"]))],
    ));
    core.handle(reading_with(
        "alpha",
        secs(3),
        0,
        vec![(Kind::Work, untraced(&[]))],
    ));

    let actions = core.handle(reading_with(
        "alpha",
        secs(4),
        0,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    assert_eq!(
        claims_matched(&actions),
        vec![Record::ClaimsMatched {
            project: "alpha".into(),
            matched: vec![matched("7", "beta")],
        }]
    );
}

#[test]
fn a_match_is_written_again_when_a_project_leaves_the_scope_and_returns_before_either_reads() {
    let (mut core, _) = core_at(same_scope_pair(), secs(0));
    core.handle(reading_with(
        "beta",
        secs(1),
        0,
        vec![(Kind::Work, live_group(&["7"]))],
    ));
    core.handle(reading_with(
        "alpha",
        secs(2),
        0,
        vec![(Kind::Work, untraced(&["7"]))],
    ));
    configured(
        &mut core,
        config(
            2,
            vec![
                on_scope("acme/other", project("alpha")),
                on_scope("acme/app", project("beta")),
            ],
        ),
        secs(3),
    );
    configured(&mut core, same_scope_pair(), secs(4));

    let actions = core.handle(reading_with(
        "beta",
        secs(5),
        0,
        vec![(Kind::Work, live_group(&["7"]))],
    ));

    assert_eq!(claims_matched(&actions).len(), 1);
}

#[test]
fn a_match_that_ended_is_written_again_when_the_sibling_that_read_it_last_lists_it_again() {
    let (mut core, _) = core_at(same_scope_pair(), secs(0));
    core.handle(reading_with(
        "beta",
        secs(1),
        0,
        vec![(Kind::Work, live_group(&["7"]))],
    ));
    let written = core.handle(reading_with(
        "alpha",
        secs(2),
        0,
        vec![(Kind::Work, live_group(&["7"]))],
    ));
    core.handle(reading_with(
        "beta",
        secs(3),
        0,
        vec![(Kind::Work, live_group(&["7"]))],
    ));
    core.handle(reading_with(
        "alpha",
        secs(4),
        0,
        vec![(Kind::Work, live_group(&[]))],
    ));

    let actions = core.handle(reading_with(
        "alpha",
        secs(5),
        0,
        vec![(Kind::Work, live_group(&["7"]))],
    ));

    assert_eq!(claims_matched(&written).len(), 1);
    assert_eq!(
        claims_matched(&actions),
        vec![Record::ClaimsMatched {
            project: "alpha".into(),
            matched: vec![matched("7", "beta")],
        }]
    );
}

#[test]
fn a_match_that_ended_is_written_again_at_the_reading_that_restarts_it_and_only_once() {
    let (mut core, _) = core_at(same_scope_pair(), secs(0));
    core.handle(reading_with(
        "beta",
        secs(1),
        0,
        vec![(Kind::Work, live_group(&["7"]))],
    ));
    let first = core.handle(reading_with(
        "alpha",
        secs(2),
        0,
        vec![(Kind::Work, untraced(&["7"]))],
    ));
    core.handle(reading_with(
        "beta",
        secs(3),
        0,
        vec![(Kind::Work, live_group(&[]))],
    ));
    let restart = core.handle(reading_with(
        "beta",
        secs(4),
        0,
        vec![(Kind::Work, live_group(&["7"]))],
    ));
    let alpha_next = core.handle(reading_with(
        "alpha",
        secs(5),
        0,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    assert_eq!(claims_matched(&first).len(), 1);
    assert_eq!(
        claims_matched(&restart),
        vec![Record::ClaimsMatched {
            project: "beta".into(),
            matched: vec![matched("7", "alpha")],
        }]
    );
    assert_eq!(claims_matched(&alpha_next), vec![]);
}

#[test]
fn a_running_siblings_claimed_issue_in_the_lists_is_matched() {
    let (mut core, _) = core_at(same_scope_pair(), secs(0));
    let child = started(&core.handle(reading("beta", secs(1), 1)))[0];
    core.handle(Event::ChildClaimed {
        child,
        at: secs(2),
        subject: Subject::Issue("7".into()),
    });

    let actions = core.handle(reading_with(
        "alpha",
        secs(3),
        0,
        vec![(Kind::Work, untraced(&["7", "8"]))],
    ));

    assert_eq!(
        claims_matched(&actions),
        vec![Record::ClaimsMatched {
            project: "alpha".into(),
            matched: vec![matched("7", "beta")],
        }]
    );
}

#[test]
fn projects_on_different_scopes_never_match() {
    let (mut core, _) = core_at(
        config(
            2,
            vec![
                on_scope("acme/app", project("alpha")),
                on_scope("acme/site", project("beta")),
            ],
        ),
        secs(0),
    );
    core.handle(reading_with(
        "beta",
        secs(1),
        0,
        vec![(Kind::Work, live_group(&["7"]))],
    ));

    let actions = core.handle(reading_with(
        "alpha",
        secs(2),
        0,
        vec![(Kind::Work, untraced(&["7"]))],
    ));

    assert_eq!(claims_matched(&actions), vec![]);
}

/// A pair on one scope whose beta Child started at 1s and has not claimed.
fn same_scope_pair_with_beta_child_started() -> (Core, ChildId) {
    let (mut core, _) = core_at(same_scope_pair(), secs(0));
    let child = started(&core.handle(reading("beta", secs(1), 1)))[0];
    (core, child)
}

#[test]
fn a_reading_that_overlapped_a_siblings_unclaimed_child_loses_its_lists_but_keeps_its_counts() {
    let (mut core, child) = same_scope_pair_with_beta_child_started();

    let actions = core.handle(untraced_reading("alpha", secs(4), secs(2), 1, &["7"]));

    assert_eq!(written(&actions), vec![]);
    let status = core.status("alpha").unwrap();
    assert_eq!(status.held, Vec::<String>::new());
    assert_eq!(status.foreign_claims, vec![]);
    // Its Demand of 1 was taken: the claim frees the turn for an alpha start.
    let claimed = core.handle(Event::ChildClaimed {
        subject: Subject::Issue("3".into()),
        child,
        at: secs(5),
    });
    assert_eq!(starts(&claimed), vec![("alpha".to_string(), 1)]);
}

#[test]
fn a_reading_that_ended_after_a_siblings_child_claimed_loses_its_lists() {
    let (mut core, child) = same_scope_pair_with_beta_child_started();
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("3".into()),
        child,
        at: secs(5),
    });

    let actions = core.handle(untraced_reading("alpha", secs(6), secs(4), 0, &["7"]));

    assert_eq!(written(&actions), vec![]);
    assert_eq!(core.status("alpha").unwrap().held, Vec::<String>::new());

    let judged = core.handle(untraced_reading("alpha", secs(8), secs(6), 0, &["7"]));

    assert_eq!(written(&judged).len(), 1);
    assert_eq!(core.status("alpha").unwrap().held, vec!["foreign-claim"]);
}

#[test]
fn a_childs_mid_claim_on_another_scope_does_not_discard_a_reading() {
    let (mut core, _) = core_at(
        config(
            2,
            vec![
                on_scope("acme/app", project("alpha")),
                on_scope("acme/site", project("beta")),
            ],
        ),
        secs(0),
    );
    started(&core.handle(reading("beta", secs(1), 1)));

    let actions = core.handle(untraced_reading("alpha", secs(4), secs(2), 0, &["7"]));

    assert_eq!(written(&actions).len(), 1);
    assert_eq!(core.status("alpha").unwrap().held, vec!["foreign-claim"]);
}

#[test]
fn a_siblings_ended_child_still_discards_a_reading_that_arrives_after_the_sibling_read() {
    let (mut core, child) = same_scope_pair_with_beta_child_started();
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("3".into()),
        child,
        at: secs(5),
    });
    core.handle(Event::ChildEnded { child, at: secs(8) });
    // Beta's reading, asked after the exit, prunes beta's ended Child.
    core.handle(reading_seen(
        "beta",
        secs(10),
        secs(9),
        Demand {
            recover: 0,
            research: 0,
            work: 0,
            security: 0,
        },
    ));

    // Alpha's reading was asked before the claim and answered after it.
    let actions = core.handle(untraced_reading("alpha", secs(11), secs(4), 0, &["7"]));

    assert_eq!(written(&actions), vec![]);
    assert_eq!(core.status("alpha").unwrap().held, Vec::<String>::new());
}

fn on_acct(name: &str, acct: &str) -> ProjectConfig {
    ProjectConfig {
        model_acct: Some(acct.to_string()),
        ..project(name)
    }
}

fn waiting(child: ChildId, at: Duration) -> Event {
    Event::WaitingOutALimit {
        child,
        at,
        reset: None,
    }
}

#[test]
fn a_child_that_begins_waiting_out_a_limit_stops_every_start_on_its_model_account_and_no_other() {
    let (mut core, _) = core_at(
        config(
            6,
            vec![
                on_acct("alpha", "work"),
                on_acct("beta", "work"),
                on_acct("gamma", "personal"),
            ],
        ),
        secs(0),
    );
    let child = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(Event::ChildClaimed {
        child,
        at: secs(2),
        subject: Subject::Issue("1".into()),
    });

    core.handle(waiting(child, secs(3)));
    let alpha = core.handle(reading("alpha", secs(4), 2));
    let beta = core.handle(reading("beta", secs(4), 1));
    let gamma = core.handle(reading("gamma", secs(4), 1));

    assert_eq!(starts(&alpha), vec![]);
    assert_eq!(starts(&beta), vec![]);
    assert_eq!(starts(&gamma).len(), 1);
}

fn wait_ended(child: ChildId, at: Duration) -> Event {
    Event::WaitingOutALimitEnded { child, at }
}

/// A Child of `alpha`, on the "work" account with `beta`, claimed and waiting out a limit, with
/// demand known for both Projects but nothing started for them.
fn waiting_on_work(pool_size: usize) -> (Core, ChildId) {
    let (mut core, _) = core_at(
        config(
            pool_size,
            vec![on_acct("alpha", "work"), on_acct("beta", "work")],
        ),
        secs(0),
    );
    let child = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(Event::ChildClaimed {
        child,
        at: secs(2),
        subject: Subject::Issue("1".into()),
    });
    core.handle(waiting(child, secs(3)));
    core.handle(reading("alpha", secs(4), 1));
    core.handle(reading("beta", secs(4), 1));
    (core, child)
}

#[test]
fn the_account_is_released_at_once_when_the_waiting_child_runs_its_box_again() {
    let (mut core, child) = waiting_on_work(4);

    let released = core.handle(wait_ended(child, secs(5)));

    // The waiting Child still counts against alpha's share, so the free Slot goes to beta.
    assert_eq!(starts(&released), vec![("beta".to_string(), 1)]);
}

#[test]
fn the_account_is_released_at_once_when_the_waiting_child_exits() {
    let (mut core, child) = waiting_on_work(4);

    let released = core.handle(Event::ChildEnded { child, at: secs(5) });

    assert_eq!(starts(&released).len(), 1);
}

#[test]
fn with_two_children_waiting_the_account_stays_limited_until_the_second_stops_waiting() {
    let (mut core, first) = waiting_on_work(4);
    let beta = started(&core.handle(wait_ended(first, secs(5))))[0];
    // Claiming frees the starting turn, which alpha's next Child takes.
    let second = started(&core.handle(Event::ChildClaimed {
        child: beta,
        at: secs(6),
        subject: Subject::Issue("2".into()),
    }))[0];
    core.handle(Event::ChildClaimed {
        child: second,
        at: secs(7),
        subject: Subject::Issue("3".into()),
    });
    core.handle(waiting(first, secs(8)));
    core.handle(waiting(second, secs(8)));
    core.handle(reading("alpha", secs(9), 3));

    let after_first = core.handle(wait_ended(first, secs(10)));
    let still_held = core.handle(reading("alpha", secs(11), 3));
    let after_second = core.handle(wait_ended(second, secs(12)));

    assert_eq!(starts(&after_first), vec![]);
    assert_eq!(starts(&still_held), vec![]);
    assert_eq!(starts(&after_second).len(), 1);
}

#[test]
fn projects_naming_no_model_account_share_the_hosts_and_one_naming_another_does_not() {
    let (mut core, _) = core_at(
        config(
            6,
            vec![project("alpha"), project("beta"), on_acct("gamma", "host")],
        ),
        secs(0),
    );
    let child = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(Event::ChildClaimed {
        child,
        at: secs(2),
        subject: Subject::Issue("1".into()),
    });

    core.handle(waiting(child, secs(3)));
    let beta = core.handle(reading("beta", secs(4), 1));
    let gamma = core.handle(reading("gamma", secs(4), 1));

    assert_eq!(starts(&beta), vec![]);
    assert_eq!(starts(&gamma).len(), 1);
}

/// `alpha` (on "work") has a claimed Child waiting out a limit; `beta` is on another account.
fn waiting_alpha_beside_beta(pool_size: usize, alpha: ProjectConfig) -> (Core, ChildId) {
    let (mut core, _) = core_at(
        config(pool_size, vec![alpha, on_acct("beta", "other")]),
        secs(0),
    );
    let child = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(Event::ChildClaimed {
        child,
        at: secs(2),
        subject: Subject::Issue("1".into()),
    });
    core.handle(waiting(child, secs(3)));
    (core, child)
}

#[test]
fn a_waiting_child_takes_a_slot_of_the_pool_for_the_whole_wait() {
    let (mut core, _) = waiting_alpha_beside_beta(2, on_acct("alpha", "work"));

    let beta = started(&core.handle(reading("beta", secs(4), 2)));
    let next = core.handle(Event::ChildClaimed {
        child: beta[0],
        at: secs(5),
        subject: Subject::Issue("2".into()),
    });

    // The Pool has two Slots: the waiting Child holds one, so beta gets one and no more.
    assert_eq!(beta.len(), 1);
    assert_eq!(starts(&next), vec![]);
}

#[test]
fn a_waiting_child_counts_against_its_projects_cap_for_the_whole_wait() {
    let capped = ProjectConfig {
        cap: Some(1),
        ..on_acct("alpha", "work")
    };
    let (mut core, child) = waiting_alpha_beside_beta(4, capped);

    let during = core.handle(reading("alpha", secs(4), 2));
    let running = core.status("alpha").unwrap().running;
    let released = core.handle(wait_ended(child, secs(5)));
    let after = core.handle(reading("alpha", secs(6), 2));

    // Only `running` shows the Cap counts the waiting Child: alpha is Held for its account, so the
    // empty starts below hold with or without the Cap.
    assert_eq!(running, 1);
    assert_eq!(
        starts(&during),
        vec![],
        "alpha is Held while its Child waits"
    );
    assert_eq!(starts(&released), vec![]);
    assert_eq!(starts(&after), vec![]);
}

fn waiting_child_whose_project_then_moves_to(acct: Option<&str>) -> (Core, Vec<Action>) {
    let (mut core, _) = core_at(
        config(
            6,
            vec![
                on_acct("alpha", "team-a"),
                on_acct("beta", "team-a"),
                on_acct("gamma", "team-b"),
            ],
        ),
        secs(0),
    );
    let child = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(Event::ChildClaimed {
        child,
        at: secs(2),
        subject: Subject::Issue("1".into()),
    });
    core.handle(waiting(child, secs(3)));
    let moved = ProjectConfig {
        model_acct: acct.map(str::to_string),
        ..project("alpha")
    };
    let actions = core.handle(Event::Configured {
        config: config(
            6,
            vec![moved, on_acct("beta", "team-a"), on_acct("gamma", "team-b")],
        ),
        at: secs(4),
    });
    (core, actions)
}

#[test]
fn a_waiting_child_keeps_the_account_its_project_had_when_the_project_moves_to_another() {
    for acct in [Some("team-b"), None] {
        let (mut core, configured) = waiting_child_whose_project_then_moves_to(acct);

        let beta = core.handle(reading("beta", secs(5), 1));
        let gamma = core.handle(reading("gamma", secs(5), 1));

        assert_eq!(starts(&beta), vec![], "{acct:?}");
        assert_eq!(starts(&gamma).len(), 1, "{acct:?}");
        assert_eq!(acct_records(&configured), vec![], "{acct:?}");
        assert_eq!(acct_records(&beta), vec![], "{acct:?}");
    }
}

#[test]
fn a_reset_time_in_the_past_or_absent_changes_nothing_about_when_the_account_is_released() {
    for reset in [Some("1970-01-01T00:00:00Z".to_string()), None] {
        let (mut core, _) = core_at(config(4, vec![on_acct("alpha", "work")]), secs(0));
        let child = started(&core.handle(reading("alpha", secs(1), 1)))[0];
        core.handle(Event::ChildClaimed {
            child,
            at: secs(2),
            subject: Subject::Issue("1".into()),
        });
        core.handle(Event::WaitingOutALimit {
            child,
            at: secs(3),
            reset: reset.clone(),
        });

        let much_later = core.handle(reading("alpha", secs(1_000_000), 2));
        let released = core.handle(wait_ended(child, secs(1_000_001)));

        assert_eq!(starts(&much_later), vec![], "{reset:?}");
        assert_eq!(starts(&released).len(), 1, "{reset:?}");
    }
}

/// `alpha` is Backing off with a Trial Child to come, and `beta`, on the same account, has a
/// Child waiting out a limit.
fn backing_off_beside_a_waiting_child() -> (Core, ChildId) {
    let (mut core, _) = core_at(
        config(4, vec![on_acct("alpha", "work"), on_acct("beta", "work")]),
        secs(0),
    );
    backing_off_alpha(&mut core, work_demand(10));
    let child = started(&core.handle(reading("beta", secs(31), 1)))[0];
    core.handle(Event::ChildClaimed {
        child,
        at: secs(32),
        subject: Subject::Issue("1".into()),
    });
    core.handle(waiting(child, secs(33)));
    (core, child)
}

#[test]
fn no_trial_child_starts_into_a_limited_account_and_one_starts_once_it_is_released() {
    let (mut core, child) = backing_off_beside_a_waiting_child();

    let fired = core.handle(trial_fired(secs(330)));
    let released = core.handle(wait_ended(child, secs(400)));

    assert_eq!(starts(&fired), vec![]);
    assert_eq!(starts(&released), vec![("alpha".to_string(), 1)]);
}

#[test]
fn no_recover_child_starts_for_a_project_on_a_limited_account() {
    let (mut core, child) = waiting_on_work(4);

    let recover = Demand {
        recover: 1,
        research: 0,
        work: 0,
        security: 0,
    };
    let limited = core.handle(reading_of("beta", secs(5), recover));
    let released = core.handle(wait_ended(child, secs(6)));

    assert_eq!(starts(&limited), vec![]);
    assert_eq!(kinds(&released), vec![Kind::Recover]);
}

#[test]
fn probes_are_still_asked_for_while_the_account_is_limited() {
    let (mut core, _) = waiting_on_work(4);

    let fired = core.handle(Event::TimerFired {
        timer: Timer::Probe("beta".into()),
        at: secs(1000),
    });

    assert_eq!(probes(&fired), vec!["beta".to_string()]);
}

#[test]
fn a_core_created_with_a_waiting_child_treats_its_account_as_limited_at_once() {
    let (mut core, _) = core_handed(
        config(4, vec![on_acct("alpha", "work"), on_acct("beta", "work")]),
        secs(10),
        vec![Handed {
            claimed: true,
            waiting: true,
            acct: work_acct(),
            ..handed(7, "alpha", Kind::Work, 0, true)
        }],
    );

    let limited = core.handle(reading("beta", secs(11), 1));
    let released = core.handle(wait_ended(ChildId(7), secs(12)));

    assert_eq!(starts(&limited), vec![]);
    assert_eq!(starts(&released).len(), 1);
}

fn acct_records(actions: &[Action]) -> Vec<events::Event> {
    published(actions)
        .into_iter()
        .filter(|e| {
            matches!(
                e,
                events::Event::ModelAccountLimited { .. }
                    | events::Event::ModelAccountReleased { .. }
            )
        })
        .collect()
}

fn work_acct() -> Option<String> {
    Some("work".to_string())
}

#[test]
fn one_event_is_asked_for_when_the_account_is_limited_and_one_when_it_is_released() {
    let (mut core, _) = core_at(config(4, vec![on_acct("alpha", "work")]), secs(0));
    let first = started(&core.handle(reading("alpha", secs(1), 3)))[0];
    let second = started(&core.handle(Event::ChildClaimed {
        child: first,
        at: secs(2),
        subject: Subject::Issue("1".into()),
    }))[0];
    core.handle(Event::ChildClaimed {
        child: second,
        at: secs(3),
        subject: Subject::Issue("2".into()),
    });

    let first_waits = core.handle(waiting(first, secs(4)));
    let second_waits = core.handle(waiting(second, secs(4)));
    let first_stops = core.handle(wait_ended(first, secs(5)));
    let second_exits = core.handle(Event::ChildEnded {
        child: second,
        at: secs(6),
    });

    assert_eq!(
        acct_records(&first_waits),
        vec![events::Event::ModelAccountLimited { acct: work_acct() }]
    );
    assert_eq!(acct_records(&second_waits), vec![]);
    assert_eq!(acct_records(&first_stops), vec![]);
    assert_eq!(
        acct_records(&second_exits),
        vec![events::Event::ModelAccountReleased { acct: work_acct() }]
    );
}

#[test]
fn a_core_created_with_a_waiting_child_asks_for_the_limited_event_once() {
    let waiting_child = |id, slot| Handed {
        waiting: true,
        acct: work_acct(),
        ..handed(id, "alpha", Kind::Work, slot, true)
    };
    let (_, actions) = core_handed(
        config(4, vec![on_acct("alpha", "work")]),
        secs(10),
        vec![waiting_child(7, 0), waiting_child(8, 1)],
    );

    assert_eq!(
        acct_records(&actions),
        vec![events::Event::ModelAccountLimited { acct: work_acct() }]
    );
}

#[test]
fn the_released_event_is_asked_for_before_the_children_it_lets_start() {
    let (mut core, child) = waiting_on_work(4);

    let released = core.handle(wait_ended(child, secs(5)));

    assert_eq!(
        released[0],
        Action::Publish(Box::new(events::Event::ModelAccountReleased {
            acct: work_acct()
        }))
    );
    assert_eq!(starts(&released).len(), 1);
}

#[test]
fn the_status_lists_each_waiting_child_with_its_reset_and_holds_every_project_on_the_account() {
    let (mut core, first) = waiting_on_work(6);
    let second = started(&core.handle(wait_ended(first, secs(5))))[0];
    core.handle(Event::ChildClaimed {
        child: second,
        at: secs(6),
        subject: Subject::Issue("2".into()),
    });
    core.handle(waiting(first, secs(7)));
    core.handle(Event::WaitingOutALimit {
        child: second,
        at: secs(8),
        reset: Some("2026-12-22T15:00:00Z".into()),
    });

    let alpha = core.status("alpha").unwrap();
    let beta = core.status("beta").unwrap();

    assert_eq!(alpha.held, vec![MODEL_ACCOUNT_CAUSE.to_string()]);
    assert_eq!(beta.held, vec![MODEL_ACCOUNT_CAUSE.to_string()]);
    assert_eq!(
        alpha.waiting,
        vec![WaitingChild {
            child: first,
            reset: None
        }]
    );
    assert_eq!(
        beta.waiting,
        vec![WaitingChild {
            child: second,
            reset: Some("2026-12-22T15:00:00Z".into())
        }]
    );
}

#[test]
fn a_handed_waiting_child_limits_the_account_it_started_under_not_its_projects_new_one() {
    let (mut core, actions) = core_handed(
        config(
            4,
            vec![
                on_acct("alpha", "team-b"),
                on_acct("beta", "team-a"),
                on_acct("gamma", "team-b"),
            ],
        ),
        secs(10),
        vec![Handed {
            waiting: true,
            acct: Some("team-a".to_string()),
            ..handed(7, "alpha", Kind::Work, 0, true)
        }],
    );

    assert_eq!(
        acct_records(&actions),
        vec![events::Event::ModelAccountLimited {
            acct: Some("team-a".to_string())
        }]
    );

    let beta = core.handle(reading("beta", secs(11), 1));
    let gamma = core.handle(reading("gamma", secs(12), 1));

    assert_eq!(starts(&beta), vec![]);
    assert_eq!(starts(&gamma).len(), 1);
}

/// The hours of every day from `from` to `to`, whole hours.
fn daily(from: u8, to: u8) -> Vec<Span> {
    let at = |hour| TimeOfDay { hour, minute: 0 };
    vec![Span {
        start: at(from),
        end: at(to),
        days: None,
    }]
}

fn hours(n: u64) -> Duration {
    secs(n * 3600)
}

/// A host awake from 09:00 to 17:00 UTC; the core's origin is midnight, a Thursday.
fn daytime_host(pool_size: usize, projects: Vec<ProjectConfig>) -> Config {
    Config {
        awake_window: daily(9, 17),
        ..config(pool_size, projects)
    }
}

#[test]
fn an_asleep_project_with_demand_and_a_free_slot_starts_nothing() {
    let (mut core, _) = core_at(daytime_host(2, vec![project("alpha")]), secs(0));

    let actions = core.handle(reading("alpha", hours(1), 1));

    assert_eq!(starts(&actions), vec![]);
}

fn asked_for_work(actions: &[Action]) -> Vec<&Action> {
    actions
        .iter()
        .filter(|a| {
            matches!(
                a,
                Action::StartChild { .. }
                    | Action::Probe { .. }
                    | Action::Sweep { .. }
                    | Action::BuildBox { .. }
                    | Action::CheckRuntime { .. }
            )
        })
        .collect()
}

#[test]
fn an_asleep_project_is_not_probed_when_it_is_enabled() {
    let (_core, actions) = core_at(daytime_host(2, vec![project("alpha")]), secs(0));

    assert_eq!(asked_for_work(&actions), Vec::<&Action>::new());
}

fn fired(timer: Timer, at: Duration) -> Event {
    Event::TimerFired { timer, at }
}

#[test]
fn an_asleep_project_ignores_its_probe_timer() {
    let (mut core, _) = core_at(daytime_host(2, vec![project("alpha")]), secs(0));

    let actions = core.handle(fired(Timer::Probe("alpha".into()), secs(0)));

    assert_eq!(actions, vec![]);
}

#[test]
fn an_asleep_project_ignores_its_sweep_timer() {
    let (mut core, _) = core_at(daytime_host(2, vec![project("alpha")]), secs(0));

    let actions = core.handle(fired(Timer::Sweep("alpha".into()), secs(600)));

    assert_eq!(actions, vec![]);
}

#[test]
fn an_asleep_project_ignores_its_runtime_check_timer() {
    let (mut core, _) = core_at(daytime_host(2, vec![project("alpha")]), secs(0));

    let actions = core.handle(fired(Timer::RuntimeCheck("alpha".into()), secs(900)));

    assert_eq!(actions, vec![]);
}

#[test]
fn an_asleep_project_has_no_box_built() {
    let (_core, actions) = Core::new(
        daytime_host(2, vec![project("alpha")]),
        secs(0),
        Box::new(Fixed(0)),
        Vec::new(),
    );

    assert_eq!(asked_for_work(&actions), Vec::<&Action>::new());
}

/// A host awake from 09:00 to 17:00 whose core began at 10:00 on a Thursday.
fn mid_morning_host(pool_size: usize, projects: Vec<ProjectConfig>) -> Config {
    Config {
        wall_origin: hours(10),
        ..daytime_host(pool_size, projects)
    }
}

#[test]
fn an_awake_project_gets_a_timer_for_its_window_closing() {
    let (_core, actions) = core_at(mid_morning_host(2, vec![project("alpha")]), secs(0));

    assert!(actions.contains(&Action::SetTimer {
        timer: Timer::Window("alpha".into()),
        at: hours(7),
    }));
}

fn window(project: &str) -> Timer {
    Timer::Window(project.to_string())
}

#[test]
fn a_project_falling_asleep_asks_for_one_event_and_a_timer_for_waking() {
    let (mut core, _) = core_at(mid_morning_host(2, vec![project("alpha")]), secs(0));

    let actions = core.handle(fired(window("alpha"), hours(7)));

    assert_eq!(
        actions,
        vec![
            Action::Publish(Box::new(events::Event::ProjectAsleep {
                project: "alpha".into()
            })),
            Action::SetTimer {
                timer: window("alpha"),
                at: hours(23),
            },
        ]
    );
}

#[test]
fn a_project_enabled_while_asleep_asks_for_one_asleep_event() {
    let (_core, actions) = core_at(daytime_host(2, vec![project("alpha")]), secs(0));

    let asleep = Action::Publish(Box::new(events::Event::ProjectAsleep {
        project: "alpha".into(),
    }));
    assert_eq!(actions.iter().filter(|a| **a == asleep).count(), 1);
}

#[test]
fn a_project_enabled_while_awake_asks_for_no_event() {
    let (_core, actions) = core_at(mid_morning_host(2, vec![project("alpha")]), secs(0));

    assert_eq!(written(&actions), vec![]);
}

#[test]
fn a_waking_project_asks_for_one_event_and_starts_the_demand_it_was_given_asleep() {
    let (mut core, _) = core_at(daytime_host(2, vec![project("alpha")]), secs(0));
    core.handle(reading("alpha", hours(1), 1));

    let woke = core.handle(fired(window("alpha"), hours(9)));
    let actions = passing_builds(&mut core, woke, hours(9));

    let awake = events::Event::ProjectAwake {
        project: "alpha".into(),
    };
    assert_eq!(
        published(&actions).iter().filter(|e| **e == awake).count(),
        1
    );
    assert_eq!(starts(&actions), vec![("alpha".to_string(), 0)]);
    assert!(actions.contains(&Action::SetTimer {
        timer: window("alpha"),
        at: hours(17),
    }));
}

#[test]
fn a_child_running_when_the_window_closes_goes_on_and_its_end_is_counted() {
    let (mut core, _) = core_at(mid_morning_host(2, vec![project("alpha")]), secs(0));
    let child = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(Event::ChildClaimed {
        child,
        at: secs(2),
        subject: Subject::Issue("1".into()),
    });

    let closing = core.handle(fired(window("alpha"), hours(7)));

    assert_eq!(asked_for_work(&closing), Vec::<&Action>::new());
    assert_eq!(core.status("alpha").unwrap().running, 1);
    core.handle(Event::ChildEndReported {
        child,
        end: end_as(Ending::Failed),
        at: hours(8),
    });
    core.handle(Event::ChildEnded {
        child,
        at: hours(8),
    });
    let status = core.status("alpha").unwrap();
    assert_eq!(status.running, 0);
    assert_eq!(status.failures, 1);
}

/// Whether a Project with one unit of Demand and a free Slot starts a Child at once, the core
/// having begun at 10:00 on a Thursday.
fn starts_at_ten(host: Vec<Span>, own: Vec<Span>) -> bool {
    let config = Config {
        wall_origin: hours(10),
        awake_window: host,
        ..config(
            2,
            vec![ProjectConfig {
                awake_window: own,
                ..project("alpha")
            }],
        )
    };
    let (mut core, _) = core_at(config, secs(0));
    !starts(&core.handle(reading("alpha", secs(1), 1))).is_empty()
}

#[test]
fn a_project_is_awake_inside_both_windows() {
    assert!(starts_at_ten(daily(9, 17), daily(8, 12)));
}

#[test]
fn a_project_inside_its_own_window_and_outside_the_hosts_is_asleep() {
    assert!(!starts_at_ten(daily(12, 17), daily(8, 12)));
}

#[test]
fn a_project_outside_its_own_window_and_inside_the_hosts_is_asleep() {
    assert!(!starts_at_ten(daily(9, 17), daily(12, 14)));
}

#[test]
fn a_project_with_no_window_given_to_it_or_the_host_is_always_awake() {
    assert!(starts_at_ten(Vec::new(), Vec::new()));
}

#[test]
fn a_project_with_only_its_own_window_follows_it() {
    assert!(starts_at_ten(Vec::new(), daily(8, 12)));
    assert!(!starts_at_ten(Vec::new(), daily(12, 14)));
}

#[test]
fn a_project_with_only_the_hosts_window_follows_it() {
    assert!(starts_at_ten(daily(9, 17), Vec::new()));
    assert!(!starts_at_ten(daily(12, 17), Vec::new()));
}

#[test]
fn the_timer_is_set_for_the_earlier_of_the_two_windows_changing() {
    let host = daily(9, 17);
    let own = ProjectConfig {
        awake_window: daily(12, 20),
        ..project("alpha")
    };
    let config = Config {
        wall_origin: hours(10),
        awake_window: host,
        ..config(2, vec![own])
    };

    let (mut core, first) = core_at(config, secs(0));

    assert!(first.contains(&Action::SetTimer {
        timer: window("alpha"),
        at: hours(2),
    }));
    let woke = core.handle(fired(window("alpha"), hours(2)));
    let woke = passing_builds(&mut core, woke, hours(2));
    assert_eq!(
        written(&woke),
        vec![publish(events::Event::ProjectAwake {
            project: "alpha".into()
        })]
    );
    assert!(woke.contains(&Action::SetTimer {
        timer: window("alpha"),
        at: hours(7),
    }));
}

#[test]
fn a_window_timer_that_changes_nothing_asks_for_no_event_and_sets_the_next() {
    let own = ProjectConfig {
        awake_window: daily(16, 20),
        ..project("alpha")
    };
    let config = Config {
        wall_origin: hours(10),
        awake_window: daily(9, 17),
        ..config(2, vec![own])
    };
    let (mut core, _) = core_at(config, secs(0));
    core.handle(fired(window("alpha"), hours(6)));
    core.handle(fired(window("alpha"), hours(7)));

    // 20:00: the Project's own window closes while the host's already has.
    let actions = core.handle(fired(window("alpha"), hours(10)));

    assert_eq!(
        actions,
        vec![Action::SetTimer {
            timer: window("alpha"),
            at: hours(23),
        }]
    );
}

#[test]
fn one_project_asleep_changes_nothing_for_another_that_is_awake() {
    let sleeper = ProjectConfig {
        awake_window: daily(12, 14),
        ..project("alpha")
    };
    let both = Config {
        wall_origin: hours(10),
        ..config(2, vec![sleeper, project("beta")])
    };
    let alone = Config {
        wall_origin: hours(10),
        ..config(2, vec![project("beta")])
    };
    let (mut with_sleeper, first) = core_at(both, secs(0));
    let (mut without, first_alone) = core_at(alone, secs(0));

    let probes = |actions: &[Action]| -> Vec<Action> {
        actions
            .iter()
            .filter(|a| matches!(a, Action::Probe { .. } | Action::Sweep { .. }))
            .cloned()
            .collect()
    };
    assert_eq!(
        probes(&first),
        vec![Action::Probe {
            project: "beta".into()
        }]
    );
    assert_eq!(probes(&first), probes(&first_alone));
    core_demand(&mut with_sleeper, "alpha", 2);
    let beside = with_sleeper.handle(reading("beta", secs(2), 2));
    let alone = without.handle(reading("beta", secs(2), 2));
    assert_eq!(starts(&beside), starts(&alone));
    assert_eq!(starts(&beside), vec![("beta".to_string(), 0)]);
}

fn core_demand(core: &mut Core, project: &str, work: usize) {
    let actions = core.handle(reading(project, secs(1), work));
    assert_eq!(starts(&actions), vec![]);
}

#[test]
fn resuming_sets_the_window_timer_again() {
    let (mut core, _) = core_at(mid_morning_host(2, vec![project("alpha")]), secs(0));
    core.handle(Event::StopStarting { at: secs(5) });

    let actions = core.handle(resume_starting(10));

    assert!(actions.contains(&Action::SetTimer {
        timer: window("alpha"),
        at: hours(7),
    }));
}

#[test]
fn resuming_after_the_window_closed_unheard_puts_the_project_to_sleep_before_any_start() {
    let (mut core, _) = core_at(mid_morning_host(2, vec![project("alpha")]), secs(0));
    core.handle(reading("alpha", secs(1), 1));
    core.handle(Event::StopStarting { at: secs(5) });

    let actions = core.handle(Event::ResumeStarting { at: hours(8) });

    assert_eq!(
        written(&actions),
        vec![publish(events::Event::ProjectAsleep {
            project: "alpha".into()
        })]
    );
    assert_eq!(starts(&actions), vec![]);
}

#[test]
fn a_new_configuration_that_closes_the_hosts_window_puts_a_project_to_sleep() {
    let (mut core, _) = core_at(mid_morning_host(2, vec![project("alpha")]), secs(0));
    let later = Config {
        awake_window: daily(12, 17),
        ..mid_morning_host(2, vec![project("alpha")])
    };

    let actions = configured(&mut core, later, secs(10));

    assert_eq!(
        actions,
        vec![
            Action::Publish(Box::new(events::Event::ProjectAsleep {
                project: "alpha".into()
            })),
            Action::SetTimer {
                timer: window("alpha"),
                at: hours(2),
            },
        ]
    );
    assert_eq!(starts(&core.handle(reading("alpha", secs(11), 1))), vec![]);
}

#[test]
fn a_new_configuration_that_changes_nothing_in_the_windows_sets_no_window_timer() {
    let (mut core, _) = core_at(mid_morning_host(2, vec![project("alpha")]), secs(0));

    let actions = configured(
        &mut core,
        mid_morning_host(2, vec![project("alpha")]),
        secs(10),
    );

    assert_eq!(actions, vec![]);
}

#[test]
fn a_window_timer_fired_twice_or_early_asks_for_nothing_the_second_time() {
    let (mut core, _) = core_at(mid_morning_host(2, vec![project("alpha")]), secs(0));
    assert_eq!(core.handle(fired(window("alpha"), hours(3))), vec![]);
    core.handle(fired(window("alpha"), hours(7)));

    let again = core.handle(fired(window("alpha"), hours(7)));

    assert_eq!(again, vec![]);
}

#[test]
fn a_waking_project_is_probed_at_once_when_the_draw_is_zero() {
    let (mut core, _) = core_at(daytime_host(2, vec![project("alpha")]), secs(0));

    let actions = core.handle(fired(window("alpha"), hours(9)));

    assert_eq!(probes(&actions), vec!["alpha".to_string()]);
}

#[test]
fn a_waking_project_has_a_sweep_asked_for_and_the_next_one_timed() {
    let (mut core, _) = core_at(daytime_host(2, vec![project("alpha")]), secs(0));

    let actions = core.handle(fired(window("alpha"), hours(9)));

    assert_eq!(sweeps(&actions), 1);
    assert!(actions.contains(&Action::SetTimer {
        timer: Timer::Sweep("alpha".into()),
        at: hours(9) + secs(600),
    }));
}

#[test]
fn a_waking_project_whose_sweep_is_still_running_has_no_second_asked_for() {
    let (mut core, _) = core_at(mid_morning_host(2, vec![project("alpha")]), secs(0));
    core.handle(fired(Timer::Sweep("alpha".into()), secs(600)));
    core.handle(fired(window("alpha"), hours(7)));

    let actions = core.handle(fired(window("alpha"), hours(23)));

    assert_eq!(sweeps(&actions), 0);
}

#[test]
fn a_waking_project_has_its_probe_timed_within_one_base_interval() {
    let (mut core, _) = core_drawing(
        daytime_host(2, vec![project("alpha")]),
        secs(0),
        Fixed(u32::MAX),
    );

    let actions = core.handle(fired(window("alpha"), hours(9)));

    assert_eq!(probes(&actions), Vec::<String>::new());
    let timed = actions.iter().find_map(|a| match a {
        Action::SetTimer {
            timer: Timer::Probe(_),
            at,
        } => Some(*at),
        _ => None,
    });
    assert_eq!(timed, Some(hours(9) + secs(60)));
}

#[test]
fn a_probe_timer_left_from_before_the_wake_does_not_ask_for_a_second_probe() {
    let (mut core, _) = core_drawing(
        daytime_host(2, vec![project("alpha")]),
        secs(0),
        Fixed(u32::MAX),
    );
    core.handle(fired(window("alpha"), hours(9)));

    let stale = core.handle(fired(Timer::Probe("alpha".into()), secs(60)));
    let current = core.handle(fired(Timer::Probe("alpha".into()), hours(9) + secs(60)));
    let again = core.handle(fired(Timer::Probe("alpha".into()), hours(9) + secs(60)));

    assert_eq!(probes(&stale), Vec::<String>::new());
    assert_eq!(probes(&current), vec!["alpha".to_string()]);
    assert_eq!(probes(&again), Vec::<String>::new());
}

#[test]
fn a_project_enabled_while_asleep_has_no_probe_timed_until_it_wakes() {
    let (mut core, first) = core_drawing(
        daytime_host(2, vec![project("alpha")]),
        secs(0),
        Fixed(u32::MAX),
    );

    assert!(!first.iter().any(|a| matches!(
        a,
        Action::SetTimer {
            timer: Timer::Probe(_),
            ..
        }
    )));
    let woke = core.handle(fired(window("alpha"), hours(9)));
    assert!(woke.contains(&Action::SetTimer {
        timer: Timer::Probe("alpha".into()),
        at: hours(9) + secs(60),
    }));
}

#[test]
fn an_asleep_project_shows_asleep_in_its_status_and_is_not_held() {
    let (mut core, _) = core_at(mid_morning_host(2, vec![project("alpha")]), secs(0));
    assert!(!core.status("alpha").unwrap().asleep);

    core.handle(fired(window("alpha"), hours(7)));

    let status = core.status("alpha").unwrap();
    assert!(status.asleep);
    assert_eq!(status.held, Vec::<String>::new());
}

#[test]
fn a_project_whose_runtime_check_fell_due_asleep_is_checked_again_when_it_wakes() {
    let (mut core, _) = core_at(daytime_host(2, vec![project("alpha")]), secs(0));
    core.handle(fired(Timer::RuntimeCheck("alpha".into()), secs(900)));

    let woke = core.handle(fired(window("alpha"), hours(9)));

    let rearmed = Action::SetTimer {
        timer: Timer::RuntimeCheck("alpha".into()),
        at: hours(9),
    };
    assert!(woke.contains(&rearmed), "{woke:?}");
    core.handle(runtime_checked(
        "alpha",
        RuntimeCheckResult::Passed,
        hours(9),
    ));
    let checked = core.handle(fired(Timer::RuntimeCheck("alpha".into()), hours(9)));
    assert!(checked.contains(&Action::CheckRuntime {
        project: "alpha".into()
    }));
}

#[test]
fn a_project_woken_by_a_new_configuration_is_probed_and_swept() {
    let (mut core, _) = core_at(daytime_host(2, vec![project("alpha")]), secs(0));
    core.handle(fired(Timer::Probe("alpha".into()), hours(1)));
    core.handle(fired(Timer::Sweep("alpha".into()), hours(2)));

    let actions = core.handle(Event::Configured {
        config: config(2, vec![project("alpha")]),
        at: hours(3),
    });

    let awake = Action::Publish(Box::new(events::Event::ProjectAwake {
        project: "alpha".into(),
    }));
    assert!(actions.contains(&awake), "{actions:?}");
    assert!(actions.contains(&Action::Probe {
        project: "alpha".into()
    }));
    assert!(actions.contains(&Action::Sweep {
        project: "alpha".into()
    }));
}

#[test]
fn a_project_waking_as_starting_resumes_is_probed_and_swept_once() {
    let (mut core, _) = core_at(daytime_host(2, vec![project("alpha")]), secs(0));
    core.handle(Event::StopStarting { at: hours(1) });

    let actions = core.handle(Event::ResumeStarting { at: hours(9) });

    assert_eq!(probes(&actions), ["alpha"]);
    assert_eq!(sweeps(&actions), 1);
}

#[test]
fn a_project_waking_as_starting_resumes_has_its_runtime_check_timer_set_once() {
    let (mut core, _) = core_at(daytime_host(2, vec![project("alpha")]), secs(0));
    core.handle(Event::StopStarting { at: hours(1) });

    let actions = core.handle(Event::ResumeStarting { at: hours(9) });

    let timers = actions
        .iter()
        .filter(|a| {
            matches!(
                a,
                Action::SetTimer { timer: Timer::RuntimeCheck(name), .. } if name == "alpha"
            )
        })
        .count();
    assert_eq!(timers, 1, "{actions:?}");
}

#[test]
fn a_project_still_asleep_when_starting_resumes_is_asked_for_nothing() {
    let (mut core, _) = core_at(daytime_host(2, vec![project("alpha")]), secs(0));
    core.handle(Event::StopStarting { at: hours(1) });

    let actions = core.handle(Event::ResumeStarting { at: hours(2) });

    assert_eq!(probes(&actions), Vec::<String>::new());
    assert_eq!(sweeps(&actions), 0);
    assert!(!actions.iter().any(|a| matches!(
        a,
        Action::SetTimer {
            timer: Timer::Probe(_) | Timer::Sweep(_),
            ..
        }
    )));
}

/// A core as it starts, its Runtime checks and Box builds not yet answered.
fn unchecked(config: Config, at: Duration) -> (Core, Vec<Action>) {
    Core::new(config, at, Box::new(Fixed(0)), Vec::new())
}

#[test]
fn a_started_project_is_checked_at_once_and_its_box_is_not_yet_built() {
    let (_core, actions) = unchecked(config(2, vec![project("alpha")]), secs(5));

    assert!(actions.contains(&check_runtime("alpha")));
    assert!(actions.contains(&runtime_timer("alpha", secs(905))));
    assert!(!actions.contains(&build_box("alpha")));
}

fn runtime_checked(project: &str, result: RuntimeCheckResult, at: Duration) -> Event {
    Event::RuntimeChecked {
        project: project.to_string(),
        result,
        at,
    }
}

fn failed_check(reason: &str) -> RuntimeCheckResult {
    RuntimeCheckResult::Failed {
        reason: reason.to_string(),
    }
}

#[test]
fn the_first_passing_check_asks_for_the_box_build_at_once() {
    let (mut core, _) = unchecked(config(2, vec![project("alpha")]), secs(5));

    let actions = core.handle(runtime_checked(
        "alpha",
        RuntimeCheckResult::Passed,
        secs(6),
    ));

    assert_eq!(actions, vec![build_box("alpha")]);
}

#[test]
fn a_passing_check_while_already_passing_leaves_the_routine_rebuild_as_it_was() {
    let (mut core, _) = unchecked(config(2, vec![project("alpha")]), secs(5));
    core.handle(runtime_checked(
        "alpha",
        RuntimeCheckResult::Passed,
        secs(6),
    ));
    core.handle(box_built("alpha", BoxResult::Passed, secs(7)));

    let again = core.handle(runtime_checked(
        "alpha",
        RuntimeCheckResult::Passed,
        secs(100),
    ));
    let rebuild = core.handle(Event::TimerFired {
        timer: Timer::BoxBuild("alpha".to_string()),
        at: secs(907),
    });

    assert_eq!(again, vec![]);
    assert_eq!(rebuild, vec![build_box("alpha")]);
}

#[test]
fn a_check_result_for_a_project_that_is_not_enabled_changes_nothing() {
    let (mut core, _) = unchecked(config(2, vec![project("alpha"), disabled("beta")]), secs(5));

    let passed = core.handle(runtime_checked("beta", RuntimeCheckResult::Passed, secs(6)));
    let reenabled = core.handle(Event::Configured {
        config: config(2, vec![project("alpha"), project("beta")]),
        at: secs(7),
    });

    assert_eq!(passed, vec![]);
    assert!(!reenabled.contains(&build_box("beta")));
    assert!(reenabled.contains(&check_runtime("beta")));
}

#[test]
fn a_child_finding_its_box_absent_gets_no_build_while_the_latest_check_failed() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let child = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(runtime_checked("alpha", failed_check("no docker"), secs(2)));

    let absent = core.handle(Event::ChildBoxAbsent { child, at: secs(3) });

    assert_eq!(asked_builds(&absent), vec![]);
}

/// A new configuration taken in with each Runtime check it asks for passing at once; the
/// builds those passes ask for are left unanswered.
fn reconfigured(core: &mut Core, config: Config, at: Duration) -> Vec<Action> {
    pass_checks(core, Event::Configured { config, at })
}

/// Handles `event` at its time and answers each Runtime check it asks for with a pass.
fn pass_checks(core: &mut Core, event: Event) -> Vec<Action> {
    let Event::Configured { at, .. } = &event else {
        panic!("only a configuration asks for Runtime checks");
    };
    let at = *at;
    let mut actions = core.handle(event);
    let checks: Vec<_> = actions
        .iter()
        .filter_map(|a| match a {
            Action::CheckRuntime { project } => Some(project.clone()),
            _ => None,
        })
        .collect();
    for project in checks {
        actions.extend(core.handle(runtime_checked(&project, RuntimeCheckResult::Passed, at)));
    }
    actions
}

#[test]
fn the_check_timer_firing_while_a_check_is_in_flight_asks_nothing_but_sets_the_next_timer() {
    let (mut core, start) = unchecked(config(2, vec![project("alpha")]), secs(5));
    assert!(start.contains(&check_runtime("alpha")));

    let fired = core.handle(fired(Timer::RuntimeCheck("alpha".to_string()), secs(905)));

    assert_eq!(fired, vec![runtime_timer("alpha", secs(1805))]);
}

#[test]
fn a_result_frees_the_next_check_to_be_asked() {
    let (mut core, _) = unchecked(config(2, vec![project("alpha")]), secs(5));
    core.handle(runtime_checked(
        "alpha",
        RuntimeCheckResult::Passed,
        secs(6),
    ));

    let fired = core.handle(fired(Timer::RuntimeCheck("alpha".to_string()), secs(905)));

    assert_eq!(
        fired,
        vec![check_runtime("alpha"), runtime_timer("alpha", secs(1805))]
    );
}

#[test]
fn a_project_enabled_again_while_its_check_is_in_flight_is_asked_for_no_second_check() {
    let (mut core, _) = unchecked(config(2, vec![project("alpha")]), secs(5));
    core.handle(Event::Configured {
        config: config(2, vec![disabled("alpha")]),
        at: secs(6),
    });

    let again = core.handle(Event::Configured {
        config: config(2, vec![project("alpha")]),
        at: secs(7),
    });
    let result = core.handle(runtime_checked(
        "alpha",
        RuntimeCheckResult::Passed,
        secs(8),
    ));

    assert!(!again.contains(&check_runtime("alpha")));
    assert_eq!(result, vec![build_box("alpha")]);
}

#[test]
fn a_result_for_a_disabled_project_frees_it_to_be_asked_again_when_enabled() {
    let (mut core, _) = unchecked(config(2, vec![project("alpha")]), secs(5));
    core.handle(Event::Configured {
        config: config(2, vec![disabled("alpha")]),
        at: secs(6),
    });
    let late = core.handle(runtime_checked(
        "alpha",
        RuntimeCheckResult::Passed,
        secs(7),
    ));

    let again = core.handle(Event::Configured {
        config: config(2, vec![project("alpha")]),
        at: secs(8),
    });

    assert_eq!(late, vec![]);
    assert!(again.contains(&check_runtime("alpha")));
    assert!(!again.contains(&build_box("alpha")));
}

#[test]
fn a_project_enabled_again_must_pass_a_check_again_before_its_box_is_built() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));
    core.handle(Event::Configured {
        config: config(2, vec![disabled("alpha")]),
        at: secs(1),
    });
    core.handle(box_built("alpha", BoxResult::Passed, secs(2)));

    let again = core.handle(Event::Configured {
        config: config(2, vec![project("alpha")]),
        at: secs(3),
    });
    let passed = core.handle(runtime_checked(
        "alpha",
        RuntimeCheckResult::Passed,
        secs(4),
    ));

    assert!(again.contains(&check_runtime("alpha")));
    assert!(!again.contains(&build_box("alpha")));
    assert_eq!(passed, vec![build_box("alpha")]);
}

#[test]
fn a_pass_after_a_failed_check_asks_for_the_box_build_at_once() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));
    core.handle(box_built("alpha", BoxResult::Passed, secs(1)));
    let failed = core.handle(runtime_checked("alpha", failed_check("no docker"), secs(2)));

    let passed = core.handle(runtime_checked(
        "alpha",
        RuntimeCheckResult::Passed,
        secs(3),
    ));

    assert_eq!(asked_builds(&failed), vec![]);
    assert_eq!(
        passed,
        vec![runtime_hold_ended("alpha", "no docker"), build_box("alpha")]
    );
}

#[test]
fn a_routine_rebuild_falling_due_after_a_failed_check_waits_for_a_pass() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));
    core.handle(box_built("alpha", BoxResult::Passed, secs(1)));
    core.handle(runtime_checked("alpha", failed_check("no docker"), secs(2)));

    let rebuild = core.handle(fired(Timer::BoxBuild("alpha".to_string()), secs(901)));

    assert_eq!(rebuild, vec![]);
}

#[test]
fn a_runtime_check_is_asked_while_a_child_holds_the_starting_turn() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let started = core.handle(reading("alpha", secs(1), 2));
    assert_eq!(starts(&started), vec![("alpha".to_string(), 0)]);

    let fired = core.handle(fired(Timer::RuntimeCheck("alpha".to_string()), secs(900)));
    let passed = core.handle(runtime_checked(
        "alpha",
        RuntimeCheckResult::Passed,
        secs(901),
    ));

    assert_eq!(
        fired,
        vec![check_runtime("alpha"), runtime_timer("alpha", secs(1800))]
    );
    assert_eq!(passed, vec![]);
    assert_eq!(core.status("alpha").unwrap().running, 1);
}

#[test]
fn a_first_passing_check_starts_no_child_for_demand_that_waits_on_the_box() {
    let (mut core, _) = unchecked(config(2, vec![project("alpha")]), secs(0));
    core.handle(reading("alpha", secs(1), 1));

    let passed = core.handle(runtime_checked(
        "alpha",
        RuntimeCheckResult::Passed,
        secs(2),
    ));
    let built = core.handle(box_built("alpha", BoxResult::Passed, secs(3)));

    assert_eq!(starts(&passed), vec![]);
    assert_eq!(starts(&built), vec![("alpha".to_string(), 0)]);
}

#[test]
fn a_project_waking_without_a_passing_check_is_checked_once() {
    let (mut core, start) = unchecked(daytime_host(2, vec![project("alpha")]), secs(0));
    assert!(!start.contains(&check_runtime("alpha")));

    let woke = core.handle(fired(window("alpha"), hours(9)));
    let again = core.handle(fired(window("alpha"), hours(9)));

    assert!(woke.contains(&check_runtime("alpha")));
    assert!(!again.contains(&check_runtime("alpha")));
}

#[test]
fn a_project_waking_with_a_passing_check_is_not_checked_at_once() {
    let (mut core, _) = unbuilt(mid_morning_host(2, vec![project("alpha")]), secs(0));
    core.handle(fired(window("alpha"), hours(7)));

    let woke = core.handle(fired(window("alpha"), hours(9)));

    assert!(!woke.contains(&check_runtime("alpha")));
}

#[test]
fn a_failing_check_holds_only_its_project_for_the_runtime() {
    let (mut core, _) = unchecked(config(2, vec![project("alpha"), project("beta")]), secs(0));

    let failed = core.handle(runtime_checked("alpha", failed_check("no docker"), secs(1)));
    let passed = core.handle(runtime_checked("beta", RuntimeCheckResult::Passed, secs(2)));

    assert_eq!(asked_builds(&failed), vec![]);
    assert_eq!(passed, vec![build_box("beta")]);
    assert_eq!(
        core.status("alpha").unwrap().held,
        vec![BOX_CAUSE, "runtime"]
    );
    assert_eq!(core.status("beta").unwrap().held, vec![BOX_CAUSE]);
}

#[test]
fn a_later_passing_check_releases_the_project_and_asks_for_its_build_at_once() {
    let (mut core, _) = unchecked(config(2, vec![project("alpha")]), secs(0));
    core.handle(runtime_checked("alpha", failed_check("no docker"), secs(1)));

    let passed = core.handle(runtime_checked(
        "alpha",
        RuntimeCheckResult::Passed,
        secs(901),
    ));

    assert!(passed.contains(&build_box("alpha")));
    assert_eq!(core.status("alpha").unwrap().held, vec![BOX_CAUSE]);
}

fn runtime_held(project: &str, reason: &str) -> Action {
    Action::Publish(Box::new(events::Event::Held {
        project: project.to_string(),
        cause: events::HeldCause::Runtime {
            reason: reason.to_string(),
        }
        .into(),
    }))
}

fn runtime_hold_ended(project: &str, reason: &str) -> Action {
    Action::Publish(Box::new(events::Event::HoldEnded {
        project: project.to_string(),
        cause: events::HoldEndedCause::Runtime {
            reason: reason.to_string(),
        }
        .into(),
    }))
}

#[test]
fn a_failing_check_writes_one_event_with_its_reason_when_the_hold_begins() {
    let (mut core, _) = unchecked(config(2, vec![project("alpha")]), secs(0));

    let failed = core.handle(runtime_checked("alpha", failed_check("no docker"), secs(1)));

    assert_eq!(failed, vec![runtime_held("alpha", "no docker")]);
}

#[test]
fn a_second_failure_while_held_writes_no_event_and_shows_the_newer_reason() {
    let (mut core, _) = unchecked(config(2, vec![project("alpha")]), secs(0));
    core.handle(runtime_checked("alpha", failed_check("no docker"), secs(1)));

    let again = core.handle(runtime_checked(
        "alpha",
        failed_check("daemon down"),
        secs(901),
    ));

    assert_eq!(again, vec![]);
    assert_eq!(
        core.status("alpha").unwrap().runtime_hold.as_deref(),
        Some("daemon down")
    );
}

#[test]
fn the_passing_check_that_ends_the_hold_writes_one_event_with_the_reason_of_the_last_failure() {
    let (mut core, _) = unchecked(config(2, vec![project("alpha")]), secs(0));
    core.handle(runtime_checked("alpha", failed_check("no docker"), secs(1)));
    core.handle(runtime_checked(
        "alpha",
        failed_check("daemon down"),
        secs(901),
    ));

    let passed = core.handle(runtime_checked(
        "alpha",
        RuntimeCheckResult::Passed,
        secs(1801),
    ));
    let again = core.handle(runtime_checked(
        "alpha",
        RuntimeCheckResult::Passed,
        secs(2701),
    ));

    assert!(passed.contains(&runtime_hold_ended("alpha", "daemon down")));
    assert_eq!(
        passed.iter().filter(|a| is_runtime_hold_ended(a)).count(),
        1
    );
    assert_eq!(again, vec![]);
    assert_eq!(core.status("alpha").unwrap().runtime_hold, None);
}

#[test]
fn no_child_starts_for_a_runtime_held_project_while_another_projects_children_do() {
    let (mut core, _) = built(
        core_at(config(4, vec![project("alpha"), project("beta")]), secs(0)),
        secs(0),
    );
    core.handle(runtime_checked("alpha", failed_check("no docker"), secs(1)));

    let alpha = core.handle(reading("alpha", secs(2), 2));
    let beta = core.handle(reading("beta", secs(3), 2));

    assert_eq!(starts(&alpha), vec![]);
    assert_eq!(starts(&beta), vec![("beta".to_string(), 0)]);
    assert_eq!(core.status("alpha").unwrap().running, 0);
}

#[test]
fn the_passing_check_that_ends_the_hold_starts_the_children_its_demand_waited_for() {
    let (mut core, _) = built(core_at(config(4, vec![project("alpha")]), secs(0)), secs(0));
    core.handle(runtime_checked("alpha", failed_check("no docker"), secs(1)));
    core.handle(reading("alpha", secs(2), 1));

    let passed = core.handle(runtime_checked(
        "alpha",
        RuntimeCheckResult::Passed,
        secs(901),
    ));

    assert_eq!(starts(&passed), vec![("alpha".to_string(), 0)]);
}

#[test]
fn failed_checks_leave_the_failure_count_the_probe_interval_and_the_next_box_build_as_they_were() {
    let (mut core, _) = unbuilt(config(2, vec![project("alpha")]), secs(0));
    core.handle(box_built("alpha", BoxResult::Failed, secs(1)));
    let before = core.status("alpha").unwrap();

    core.handle(runtime_checked("alpha", failed_check("no docker"), secs(2)));
    core.handle(runtime_checked(
        "alpha",
        failed_check("no docker"),
        secs(902),
    ));
    let after = core.status("alpha").unwrap();

    assert_eq!(after.failures, before.failures);
    assert_eq!(after.probe_interval, before.probe_interval);
    assert_eq!(after.next_box_build, before.next_box_build);
    assert!(before.next_box_build.is_some());
}

#[test]
fn a_failed_check_does_not_reset_the_box_build_wait() {
    let long_ceiling = Config {
        backing_off_ceiling: secs(7200),
        ..config(2, vec![project("alpha")])
    };
    let (mut core, _) = unbuilt(long_ceiling, secs(0));
    core.handle(box_built("alpha", BoxResult::Failed, secs(1)));
    core.handle(runtime_checked("alpha", failed_check("no docker"), secs(2)));
    core.handle(runtime_checked(
        "alpha",
        RuntimeCheckResult::Passed,
        secs(3),
    ));

    core.handle(box_built("alpha", BoxResult::Failed, secs(4)));

    assert_eq!(
        core.status("alpha").unwrap().next_box_build,
        Some(secs(4 + 1800))
    );
}

#[test]
fn status_shows_when_the_last_runtime_check_ended_whatever_its_result() {
    let (mut core, _) = unchecked(config(2, vec![project("alpha")]), secs(0));
    assert_eq!(core.status("alpha").unwrap().last_runtime_check, None);

    core.handle(runtime_checked(
        "alpha",
        RuntimeCheckResult::Passed,
        secs(1),
    ));
    assert_eq!(
        core.status("alpha").unwrap().last_runtime_check,
        Some(secs(1))
    );

    core.handle(runtime_checked(
        "alpha",
        failed_check("no docker"),
        secs(901),
    ));
    assert_eq!(
        core.status("alpha").unwrap().last_runtime_check,
        Some(secs(901))
    );
}

#[test]
fn a_runtime_hold_kept_through_a_disable_is_not_begun_again_and_a_pass_after_it_ends_it_once() {
    let (mut core, _) = unchecked(config(2, vec![project("alpha")]), secs(0));
    core.handle(runtime_checked("alpha", failed_check("no docker"), secs(1)));
    core.handle(Event::Configured {
        config: config(2, vec![disabled("alpha")]),
        at: secs(2),
    });

    let enabled = core.handle(Event::Configured {
        config: config(2, vec![project("alpha")]),
        at: secs(3),
    });
    let failed = core.handle(runtime_checked("alpha", failed_check("no docker"), secs(4)));
    let passed = core.handle(runtime_checked(
        "alpha",
        RuntimeCheckResult::Passed,
        secs(5),
    ));

    assert!(enabled.contains(&check_runtime("alpha")));
    assert!(!enabled.iter().any(is_runtime_held));
    assert_eq!(failed, vec![]);
    assert!(passed.contains(&runtime_hold_ended("alpha", "no docker")));
}

#[test]
fn a_disabled_project_with_a_running_child_still_shows_its_runtime_hold_and_when_it_was_last_checked()
 {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));
    core.handle(reading_seen(
        "alpha",
        secs(10),
        secs(1),
        Demand {
            recover: 0,
            research: 0,
            work: 1,
            security: 0,
        },
    ));
    core.handle(runtime_checked(
        "alpha",
        failed_check("no docker"),
        secs(901),
    ));

    core.handle(Event::Configured {
        config: config(4, vec![disabled("alpha")]),
        at: secs(902),
    });
    let status = core.status("alpha").unwrap();

    assert_eq!(status.running, 1);
    assert_eq!(status.runtime_hold.as_deref(), Some("no docker"));
    assert_eq!(status.last_runtime_check, Some(secs(901)));
}

fn request_made(kind: requests::Kind, target: &str) -> Request {
    Request {
        id: "request-1".to_string(),
        kind,
        target: target.to_string(),
        made: std::time::UNIX_EPOCH,
        origin: Origin::Cli {
            user: "operator".to_string(),
        },
    }
}

fn request_accepted(request: Request) -> Action {
    Action::Publish(Box::new(events::Event::RequestAccepted {
        request: request.id,
        kind: request.kind.into(),
        target: request.target,
        origin: request.origin.into(),
    }))
}

fn request_refused(request: Request, reason: Refusal) -> Action {
    Action::Publish(Box::new(events::Event::RequestRefused {
        request: request.id,
        kind: Some(request.kind.into()),
        target: Some(request.target),
        origin: Some(request.origin.into()),
        reason: reason.into(),
    }))
}

fn trial_brought_forward(project: &str, request: &str) -> Action {
    Action::Publish(Box::new(events::Event::TrialBroughtForward {
        project: project.to_string(),
        request: request.to_string(),
    }))
}

fn is_refusal(action: &Action, expected: Refusal) -> bool {
    matches!(action, Action::Publish(e) if matches!(&**e, events::Event::RequestRefused { reason, .. } if *reason == expected.into()))
}

fn is_trial_brought_forward(action: &Action) -> bool {
    matches!(action, Action::Publish(e) if matches!(&**e, events::Event::TrialBroughtForward { .. }))
}

fn request(kind: requests::Kind, target: &str, at: Duration) -> Event {
    Event::Request {
        request: request_made(kind, target),
        child: None,
        age: Some(Duration::ZERO),
        at,
    }
}

fn check_now(target: &str, at: Duration) -> Event {
    request(requests::Kind::CheckNow, target, at)
}

/// An abort Request for the Child the program holds under `target`, if it holds one.
fn abort(target: &str, child: Option<ChildId>, at: Duration) -> Event {
    Event::Request {
        request: request_made(requests::Kind::Abort, target),
        child,
        age: Some(Duration::ZERO),
        at,
    }
}

fn accepted(target: &str) -> Action {
    request_accepted(request_made(requests::Kind::CheckNow, target))
}

#[test]
fn a_check_for_work_now_probes_an_idle_project_at_once_and_resets_its_interval() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(reading("alpha", secs(1), 0));
    core.handle(reading("alpha", secs(61), 0));
    core.handle(reading("alpha", secs(181), 0));
    assert_eq!(
        core.status("alpha").unwrap().probe_interval,
        Some(secs(240))
    );

    let actions = core.handle(check_now("alpha", secs(200)));

    assert!(actions.contains(&accepted("alpha")));
    assert!(actions.contains(&Action::Probe {
        project: "alpha".to_string()
    }));
    let status = core.status("alpha").unwrap();
    assert_eq!(status.probe_interval, Some(secs(60)));
    assert_eq!(status.next_probe, None);
    core.handle(reading("alpha", secs(201), 0));
    let status = core.status("alpha").unwrap();
    assert_eq!(status.probe_interval, Some(secs(60)));
    assert_eq!(status.next_probe, Some(secs(261)));
}

#[test]
fn a_check_for_work_now_during_a_running_probe_starts_no_second_probe_and_its_reading_answers() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(reading("alpha", secs(1), 0));
    core.handle(reading("alpha", secs(61), 0));
    core.handle(Event::TimerFired {
        timer: Timer::Probe("alpha".to_string()),
        at: secs(181),
    });
    assert_eq!(core.status("alpha").unwrap().next_probe, None);

    let actions = core.handle(check_now("alpha", secs(182)));

    assert_eq!(actions, vec![accepted("alpha")]);
    assert_eq!(core.status("alpha").unwrap().next_probe, None);
    let actions = core.handle(reading("alpha", secs(183), 1));
    assert_eq!(started(&actions).len(), 1);
    let status = core.status("alpha").unwrap();
    assert_eq!(status.probe_interval, Some(secs(60)));
    assert_eq!(status.next_probe, Some(secs(243)));
}

#[test]
fn a_check_for_work_now_finding_demand_into_a_full_pool_starts_no_child() {
    let (mut core, _) = core_at(config(1, vec![project("alpha"), project("beta")]), secs(0));
    core.handle(reading("alpha", secs(1), 1));
    assert_eq!(core.status("alpha").unwrap().running, 1);
    core.handle(reading("beta", secs(2), 0));

    let actions = core.handle(check_now("beta", secs(3)));
    assert_eq!(starts(&actions), vec![]);
    let actions = core.handle(reading("beta", secs(4), 2));

    assert_eq!(starts(&actions), vec![]);
    assert_eq!(core.status("beta").unwrap().running, 0);
}

#[test]
fn a_check_for_work_now_finding_demand_for_a_project_at_its_cap_starts_no_child() {
    let capped = ProjectConfig {
        cap: Some(1),
        ..project("alpha")
    };
    let (mut core, _) = core_at(config(4, vec![capped]), secs(0));
    core.handle(reading("alpha", secs(1), 1));
    assert_eq!(core.status("alpha").unwrap().running, 1);

    let actions = core.handle(check_now("alpha", secs(3)));
    assert!(actions.contains(&Action::Probe {
        project: "alpha".to_string()
    }));
    let actions = core.handle(reading("alpha", secs(4), 2));

    assert_eq!(starts(&actions), vec![]);
    assert_eq!(core.status("alpha").unwrap().running, 1);
}

fn refused(target: &str, reason: Refusal) -> Action {
    let request = match check_now(target, Duration::ZERO) {
        Event::Request { request, .. } => request,
        _ => unreachable!(),
    };
    request_refused(request, reason)
}

#[test]
fn a_check_for_work_now_for_a_project_the_build_does_not_declare_is_refused() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    let actions = core.handle(check_now("nowhere", secs(5)));

    assert_eq!(actions, vec![refused("nowhere", Refusal::NoSuchProject)]);
}

#[test]
fn a_check_for_work_now_for_a_disabled_project_is_refused() {
    let (mut core, _) = core_at(config(2, vec![project("alpha"), disabled("beta")]), secs(0));

    let actions = core.handle(check_now("beta", secs(5)));

    assert_eq!(actions, vec![refused("beta", Refusal::Disabled)]);
}

#[test]
fn a_check_for_work_now_for_an_asleep_project_is_refused_and_probes_nothing() {
    let (mut core, _) = core_at(mid_morning_host(2, vec![project("alpha")]), secs(0));
    core.handle(reading("alpha", secs(1), 0));
    core.handle(fired(window("alpha"), hours(7)));
    assert!(core.status("alpha").unwrap().asleep);
    let due = core.status("alpha").unwrap().next_probe;

    let actions = core.handle(check_now("alpha", hours(8)));

    assert_eq!(actions, vec![refused("alpha", Refusal::Asleep)]);
    assert_eq!(core.status("alpha").unwrap().next_probe, due);
}

#[test]
fn a_check_for_work_now_for_a_project_whose_probes_are_refused_for_the_rate_limit_is_refused() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    // The refusal names no reset time, so only the flag tells it from a plain failure.
    core.handle(refused_probe("alpha", secs(1), None));
    let due = core.status("alpha").unwrap().next_probe;

    let actions = core.handle(check_now("alpha", secs(5)));

    assert_eq!(actions, vec![refused("alpha", Refusal::RateLimited)]);
    assert_eq!(core.status("alpha").unwrap().next_probe, due);
}

#[test]
fn a_check_for_work_now_after_a_plain_failure_or_a_reading_that_followed_a_refusal_is_accepted() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(refused_probe("alpha", secs(1), None));
    core.handle(failed_probe("alpha", secs(62)));

    let actions = core.handle(check_now("alpha", secs(70)));
    assert_eq!(actions[0], accepted("alpha"));
    assert!(actions.contains(&Action::Probe {
        project: "alpha".to_string()
    }));

    core.handle(refused_probe("alpha", secs(80), None));
    core.handle(Event::TimerFired {
        timer: Timer::Probe("alpha".to_string()),
        at: secs(1000),
    });
    core.handle(reading("alpha", secs(1001), 0));
    let actions = core.handle(check_now("alpha", secs(1002)));
    assert_eq!(actions[0], accepted("alpha"));
}

#[test]
fn a_check_for_work_now_for_a_project_held_for_another_cause_is_accepted_and_probes() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(reading("alpha", secs(1), 0));
    core.handle(held("alpha", "credentials", secs(2)));
    assert!(!core.status("alpha").unwrap().held.is_empty());

    let actions = core.handle(check_now("alpha", secs(5)));

    assert_eq!(
        actions,
        vec![
            accepted("alpha"),
            Action::Probe {
                project: "alpha".to_string()
            }
        ]
    );
}

#[test]
fn a_check_for_work_now_for_a_backing_off_project_is_accepted_and_probes() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    backing_off_alpha(&mut core, work_demand(10));
    assert!(core.status("alpha").unwrap().backing_off);

    let actions = core.handle(check_now("alpha", secs(40)));

    assert_eq!(actions[0], accepted("alpha"));
    assert!(actions.contains(&Action::Probe {
        project: "alpha".to_string()
    }));
}

fn try_again(target: &str, at: Duration) -> Event {
    request(requests::Kind::TryAgain, target, at)
}

fn try_again_request() -> Request {
    request_made(requests::Kind::TryAgain, "alpha")
}

#[test]
fn trying_again_for_a_backing_off_project_starts_its_trial_child_at_once() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    backing_off_alpha(&mut core, work_demand(10));

    let actions = core.handle(try_again("alpha", secs(100)));

    assert_eq!(starts(&actions).len(), 1);
    assert!(actions.contains(&request_accepted(try_again_request())));
    assert!(actions.contains(&trial_brought_forward("alpha", "request-1")));
    assert_eq!(core.status("alpha").unwrap().next_trial, None);
}

#[test]
fn trying_again_with_the_pool_full_starts_the_trial_when_a_slot_frees_before_the_wait_ends() {
    let (mut core, _) = core_at(config(1, vec![project("alpha"), project("beta")]), secs(0));
    backing_off_alpha(&mut core, work_demand(10));
    let beta = started(&core.handle(reading_of("beta", secs(31), work_demand(1))))[0];

    let actions = core.handle(try_again("alpha", secs(100)));

    assert_eq!(starts(&actions), vec![]);
    assert_eq!(
        actions
            .iter()
            .filter(|a| is_trial_brought_forward(a))
            .count(),
        1
    );
    let freed = ends(&mut core, beta, Ending::Complete, secs(150));
    assert_eq!(starts(&freed), vec![("alpha".to_string(), 0)]);
    assert!(core.status("alpha").unwrap().backing_off);
}

#[test]
fn trying_again_after_the_wait_has_ended_writes_no_trial_brought_forward() {
    let (mut core, _) = core_at(config(1, vec![project("alpha"), project("beta")]), secs(0));
    backing_off_alpha(&mut core, work_demand(10));
    let beta = started(&core.handle(reading_of("beta", secs(31), work_demand(1))))[0];
    assert_eq!(started(&core.handle(trial_fired(secs(330)))), vec![]);

    let actions = core.handle(try_again("alpha", secs(400)));

    assert_eq!(actions, vec![request_accepted(try_again_request())]);
    let freed = ends(&mut core, beta, Ending::Complete, secs(450));
    assert_eq!(starts(&freed), vec![("alpha".to_string(), 0)]);
}

#[test]
fn trying_again_at_the_very_moment_the_wait_ends_writes_no_trial_brought_forward() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    backing_off_alpha(&mut core, work_demand(10));
    assert_eq!(core.status("alpha").unwrap().next_trial, Some(secs(330)));

    let actions = core.handle(try_again("alpha", secs(330)));

    assert_eq!(actions, vec![request_accepted(try_again_request())]);
}

#[test]
fn trying_again_inside_the_retry_gap_starts_the_trial_when_the_retry_timer_fires() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    let mut next = started(&core.handle(reading_of("alpha", secs(1), work_demand(10))))[0];
    for at in [10, 20] {
        next = started(&ends(&mut core, next, Ending::Failed, secs(at)))[0];
    }
    core.handle(Event::ChildEndReported {
        child: next,
        end: end_as(Ending::Failed),
        at: secs(30),
    });
    core.handle(Event::ChildEnded {
        child: next,
        at: secs(30),
    });
    assert!(core.status("alpha").unwrap().backing_off);

    let actions = core.handle(try_again("alpha", secs(40)));

    assert_eq!(starts(&actions), vec![]);
    assert_eq!(
        actions
            .iter()
            .filter(|a| is_trial_brought_forward(a))
            .count(),
        1
    );
    let gap_over = core.handle(Event::TimerFired {
        timer: Timer::Retry("alpha".into()),
        at: secs(90),
    });
    assert_eq!(starts(&gap_over), vec![("alpha".to_string(), 0)]);
}
#[test]
fn a_failing_trial_brought_forward_doubles_the_wait_and_the_project_stays_backing_off() {
    let cfg = Config {
        backing_off_ceiling: secs(3600),
        ..config(3, vec![project("alpha")])
    };
    let (mut core, _) = core_at(cfg, secs(0));
    backing_off_alpha(&mut core, work_demand(10));
    let trial = started(&core.handle(try_again("alpha", secs(100))))[0];

    let failed = ends(&mut core, trial, Ending::Failed, secs(150));

    assert_eq!(
        trial_timers(&failed),
        vec![("alpha".to_string(), secs(750))]
    );
    assert_eq!(started(&failed), vec![]);
    assert_eq!(backing_off_ended_records(&failed), vec![]);
    let status = core.status("alpha").unwrap();
    assert!(status.backing_off);
    assert_eq!(status.next_trial, Some(secs(750)));
}

#[test]
fn trying_again_for_a_project_that_is_not_backing_off_is_refused() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(reading("alpha", secs(1), 0));

    let actions = core.handle(try_again("alpha", secs(5)));

    assert_eq!(actions.len(), 1);
    assert!(is_refusal(&actions[0], Refusal::NotBackingOff));
}

#[test]
fn trying_again_for_a_project_the_build_does_not_declare_or_a_disabled_one_is_refused() {
    let (mut core, _) = core_at(config(2, vec![project("alpha"), disabled("beta")]), secs(0));

    for (target, reason) in [
        ("nowhere", Refusal::NoSuchProject),
        ("beta", Refusal::Disabled),
    ] {
        let actions = core.handle(try_again(target, secs(5)));
        assert_eq!(actions.len(), 1);
        assert!(is_refusal(&actions[0], reason));
    }
}

#[test]
fn trying_again_for_an_asleep_project_is_refused_even_while_backing_off() {
    let (mut core, _) = core_at(mid_morning_host(2, vec![project("alpha")]), secs(0));
    backing_off_alpha(&mut core, work_demand(10));
    core.handle(fired(window("alpha"), hours(7)));
    assert!(core.status("alpha").unwrap().asleep);

    let actions = core.handle(try_again("alpha", hours(8)));

    assert_eq!(actions.len(), 1);
    assert!(is_refusal(&actions[0], Refusal::Asleep));
}

#[test]
fn trying_again_while_a_trial_runs_is_accepted_and_starts_nothing() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    backing_off_alpha(&mut core, work_demand(10));
    core.handle(trial_fired(secs(330)));

    let actions = core.handle(try_again("alpha", secs(340)));

    assert_eq!(actions, vec![request_accepted(try_again_request())]);
}

#[test]
fn an_abort_for_a_running_child_asks_that_child_and_no_other_to_abort() {
    let (mut core, _) = core_at(config(4, vec![project("alpha"), project("beta")]), secs(0));
    let alpha = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: alpha,
        at: secs(2),
    });
    let ba = core.handle(reading("beta", secs(2), 1));
    let beta = started(&ba)[0];
    assert_ne!(alpha, beta);

    let actions = core.handle(abort("child-alpha", Some(alpha), secs(3)));

    let Event::Request { request, .. } = abort("child-alpha", Some(alpha), secs(3)) else {
        unreachable!()
    };
    assert_eq!(
        actions,
        vec![
            request_accepted(request),
            Action::AbortChild { child: alpha },
        ]
    );
}

fn abort_refused(target: &str) -> Action {
    let Event::Request { request, .. } = abort(target, None, Duration::ZERO) else {
        unreachable!()
    };
    request_refused(request, Refusal::NoSuchChild)
}

#[test]
fn an_abort_for_an_ended_child_or_one_the_program_does_not_hold_is_refused() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let child = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    ends(&mut core, child, Ending::Complete, secs(2));

    let ended = core.handle(abort("child-alpha", Some(child), secs(3)));
    let unheld = core.handle(abort("child-alpha", None, secs(4)));

    assert_eq!(ended, vec![abort_refused("child-alpha")]);
    assert_eq!(unheld, vec![abort_refused("child-alpha")]);
}

/// `event`, a Request, made `age` ago.
fn aged(event: Event, age: Option<Duration>) -> Event {
    let Event::Request {
        request, child, at, ..
    } = event
    else {
        unreachable!("aged takes a Request")
    };
    Event::Request {
        request,
        child,
        age,
        at,
    }
}

fn stale_refusal(request: Request) -> Action {
    request_refused(request, Refusal::Stale)
}

#[test]
fn a_request_older_than_the_max_age_is_refused_as_stale_and_nothing_is_probed() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(reading("alpha", secs(1), 0));

    let actions = core.handle(aged(check_now("alpha", secs(2)), Some(secs(31))));

    assert_eq!(
        actions,
        vec![stale_refusal(request_made(
            requests::Kind::CheckNow,
            "alpha"
        ))]
    );
}

#[test]
fn a_request_exactly_the_max_age_old_is_not_stale() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(reading("alpha", secs(1), 0));

    let actions = core.handle(aged(check_now("alpha", secs(2)), Some(secs(30))));

    assert!(actions.contains(&accepted("alpha")));
    assert!(!actions.iter().any(|a| is_refusal(a, Refusal::Stale)));
}

#[test]
fn a_request_made_in_the_future_is_not_stale() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(reading("alpha", secs(1), 0));

    let actions = core.handle(aged(check_now("alpha", secs(2)), None));

    assert!(actions.contains(&accepted("alpha")));
    assert!(!actions.iter().any(|a| is_refusal(a, Refusal::Stale)));
}

#[test]
fn the_longest_age_is_the_cores_setting() {
    let short = Config {
        requests_max_age: secs(5),
        ..config(2, vec![project("alpha")])
    };
    let (mut core, _) = core_at(short, secs(0));
    core.handle(reading("alpha", secs(1), 0));

    let over = core.handle(aged(check_now("alpha", secs(2)), Some(secs(6))));
    let at_the_limit = core.handle(aged(check_now("alpha", secs(3)), Some(secs(5))));

    assert_eq!(
        over,
        vec![stale_refusal(request_made(
            requests::Kind::CheckNow,
            "alpha"
        ))]
    );
    assert!(at_the_limit.contains(&accepted("alpha")));
}

#[test]
fn a_stale_abort_is_refused_as_stale_not_as_no_such_child_and_aborts_nothing() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let child = started(&core.handle(reading("alpha", secs(1), 1)))[0];

    let held = core.handle(aged(
        abort("child-alpha", Some(child), secs(2)),
        Some(secs(31)),
    ));
    let unheld = core.handle(aged(abort("child-alpha", None, secs(3)), Some(secs(31))));

    let expected = vec![stale_refusal(request_made(
        requests::Kind::Abort,
        "child-alpha",
    ))];
    assert_eq!(held, expected);
    assert_eq!(unheld, expected);
}

#[test]
fn a_stale_check_now_for_an_unknown_project_is_refused_as_stale_not_as_no_such_project() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    let actions = core.handle(aged(check_now("nowhere", secs(1)), Some(secs(31))));

    assert_eq!(
        actions,
        vec![stale_refusal(request_made(
            requests::Kind::CheckNow,
            "nowhere"
        ))]
    );
}

#[test]
fn a_request_file_that_could_not_be_read_is_refused_as_unreadable() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    let actions = core.handle(Event::RequestUnreadable {
        request: "garbage-1".to_string(),
        at: secs(1),
    });

    assert_eq!(
        actions,
        vec![Action::Publish(Box::new(events::Event::RequestRefused {
            request: "garbage-1".to_string(),
            kind: None,
            target: None,
            origin: None,
            reason: Refusal::Unreadable.into(),
        }))]
    );
}

#[test]
fn an_aborted_childs_end_is_excused_and_leaves_its_projects_failure_count_alone() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let child = started(&core.handle(reading("alpha", secs(1), 1)))[0];
    let accepted = core.handle(abort("child-alpha", Some(child), secs(2)));
    assert!(accepted.contains(&Action::AbortChild { child }));

    ends(&mut core, child, Ending::Excused, secs(3));

    let status = core.status("alpha").unwrap();
    assert_eq!(status.failures, 0);
    assert!(!status.backing_off);
}

fn paused(project: &str, ends: Duration, at: Duration) -> Event {
    looked(project, Some(known_pause(ends)), at)
}

fn resumed(project: &str, at: Duration) -> Event {
    looked(project, None, at)
}

#[test]
fn a_paused_project_starts_no_child_from_a_reading_with_demand() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    core.handle(paused("alpha", secs(1000), secs(1)));

    let actions = core.handle(reading_of("alpha", secs(2), work_demand(2)));

    assert_eq!(starts(&actions), vec![]);
}

#[test]
fn a_paused_project_starts_no_research_or_recover_child_until_it_resumes() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    core.handle(paused("alpha", secs(1000), secs(1)));

    let actions = core.handle(reading_of(
        "alpha",
        secs(2),
        Demand {
            recover: 1,
            research: 1,
            work: 0,
            security: 0,
        },
    ));

    assert_eq!(kinds(&actions), vec![]);
    let resumed = core.handle(resumed("alpha", secs(10)));
    let started = claiming_each(&mut core, resumed, secs(11));
    assert_eq!(kinds(&started), vec![Kind::Recover, Kind::Research]);
}

#[test]
fn a_paused_project_is_not_probed_when_its_probe_timer_fires() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    core.handle(reading("alpha", secs(1), 0));
    core.handle(paused("alpha", secs(1000), secs(1)));

    let actions = core.handle(fired(Timer::Probe("alpha".into()), secs(61)));

    assert_eq!(actions, vec![]);
}

#[test]
fn a_paused_slowed_project_is_not_probed_early_for_a_slot_nobody_may_fill() {
    let (mut core, _) = core_at(config(1, vec![project("alpha"), project("beta")]), secs(0));
    let first = core.handle(reading("beta", secs(1), 1));
    let beta = started(&claiming_each(&mut core, first, secs(2)))[0];
    core.handle(reading("alpha", secs(100), 1));
    core.handle(paused("alpha", secs(5000), secs(110)));

    let actions = ends(&mut core, beta, Ending::Complete, secs(150));

    assert_eq!(probes(&actions), Vec::<String>::new());
}

#[test]
fn a_resume_probes_the_project_at_once() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    core.handle(reading("alpha", secs(1), 0));
    core.handle(paused("alpha", secs(1000), secs(2)));

    let actions = core.handle(resumed("alpha", secs(10)));

    assert_eq!(probes(&actions), ["alpha"]);
}

#[test]
fn a_resume_lets_the_project_start_a_child_from_the_demand_it_already_showed() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    core.handle(paused("alpha", secs(1000), secs(1)));
    core.handle(reading_of("alpha", secs(2), work_demand(2)));

    let actions = core.handle(resumed("alpha", secs(10)));

    assert_eq!(starts(&actions), vec![("alpha".to_string(), 0)]);
}

#[test]
fn a_paused_project_keeps_its_running_children_and_still_sweeps() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    let first = core.handle(reading_of("alpha", secs(1), work_demand(1)));
    let child = started(&claiming_each(&mut core, first, secs(2)))[0];
    core.handle(paused("alpha", secs(5000), secs(3)));

    let swept = core.handle(fired(Timer::Sweep("alpha".into()), secs(700)));
    let ended = ends(&mut core, child, Ending::Complete, secs(800));

    assert_eq!(sweeps(&swept), 1);
    assert_eq!(core.status("alpha").unwrap().running, 0);
    assert_eq!(starts(&ended), vec![]);
}

#[test]
fn a_paused_project_starts_no_trial_child_and_keeps_backing_off_through_the_pause() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    backing_off_alpha(&mut core, work_demand(10));
    core.handle(paused("alpha", secs(5000), secs(40)));

    let due = core.handle(trial_fired(secs(400)));

    assert_eq!(starts(&due), vec![]);
    assert!(core.status("alpha").unwrap().backing_off);
    let resumed = core.handle(resumed("alpha", secs(500)));
    assert_eq!(starts(&resumed), vec![("alpha".to_string(), 0)]);
    assert!(core.status("alpha").unwrap().backing_off);
}

#[test]
fn a_check_for_work_now_for_a_paused_project_is_refused_as_paused() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    core.handle(paused("alpha", secs(1000), secs(1)));

    let actions = core.handle(check_now("alpha", secs(5)));

    assert_eq!(actions, vec![refused("alpha", Refusal::Paused)]);
}

#[test]
fn trying_again_for_a_paused_backing_off_project_is_refused_as_paused() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    backing_off_alpha(&mut core, work_demand(10));
    core.handle(paused("alpha", secs(5000), secs(40)));

    let actions = core.handle(try_again("alpha", secs(100)));

    assert_eq!(
        actions,
        vec![request_refused(try_again_request(), Refusal::Paused)]
    );
}

#[test]
fn a_project_paused_at_the_start_is_not_probed_and_starts_nothing_until_it_resumes() {
    let pauses = BTreeMap::from([("alpha".to_string(), pause_until(secs(1000)))]);
    let (mut core, first) = Core::new_paused(
        config(3, vec![project("alpha"), project("beta")]),
        secs(0),
        Box::new(Fixed(0)),
        Vec::new(),
        &pauses,
    );
    let first = passing_builds(&mut core, first, secs(0));

    assert_eq!(probes(&first), ["beta"]);
    assert_eq!(
        starts(&core.handle(reading_of("alpha", secs(2), work_demand(1)))),
        vec![]
    );
    let actions = core.handle(resumed("alpha", secs(10)));
    assert_eq!(probes(&actions), ["alpha"]);
    assert_eq!(starts(&actions), vec![("alpha".to_string(), 0)]);
}

#[test]
fn a_paused_project_disabled_and_enabled_again_stays_paused_until_it_resumes() {
    // In production enabling only comes with a fresh start reading every pause via `new_paused`;
    // this is the in-run Core API case.
    let both = || config(3, vec![project("alpha"), project("beta")]);
    let (mut core, _) = core_at(both(), secs(0));
    core.handle(paused("alpha", secs(1000), secs(1)));
    configured(
        &mut core,
        config(3, vec![disabled("alpha"), project("beta")]),
        secs(2),
    );

    let enabled = configured(&mut core, both(), secs(3));

    assert!(!probes(&enabled).contains(&"alpha".to_string()));
    assert_eq!(
        starts(&core.handle(reading_of("alpha", secs(4), work_demand(1)))),
        vec![]
    );
    let actions = core.handle(resumed("alpha", secs(10)));
    assert_eq!(probes(&actions), ["alpha"]);
    assert_eq!(starts(&actions), vec![("alpha".to_string(), 0)]);
}

#[test]
fn a_project_whose_pause_ended_while_disabled_is_probed_when_enabled_again() {
    let both = || config(3, vec![project("alpha"), project("beta")]);
    let (mut core, _) = core_at(both(), secs(0));
    core.handle(paused("alpha", secs(1000), secs(1)));
    configured(
        &mut core,
        config(3, vec![disabled("alpha"), project("beta")]),
        secs(2),
    );

    let enabled = configured(&mut core, both(), secs(2000));

    assert!(probes(&enabled).contains(&"alpha".to_string()));
    assert!(enabled.contains(&remove_pause("alpha", &known_pause(secs(1000)))));
}

#[test]
fn a_project_removed_while_paused_and_declared_again_is_probed() {
    let both = || config(3, vec![project("alpha"), project("beta")]);
    let (mut core, _) = core_at(both(), secs(0));
    core.handle(paused("alpha", secs(1000), secs(1)));
    configured(
        &mut core,
        config(3, vec![disabled("alpha"), project("beta")]),
        secs(2),
    );
    configured(&mut core, config(3, vec![project("beta")]), secs(3));

    let enabled = configured(&mut core, both(), secs(4));

    assert!(probes(&enabled).contains(&"alpha".to_string()));
}

#[test]
fn a_paused_project_is_not_probed_when_starting_resumes_and_is_when_its_pause_ends_after() {
    let (mut core, _) = core_at(config(2, vec![project("alpha"), project("beta")]), secs(0));
    core.handle(paused("alpha", secs(1000), secs(1)));
    core.handle(stop_starting(2));

    let actions = core.handle(resume_starting(4));

    assert_eq!(probes(&actions), ["beta"]);
    assert_eq!(probes(&core.handle(resumed("alpha", secs(10)))), ["alpha"]);
}

#[test]
fn a_resume_while_starting_is_stopped_probes_the_project_once_starting_resumes() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(paused("alpha", secs(1000), secs(1)));
    core.handle(stop_starting(2));

    assert_eq!(
        probes(&core.handle(resumed("alpha", secs(3)))),
        Vec::<String>::new()
    );
    assert_eq!(probes(&core.handle(resume_starting(4))), ["alpha"]);
}

#[test]
fn a_project_resumed_while_asleep_is_probed_when_it_wakes_not_at_the_resume() {
    let sleeper = ProjectConfig {
        awake_window: daily(9, 17),
        ..project("alpha")
    };
    let config = Config {
        wall_origin: hours(10),
        ..config(1, vec![sleeper])
    };
    let (mut core, _) = core_at(config, secs(0));
    core.handle(fired(window("alpha"), hours(7)));
    assert!(core.status("alpha").unwrap().asleep);
    core.handle(paused("alpha", hours(20), hours(7)));

    let actions = core.handle(resumed("alpha", hours(8)));

    assert_eq!(probes(&actions), Vec::<String>::new());
}

#[test]
fn a_paused_project_waking_is_swept_but_not_probed_until_it_resumes() {
    let (mut core, _) = core_drawing(daytime_host(2, vec![project("alpha")]), secs(0), Fixed(0));
    core.handle(paused("alpha", hours(20), secs(1)));

    let woke = core.handle(fired(window("alpha"), hours(9)));

    assert!(!core.status("alpha").unwrap().asleep);
    assert_eq!(probes(&woke), Vec::<String>::new());
    assert_eq!(sweeps(&woke), 1);
    assert_eq!(probes(&core.handle(resumed("alpha", hours(10)))), ["alpha"]);
}

fn pause_end(project: &str) -> Timer {
    Timer::PauseEnd(project.to_string())
}

#[test]
fn a_backing_off_state_kept_through_a_pause_carries_on_when_the_pause_ends() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    backing_off_alpha(&mut core, work_demand(10));
    core.handle(paused("alpha", secs(5000), secs(40)));
    assert_eq!(starts(&core.handle(trial_fired(secs(400)))), vec![]);

    let early = core.handle(fired(pause_end("alpha"), secs(4000)));
    core.handle(fired(pause_end("alpha"), secs(5000)));
    let actions = core.handle(removed("alpha", Removal::Removed, secs(5000)));

    assert_eq!(early, vec![]);
    assert!(core.status("alpha").unwrap().backing_off);
    assert_eq!(starts(&actions), vec![("alpha".to_string(), 0)]);
}

fn stamp_of(ends: Duration) -> String {
    format!("ends-{}", ends.as_secs())
}

/// A pause read in full, as the Program reads a file `katabatic pause` wrote.
fn known_pause(ends: Duration) -> Pause {
    Pause {
        ends,
        ends_stamp: stamp_of(ends),
        made: Some("made-1".to_string()),
        origin: Some(Origin::Cli {
            user: "tester".to_string(),
        }),
    }
}

/// A pause this build could read the end of but not the rest.
fn partial_pause(ends: Duration) -> Pause {
    Pause {
        ends,
        ends_stamp: stamp_of(ends),
        made: None,
        origin: None,
    }
}

fn looked(project: &str, pause: Option<Pause>, at: Duration) -> Event {
    Event::PauseLooked {
        project: project.to_string(),
        pause,
        at,
    }
}

fn removed(project: &str, removal: Removal, at: Duration) -> Event {
    Event::PauseRemoved {
        project: project.to_string(),
        removal,
        at,
    }
}

fn pause_published(project: &str, pause: &Pause) -> Action {
    publish(events::Event::Paused {
        project: project.to_string(),
        made: pause.made.clone(),
        origin: pause.origin.clone().map(Into::into),
        ends: pause.ends_stamp.clone(),
    })
}

fn resume_published(project: &str) -> Action {
    publish(events::Event::Resumed {
        project: project.to_string(),
    })
}

fn expiry_published(project: &str, pause: &Pause) -> Action {
    publish(events::Event::PauseExpired {
        project: project.to_string(),
        ends: pause.ends_stamp.clone(),
    })
}

fn pause_end_set(project: &str, at: Duration) -> Action {
    Action::SetTimer {
        timer: pause_end(project),
        at,
    }
}

fn remove_pause(project: &str, pause: &Pause) -> Action {
    Action::RemovePause {
        project: project.to_string(),
        pause: pause.clone(),
    }
}

fn pause_stuck(project: &str, error: &str) -> Action {
    Action::PauseStuck {
        project: project.to_string(),
        error: error.to_string(),
    }
}

/// What the core published of a pause: its start, its lifting and its end.
fn pause_events(actions: &[Action]) -> Vec<events::Event> {
    published(actions)
        .into_iter()
        .filter(|e| {
            matches!(
                e,
                events::Event::Paused { .. }
                    | events::Event::Resumed { .. }
                    | events::Event::PauseExpired { .. }
            )
        })
        .collect()
}

fn stuck_reports(actions: &[Action]) -> Vec<&Action> {
    actions
        .iter()
        .filter(|a| matches!(a, Action::PauseStuck { .. }))
        .collect()
}

/// A core whose `alpha` has been looked at once, finding `pause`, and has Demand for two Children.
fn alpha_paused_by(pause: &Pause) -> Core {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    core.handle(looked("alpha", Some(pause.clone()), secs(1)));
    core.handle(reading_of("alpha", secs(2), work_demand(2)));
    core
}

#[test]
fn a_look_finding_a_pause_in_force_publishes_it_once_holds_the_project_and_sets_the_end_timer() {
    let pause = known_pause(secs(1000));
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    core.handle(reading("alpha", secs(1), 0));

    let found = core.handle(looked("alpha", Some(pause.clone()), secs(2)));

    assert_eq!(
        pause_events(&found),
        published(&[pause_published("alpha", &pause)])
    );
    assert!(found.contains(&pause_end_set("alpha", secs(1000))));
    assert_eq!(core.status("alpha").unwrap().pause, Some(pause.clone()));
    assert_eq!(
        starts(&core.handle(reading_of("alpha", secs(3), work_demand(2)))),
        vec![]
    );
    assert_eq!(
        core.handle(fired(Timer::Probe("alpha".into()), secs(61))),
        vec![]
    );
    let again = core.handle(looked("alpha", Some(pause), secs(70)));
    assert_eq!(pause_events(&again), vec![]);
}

#[test]
fn a_pause_found_by_a_look_holds_back_every_kind_of_child_until_it_is_lifted() {
    let pause = known_pause(secs(1000));
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    let found = core.handle(looked("alpha", Some(pause.clone()), secs(1)));

    let held = core.handle(reading_of(
        "alpha",
        secs(2),
        Demand {
            recover: 1,
            research: 1,
            work: 0,
            security: 0,
        },
    ));

    assert!(found.contains(&pause_published("alpha", &pause)));
    assert_eq!(kinds(&held), vec![]);
    let lifted = core.handle(looked("alpha", None, secs(10)));
    assert!(lifted.contains(&resume_published("alpha")));
    let started = claiming_each(&mut core, lifted, secs(11));
    assert_eq!(kinds(&started), vec![Kind::Recover, Kind::Research]);
}

#[test]
fn a_pause_found_by_a_look_made_from_the_dashboard_is_published_with_that_origin() {
    let pause = Pause {
        origin: Some(Origin::Dashboard),
        ..known_pause(secs(1000))
    };
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));

    let found = core.handle(looked("alpha", Some(pause.clone()), secs(1)));

    assert_eq!(
        pause_events(&found),
        published(&[pause_published("alpha", &pause)])
    );
    assert!(matches!(
        pause_events(&found)[..],
        [events::Event::Paused {
            origin: Some(_),
            ..
        }]
    ));
}

#[test]
fn a_paused_project_with_demand_frees_its_slots_to_another_as_its_children_end() {
    let (mut core, _) = core_at(config(2, vec![project("alpha"), project("beta")]), secs(0));
    let first = core.handle(reading_of("alpha", secs(1), work_demand(6)));
    let children = started(&claiming_each(&mut core, first, secs(2)));
    assert_eq!(children.len(), 2);
    core.handle(reading_of("beta", secs(10), work_demand(6)));
    let found = core.handle(looked("alpha", Some(known_pause(secs(5000))), secs(20)));

    let freed = ends(&mut core, children[0], Ending::Complete, secs(30));

    assert!(found.contains(&pause_published("alpha", &known_pause(secs(5000)))));
    assert_eq!(starts(&freed), vec![("beta".to_string(), 0)]);
    let resumed = core.handle(looked("alpha", None, secs(40)));
    assert!(resumed.contains(&resume_published("alpha")));
}

#[test]
fn a_look_finding_a_pause_replacing_the_held_one_publishes_the_new_pause_and_moves_the_timer() {
    let old = known_pause(secs(1000));
    let new = known_pause(secs(3000));
    let mut core = alpha_paused_by(&old);

    let replaced = core.handle(looked("alpha", Some(new.clone()), secs(3)));

    assert_eq!(
        pause_events(&replaced),
        published(&[pause_published("alpha", &new)])
    );
    assert!(replaced.contains(&pause_end_set("alpha", secs(3000))));
    assert_eq!(core.status("alpha").unwrap().pause, Some(new.clone()));
    assert_eq!(core.handle(fired(pause_end("alpha"), secs(1000))), vec![]);
    let at_new_end = core.handle(fired(pause_end("alpha"), secs(3000)));
    assert_eq!(at_new_end, vec![remove_pause("alpha", &new)]);
}

#[test]
fn a_look_finding_an_earlier_end_replacing_the_held_pause_moves_the_timer_and_the_old_timer_does_nothing()
 {
    let old = known_pause(secs(3000));
    let new = known_pause(secs(1000));
    let mut core = alpha_paused_by(&old);

    let replaced = core.handle(looked("alpha", Some(new.clone()), secs(3)));

    assert_eq!(
        pause_events(&replaced),
        published(&[pause_published("alpha", &new)])
    );
    assert!(replaced.contains(&pause_end_set("alpha", secs(1000))));
    let at_new_end = core.handle(fired(pause_end("alpha"), secs(1000)));
    assert_eq!(at_new_end, vec![remove_pause("alpha", &new)]);
    let outcome = core.handle(removed("alpha", Removal::Removed, secs(1000)));
    assert_eq!(
        pause_events(&outcome),
        published(&[expiry_published("alpha", &new)])
    );
    assert_eq!(core.handle(fired(pause_end("alpha"), secs(3000))), vec![]);
}

#[test]
fn a_look_finding_the_same_end_made_by_someone_else_publishes_a_new_pause() {
    let old = known_pause(secs(1000));
    let new = Pause {
        made: Some("made-2".to_string()),
        origin: Some(Origin::Dashboard),
        ..old.clone()
    };
    let mut core = alpha_paused_by(&old);

    let replaced = core.handle(looked("alpha", Some(new.clone()), secs(3)));

    assert_eq!(
        pause_events(&replaced),
        published(&[pause_published("alpha", &new)])
    );
    assert_eq!(core.status("alpha").unwrap().pause, Some(new));
}

#[test]
fn a_look_finding_no_pause_while_one_is_held_publishes_resumed_and_lets_the_project_start() {
    let pause = known_pause(secs(1000));
    let mut core = alpha_paused_by(&pause);

    let lifted = core.handle(looked("alpha", None, secs(10)));

    assert_eq!(
        pause_events(&lifted),
        published(&[resume_published("alpha")])
    );
    assert_eq!(probes(&lifted), ["alpha"]);
    assert_eq!(starts(&lifted), vec![("alpha".to_string(), 0)]);
    assert_eq!(core.status("alpha").unwrap().pause, None);
    assert_eq!(core.handle(fired(pause_end("alpha"), secs(1000))), vec![]);
}

#[test]
fn a_look_finding_no_pause_when_none_is_held_does_nothing() {
    let pause = known_pause(secs(1000));
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));

    let nothing = core.handle(looked("alpha", None, secs(1)));
    let found = core.handle(looked("alpha", Some(pause.clone()), secs(2)));

    assert_eq!(nothing, vec![]);
    assert_eq!(
        pause_events(&found),
        published(&[pause_published("alpha", &pause)])
    );
}

#[test]
fn a_look_for_a_project_the_core_does_not_know_does_nothing() {
    let pause = known_pause(secs(1000));
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));

    let ghost = core.handle(looked("ghost", Some(pause.clone()), secs(1)));
    let known = core.handle(looked("alpha", Some(pause.clone()), secs(2)));

    assert_eq!(ghost, vec![]);
    assert!(core.status("ghost").is_none());
    assert!(known.contains(&pause_published("alpha", &pause)));
}

#[test]
fn a_pause_end_timer_firing_before_the_end_does_nothing() {
    let pause = known_pause(secs(1000));
    let mut core = alpha_paused_by(&pause);

    let early = core.handle(fired(pause_end("alpha"), secs(999)));
    let at_end = core.handle(fired(pause_end("alpha"), secs(1000)));

    assert_eq!(early, vec![]);
    assert_eq!(at_end, vec![remove_pause("alpha", &pause)]);
}

#[test]
fn a_pause_reaching_its_end_is_removed_then_expired_with_its_own_end_and_the_project_starts() {
    let pause = known_pause(secs(1000));
    let mut core = alpha_paused_by(&pause);

    let due = core.handle(fired(pause_end("alpha"), secs(1000)));

    assert_eq!(due, vec![remove_pause("alpha", &pause)]);
    assert_eq!(
        core.handle(check_now("alpha", secs(1001))),
        vec![refused("alpha", Refusal::Paused)]
    );
    assert_eq!(core.status("alpha").unwrap().pause, Some(pause.clone()));
    let outcome = core.handle(removed("alpha", Removal::Removed, secs(1002)));
    assert_eq!(
        pause_events(&outcome),
        published(&[expiry_published("alpha", &pause)])
    );
    assert_eq!(probes(&outcome), ["alpha"]);
    assert_eq!(starts(&outcome), vec![("alpha".to_string(), 0)]);
    assert_eq!(core.status("alpha").unwrap().pause, None);
}

#[test]
fn a_pause_end_timer_firing_late_still_removes_the_held_pause() {
    let pause = known_pause(secs(1000));
    let mut core = alpha_paused_by(&pause);

    let due = core.handle(fired(pause_end("alpha"), secs(1400)));

    assert_eq!(due, vec![remove_pause("alpha", &pause)]);
}

#[test]
fn a_pause_already_gone_at_its_end_is_recorded_as_resumed_not_expired() {
    let pause = known_pause(secs(1000));
    let mut core = alpha_paused_by(&pause);
    core.handle(fired(pause_end("alpha"), secs(1000)));

    let outcome = core.handle(removed("alpha", Removal::Left(None), secs(1000)));

    assert_eq!(
        pause_events(&outcome),
        published(&[resume_published("alpha")])
    );
    assert_eq!(probes(&outcome), ["alpha"]);
    assert_eq!(starts(&outcome), vec![("alpha".to_string(), 0)]);
    assert_eq!(core.status("alpha").unwrap().pause, None);
}

#[test]
fn a_pause_replaced_before_its_removal_is_taken_up_as_a_new_pause_and_not_expired() {
    let old = known_pause(secs(1000));
    let new = known_pause(secs(3600));
    let mut core = alpha_paused_by(&old);
    core.handle(fired(pause_end("alpha"), secs(1000)));

    let outcome = core.handle(removed(
        "alpha",
        Removal::Left(Some(new.clone())),
        secs(1000),
    ));

    assert_eq!(
        pause_events(&outcome),
        published(&[pause_published("alpha", &new)])
    );
    assert!(outcome.contains(&pause_end_set("alpha", secs(3600))));
    assert_eq!(starts(&outcome), vec![]);
    assert_eq!(core.status("alpha").unwrap().pause, Some(new.clone()));
    let due = core.handle(fired(pause_end("alpha"), secs(3600)));
    assert_eq!(due, vec![remove_pause("alpha", &new)]);
}

#[test]
fn a_pause_replaced_by_one_already_ended_is_asked_to_be_removed_in_turn() {
    let old = known_pause(secs(1000));
    let other = known_pause(secs(900));
    let mut core = alpha_paused_by(&old);
    core.handle(fired(pause_end("alpha"), secs(1000)));

    let outcome = core.handle(removed(
        "alpha",
        Removal::Left(Some(other.clone())),
        secs(1000),
    ));

    assert_eq!(outcome, vec![remove_pause("alpha", &other)]);
    let done = core.handle(removed("alpha", Removal::Removed, secs(1001)));
    assert_eq!(
        pause_events(&done),
        published(&[expiry_published("alpha", &other)])
    );
    assert_eq!(starts(&done), vec![("alpha".to_string(), 0)]);
}

#[test]
fn an_ended_pause_that_cannot_be_removed_is_reported_once_and_the_project_runs() {
    let pause = known_pause(secs(1000));
    let mut core = alpha_paused_by(&pause);
    core.handle(fired(pause_end("alpha"), secs(1000)));

    let failed = core.handle(removed(
        "alpha",
        Removal::Failed("denied".into()),
        secs(1000),
    ));

    assert_eq!(stuck_reports(&failed), [&pause_stuck("alpha", "denied")]);
    assert_eq!(pause_events(&failed), vec![]);
    assert_eq!(probes(&failed), ["alpha"]);
    assert_eq!(starts(&failed), vec![("alpha".to_string(), 0)]);
    assert_eq!(core.status("alpha").unwrap().pause, None);

    let again = core.handle(looked("alpha", Some(pause.clone()), secs(1060)));
    assert_eq!(again, vec![remove_pause("alpha", &pause)]);
    let failed_again = core.handle(removed(
        "alpha",
        Removal::Failed("denied".into()),
        secs(1060),
    ));
    assert_eq!(stuck_reports(&failed_again), Vec::<&Action>::new());
    let third = core.handle(looked("alpha", Some(pause.clone()), secs(1120)));
    assert_eq!(third, vec![remove_pause("alpha", &pause)]);
}

#[test]
fn a_removal_that_works_lets_a_later_failure_be_reported_again() {
    let first = known_pause(secs(1000));
    let second = known_pause(secs(2000));
    let mut core = alpha_paused_by(&first);
    core.handle(fired(pause_end("alpha"), secs(1000)));
    let failed = core.handle(removed(
        "alpha",
        Removal::Failed("denied".into()),
        secs(1000),
    ));
    assert_eq!(stuck_reports(&failed), [&pause_stuck("alpha", "denied")]);
    core.handle(looked("alpha", Some(first.clone()), secs(1060)));
    core.handle(removed("alpha", Removal::Removed, secs(1060)));
    core.handle(looked("alpha", Some(second.clone()), secs(1100)));
    core.handle(fired(pause_end("alpha"), secs(2000)));

    let failed = core.handle(removed(
        "alpha",
        Removal::Failed("denied".into()),
        secs(2000),
    ));

    assert_eq!(stuck_reports(&failed), [&pause_stuck("alpha", "denied")]);
}

#[test]
fn a_look_finding_no_pause_lets_a_later_failure_be_reported_again() {
    let pause = known_pause(secs(1000));
    let mut core = alpha_paused_by(&pause);
    core.handle(fired(pause_end("alpha"), secs(1000)));
    let failed = core.handle(removed(
        "alpha",
        Removal::Failed("denied".into()),
        secs(1000),
    ));
    assert_eq!(stuck_reports(&failed), [&pause_stuck("alpha", "denied")]);
    core.handle(looked("alpha", None, secs(1060)));
    let found = core.handle(looked("alpha", Some(pause.clone()), secs(1120)));
    assert_eq!(found, vec![remove_pause("alpha", &pause)]);

    let failed = core.handle(removed(
        "alpha",
        Removal::Failed("denied".into()),
        secs(1120),
    ));

    assert_eq!(stuck_reports(&failed), [&pause_stuck("alpha", "denied")]);
}

#[test]
fn a_project_disabled_and_enabled_again_has_its_stuck_pause_reported_again() {
    let pause = known_pause(secs(1000));
    let mut core = alpha_paused_by(&pause);
    core.handle(fired(pause_end("alpha"), secs(1000)));
    let failed = core.handle(removed(
        "alpha",
        Removal::Failed("denied".into()),
        secs(1000),
    ));
    assert_eq!(stuck_reports(&failed), [&pause_stuck("alpha", "denied")]);
    configured(&mut core, config(3, vec![disabled("alpha")]), secs(1030));
    configured(&mut core, config(3, vec![project("alpha")]), secs(1060));
    let found = core.handle(looked("alpha", Some(pause.clone()), secs(1090)));
    assert_eq!(found, vec![remove_pause("alpha", &pause)]);

    let failed = core.handle(removed(
        "alpha",
        Removal::Failed("denied".into()),
        secs(1090),
    ));

    assert_eq!(stuck_reports(&failed), [&pause_stuck("alpha", "denied")]);
}

#[test]
fn a_look_while_a_removal_is_awaited_is_not_taken_and_the_timer_asks_nothing_more() {
    let pause = known_pause(secs(1000));
    let mut core = alpha_paused_by(&pause);
    let due = core.handle(fired(pause_end("alpha"), secs(1000)));
    assert_eq!(due, vec![remove_pause("alpha", &pause)]);

    let gone = core.handle(looked("alpha", None, secs(1000)));
    let again = core.handle(fired(pause_end("alpha"), secs(1001)));

    assert_eq!(pause_events(&gone), vec![]);
    assert_eq!(again, vec![]);
    let outcome = core.handle(removed("alpha", Removal::Removed, secs(1002)));
    assert_eq!(
        pause_events(&outcome),
        published(&[expiry_published("alpha", &pause)])
    );
}

#[test]
fn a_look_finding_an_ended_pause_not_held_asks_to_remove_it_and_publishes_no_pause() {
    let ended = known_pause(secs(50));
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));

    let found = core.handle(looked("alpha", Some(ended.clone()), secs(100)));

    assert_eq!(found, vec![remove_pause("alpha", &ended)]);
    let outcome = core.handle(removed("alpha", Removal::Removed, secs(100)));
    assert_eq!(
        pause_events(&outcome),
        published(&[expiry_published("alpha", &ended)])
    );
}

#[test]
fn a_look_finding_an_ended_pause_in_place_of_the_held_one_expires_the_ended_one_and_publishes_no_pause()
 {
    let held = known_pause(secs(3000));
    let ended = known_pause(secs(50));
    let mut core = alpha_paused_by(&held);

    let found = core.handle(looked("alpha", Some(ended.clone()), secs(100)));

    assert!(found.contains(&remove_pause("alpha", &ended)));
    assert_eq!(pause_events(&found), vec![]);
    let outcome = core.handle(removed("alpha", Removal::Removed, secs(100)));
    assert_eq!(
        pause_events(&outcome),
        published(&[expiry_published("alpha", &ended)])
    );
    assert_eq!(probes(&outcome), ["alpha"]);
    assert_eq!(starts(&outcome), vec![("alpha".to_string(), 0)]);
}

#[test]
fn a_partial_pause_is_honoured_until_its_end_and_shows_only_its_end() {
    let pause = partial_pause(secs(1000));
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));

    let found = core.handle(looked("alpha", Some(pause.clone()), secs(1)));

    assert_eq!(
        pause_events(&found),
        published(&[publish(events::Event::Paused {
            project: "alpha".to_string(),
            made: None,
            origin: None,
            ends: stamp_of(secs(1000)),
        })])
    );
    assert!(found.contains(&pause_end_set("alpha", secs(1000))));
    assert_eq!(
        starts(&core.handle(reading_of("alpha", secs(2), work_demand(1)))),
        vec![]
    );
    assert_eq!(core.status("alpha").unwrap().pause, Some(pause.clone()));
    let due = core.handle(fired(pause_end("alpha"), secs(1000)));
    assert_eq!(due, vec![remove_pause("alpha", &pause)]);
}

#[test]
fn a_pause_in_force_at_the_start_is_held_silently_and_is_not_published_by_the_first_look() {
    let pause = known_pause(secs(1000));
    let pauses = BTreeMap::from([("alpha".to_string(), pause.clone())]);
    let (mut core, first) = Core::new_paused(
        config(3, vec![project("alpha"), project("beta")]),
        secs(0),
        Box::new(Fixed(0)),
        Vec::new(),
        &pauses,
    );
    let first = passing_builds(&mut core, first, secs(0));

    assert_eq!(probes(&first), ["beta"]);
    assert_eq!(pause_events(&first), vec![]);
    assert!(first.contains(&pause_end_set("alpha", secs(1000))));
    assert_eq!(core.status("alpha").unwrap().pause, Some(pause.clone()));
    assert_eq!(
        starts(&core.handle(reading_of("alpha", secs(2), work_demand(1)))),
        vec![]
    );
    let look = core.handle(looked("alpha", Some(pause.clone()), secs(5)));
    assert_eq!(pause_events(&look), vec![]);
    let due = core.handle(fired(pause_end("alpha"), secs(1000)));
    assert_eq!(due, vec![remove_pause("alpha", &pause)]);
}

#[test]
fn a_pause_in_force_at_the_start_that_is_gone_at_the_first_look_is_recorded_as_resumed() {
    let pause = known_pause(secs(1000));
    let pauses = BTreeMap::from([("alpha".to_string(), pause.clone())]);
    let (mut core, first) = Core::new_paused(
        config(3, vec![project("alpha")]),
        secs(0),
        Box::new(Fixed(0)),
        Vec::new(),
        &pauses,
    );
    passing_builds(&mut core, first, secs(0));

    let lifted = core.handle(looked("alpha", None, secs(5)));

    assert_eq!(
        pause_events(&lifted),
        published(&[resume_published("alpha")])
    );
    assert_eq!(probes(&lifted), ["alpha"]);
}

#[test]
fn a_pause_ended_before_the_start_is_asked_to_be_removed_and_the_project_starts_as_if_never_paused()
{
    let pause = known_pause(secs(5));
    let pauses = BTreeMap::from([("alpha".to_string(), pause.clone())]);
    let (mut core, first) = Core::new_paused(
        config(3, vec![project("alpha")]),
        secs(10),
        Box::new(Fixed(0)),
        Vec::new(),
        &pauses,
    );
    let first = passing_builds(&mut core, first, secs(10));

    assert!(first.contains(&remove_pause("alpha", &pause)));
    assert_eq!(probes(&first), ["alpha"]);
    assert_eq!(pause_events(&first), vec![]);
    assert_eq!(core.status("alpha").unwrap().pause, None);
    let outcome = core.handle(removed("alpha", Removal::Removed, secs(10)));
    assert_eq!(
        pause_events(&outcome),
        published(&[expiry_published("alpha", &pause)])
    );
}

#[test]
fn the_status_shows_a_projects_pause_while_it_lasts_and_not_after() {
    let pause = known_pause(secs(1000));
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    assert_eq!(core.status("alpha").unwrap().pause, None);

    core.handle(looked("alpha", Some(pause.clone()), secs(1)));
    assert_eq!(core.status("alpha").unwrap().pause, Some(pause));

    core.handle(looked("alpha", None, secs(2)));
    assert_eq!(core.status("alpha").unwrap().pause, None);
}

fn json_of(event: &events::Event) -> String {
    serde_json::to_string(event).unwrap()
}

/// The one Hold event published when `demo` first reads an untraced issue "8" as of `directory`.
fn demo_held_json(directory: StateDirectory) -> String {
    let (mut core, _) = core_at(config(2, vec![project("demo")]), secs(0));
    core.handle(state_directory("demo", directory, secs(0)));
    let actions = core.handle(reading_with(
        "demo",
        secs(1),
        1,
        vec![(Kind::Work, untraced(&["8"]))],
    ));
    let held = holds(&actions);
    assert_eq!(held.len(), 1);
    json_of(&held[0])
}

#[test]
fn a_hold_with_another_history_and_no_stamp_has_no_stamp_time() {
    assert_eq!(
        demo_held_json(StateDirectory::Unstamped),
        r#"{"event":"held","project":"demo","cause":"foreign-claim","issues":[{"kind":"work","issue":"8"}],"history":"not-katabatic"}"#
    );
}

#[test]
fn a_hold_with_another_history_gives_the_stamp_time_when_there_is_one() {
    assert_eq!(
        demo_held_json(StateDirectory::Stamped {
            at_unix: 1_700_000_000
        }),
        r#"{"event":"held","project":"demo","cause":"foreign-claim","issues":[{"kind":"work","issue":"8"}],"history":"not-katabatic","stampedAt":"2023-11-14T22:13:20Z"}"#
    );
}

#[test]
fn a_stamp_too_large_to_be_a_time_gives_no_stamp_time() {
    let cause = katabatic::schedule::foreign_claim_cause(
        [],
        ForeignClaimHistory::Other {
            stamped_at_unix: Some(u64::MAX),
        },
    );
    let events::HeldCause::ForeignClaim { stamped_at, .. } = cause else {
        panic!("not a foreign-claim cause");
    };
    assert_eq!(stamped_at, None);
}

#[test]
fn a_hold_begun_in_a_fresh_state_directory_says_it_was_already_in_progress() {
    assert_eq!(
        demo_held_json(StateDirectory::Created {
            stamped_at_unix: 1_700_000_000
        }),
        r#"{"event":"held","project":"demo","cause":"foreign-claim","issues":[{"kind":"work","issue":"8"}],"history":"already-in-progress"}"#
    );
}

#[test]
fn a_foreign_claim_change_and_end_name_every_issue_with_its_kind() {
    let (mut core, _) = core_at(config(2, vec![project("demo")]), secs(0));
    core.handle(reading_with(
        "demo",
        secs(1),
        1,
        vec![(Kind::Work, untraced(&["9"]))],
    ));

    let changed = core.handle(reading_with(
        "demo",
        secs(2),
        1,
        vec![
            (Kind::Research, untraced(&["7"])),
            (Kind::Work, untraced(&["9"])),
        ],
    ));
    let ended = core.handle(reading_with("demo", secs(3), 1, vec![]));

    assert_eq!(
        holds(&changed).iter().map(json_of).collect::<Vec<_>>(),
        [
            r#"{"event":"foreign-claims-changed","project":"demo","issues":[{"kind":"research","issue":"7"},{"kind":"work","issue":"9"}]}"#
        ]
    );
    assert_eq!(
        holds(&ended).iter().map(json_of).collect::<Vec<_>>(),
        [
            r#"{"event":"hold-ended","project":"demo","cause":"foreign-claim","issues":[{"kind":"research","issue":"7"},{"kind":"work","issue":"9"}]}"#
        ]
    );
}

#[test]
fn a_runtime_hold_and_its_end_publish_the_reason_escaped_for_one_line() {
    let (mut core, _) = unchecked(config(2, vec![project("alpha")]), secs(0));

    let failed = core.handle(runtime_checked(
        "alpha",
        failed_check("no docker\n\u{1b}[31m"),
        secs(1),
    ));
    let passed = core.handle(runtime_checked(
        "alpha",
        RuntimeCheckResult::Passed,
        secs(2),
    ));

    assert_eq!(
        published(&failed).iter().map(json_of).collect::<Vec<_>>(),
        [
            r#"{"event":"held","project":"alpha","cause":"runtime","reason":"no docker\\n\\u{1b}[31m"}"#
        ]
    );
    assert!(passed.contains(&runtime_hold_ended("alpha", r"no docker\n\u{1b}[31m")));
}

fn sweep_failed_with_output(project: &str, at: u64, output: &str) -> Event {
    Event::SweepFailed {
        project: project.to_string(),
        at: secs(at),
        output: Some(output.to_string()),
    }
}

fn swept(project: &str, at: u64) -> Event {
    Event::Swept {
        project: project.to_string(),
        at: secs(at),
    }
}

fn sweep_failed_published(output: Option<&str>) -> events::Event {
    events::Event::SweepFailed {
        project: "alpha".to_string(),
        output: output.map(str::to_string),
    }
}

fn sweep_recovered_published() -> events::Event {
    events::Event::SweepRecovered {
        project: "alpha".to_string(),
    }
}

#[test]
fn a_sweep_that_keeps_failing_is_published_once_until_it_recovers() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let mut written = Vec::new();

    written.extend(probe_events(&core.handle(sweep_failed("alpha", 610))));
    written.extend(probe_events(&core.handle(sweep_failed("alpha", 1210))));
    written.extend(probe_events(&core.handle(swept("alpha", 1810))));
    written.extend(probe_events(&core.handle(swept("alpha", 2410))));
    written.extend(probe_events(&core.handle(sweep_failed("alpha", 3010))));

    assert_eq!(
        written,
        vec![
            sweep_failed_published(None),
            sweep_recovered_published(),
            sweep_failed_published(None),
        ]
    );
}

#[test]
fn a_failed_sweep_publishes_the_kept_output() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    let actions = core.handle(sweep_failed_with_output(
        "alpha",
        610,
        "/state/alpha/sweep.log",
    ));

    assert_eq!(
        probe_events(&actions),
        vec![sweep_failed_published(Some("/state/alpha/sweep.log"))]
    );
}

fn reload(core: &mut Core, projects: Vec<ProjectConfig>, at: u64) {
    core.handle(Event::Configured {
        config: config(2, projects),
        at: secs(at),
    });
}

#[test]
fn a_failing_period_survives_a_reload_that_disables_the_project() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let failed = core.handle(failed_probe("alpha", secs(10)));

    reload(&mut core, vec![disabled("alpha")], 20);
    assert!(core.probe_failed("alpha"));
    reload(&mut core, vec![project("alpha")], 30);
    let recovered = answered(&mut core, "alpha", secs(40));

    assert_eq!(
        probe_events(&failed),
        vec![probe_failed_published("undecodable")]
    );
    assert_eq!(probe_events(&recovered), vec![probe_recovered_published()]);
}

#[test]
fn a_failing_sweep_survives_a_reload_that_disables_the_project() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let failed = core.handle(sweep_failed("alpha", 610));

    reload(&mut core, vec![disabled("alpha")], 620);
    reload(&mut core, vec![project("alpha")], 630);
    let recovered = core.handle(swept("alpha", 640));

    assert_eq!(probe_events(&failed), vec![sweep_failed_published(None)]);
    assert_eq!(probe_events(&recovered), vec![sweep_recovered_published()]);
}

#[test]
fn a_probe_failure_for_a_project_the_core_does_not_schedule_is_still_published() {
    let (mut core, _) = core_at(config(2, vec![disabled("alpha")]), secs(0));

    let first = core.handle(failed_probe("alpha", secs(10)));
    let repeat = core.handle(failed_probe("alpha", secs(70)));

    assert_eq!(
        probe_events(&first),
        vec![probe_failed_published("undecodable")]
    );
    assert_eq!(probe_events(&repeat), vec![]);
    assert!(core.probe_failed("alpha"));
}

#[test]
fn a_probe_failure_for_a_project_a_reload_disabled_is_still_published() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    reload(&mut core, vec![disabled("alpha")], 5);

    let first = core.handle(failed_probe("alpha", secs(10)));
    let repeat = core.handle(failed_probe("alpha", secs(70)));
    let recovered = answered(&mut core, "alpha", secs(130));

    assert_eq!(
        probe_events(&first),
        vec![probe_failed_published("undecodable")]
    );
    assert_eq!(probe_events(&repeat), vec![]);
    assert_eq!(probe_events(&recovered), vec![probe_recovered_published()]);
}

#[test]
fn a_probe_refusal_for_a_project_the_core_does_not_schedule_is_still_published() {
    let (mut core, _) = core_at(config(2, vec![project("beta")]), secs(0));

    let first = core.handle(refused_probe("alpha", secs(10), None));
    let repeat = core.handle(refused_probe("alpha", secs(70), None));

    assert_eq!(probe_events(&first), vec![probe_rate_limited_published()]);
    assert_eq!(probe_events(&repeat), vec![]);
}

#[test]
fn a_sweep_result_for_a_project_the_core_does_not_schedule_is_still_published() {
    let (mut core, _) = core_at(config(2, vec![disabled("alpha")]), secs(0));

    let failed = core.handle(sweep_failed("alpha", 610));
    let repeat = core.handle(sweep_failed("alpha", 1210));
    let recovered = core.handle(swept("alpha", 1810));

    assert_eq!(probe_events(&failed), vec![sweep_failed_published(None)]);
    assert_eq!(probe_events(&repeat), vec![]);
    assert_eq!(probe_events(&recovered), vec![sweep_recovered_published()]);
}

fn credential_file(path: &str, problem: &str) -> events::CredentialFile {
    events::CredentialFile {
        path: path.to_string(),
        problem: problem.to_string(),
        line: None,
    }
}

fn credential_need(need: &[&[&str]]) -> Vec<Vec<String>> {
    need.iter()
        .map(|names| names.iter().map(|n| n.to_string()).collect())
        .collect()
}

fn credentials_cause(need: &[&[&str]], files: Vec<events::CredentialFile>) -> events::HeldCause {
    events::HeldCause::Credentials {
        need: credential_need(need),
        files,
    }
}

fn credentials_missing(
    project: &str,
    at: Duration,
    need: &[&[&str]],
    files: Vec<events::CredentialFile>,
) -> Event {
    Event::CredentialsMissing {
        project: project.to_string(),
        need: credential_need(need),
        files,
        at,
    }
}

fn token_missing(project: &str, at: Duration) -> Event {
    credentials_missing(project, at, &[&["TOKEN"]], Vec::new())
}

fn credentials_held_published(
    need: &[&[&str]],
    files: Vec<events::CredentialFile>,
) -> events::Event {
    events::Event::Held {
        project: "alpha".to_string(),
        cause: credentials_cause(need, files).into(),
    }
}

fn credentials_hold_ended_published() -> events::Event {
    events::Event::HoldEnded {
        project: "alpha".to_string(),
        cause: events::HoldEndedCause::Credentials.into(),
    }
}

fn probe_answered(project: &str, at: Duration) -> Event {
    Event::ProbeAnswered {
        project: project.to_string(),
        at,
    }
}

fn probe_timer(project: &str, at: Duration) -> Action {
    Action::SetTimer {
        timer: Timer::Probe(project.to_string()),
        at,
    }
}

/// Probes at once as at a start, then draws the largest, so any wait that is lengthened shows.
struct ZeroThenLargest(bool);

impl Source for ZeroThenLargest {
    fn draw(&mut self) -> u32 {
        if std::mem::replace(&mut self.0, true) {
            u32::MAX
        } else {
            0
        }
    }
}

/// A core whose first probe has been asked at once, so no probe is due.
fn core_after_first_probe() -> Core {
    let (core, first) = core_drawing(
        config(2, vec![project("alpha")]),
        secs(0),
        ZeroThenLargest(false),
    );
    assert!(
        first.contains(&Action::Probe {
            project: "alpha".to_string()
        }),
        "the first probe is asked at once, got {first:?}"
    );
    core
}

#[test]
fn missing_credentials_hold_the_project_once_with_the_full_cause() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let files = vec![credential_file("/secrets/alpha.env", "absent")];

    let first = core.handle(credentials_missing(
        "alpha",
        secs(1),
        &[&["TOKEN"], &["USER", "PASSWORD"]],
        files.clone(),
    ));
    let second = core.handle(credentials_missing(
        "alpha",
        secs(2),
        &[&["TOKEN"], &["USER", "PASSWORD"]],
        files.clone(),
    ));

    assert_eq!(
        published(&first),
        vec![credentials_held_published(
            &[&["TOKEN"], &["USER", "PASSWORD"]],
            files
        )]
    );
    assert_eq!(published(&second), vec![]);
}

#[test]
fn a_project_held_for_missing_credentials_starts_nothing_and_shows_the_cause_in_the_status() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(token_missing("alpha", secs(1)));

    let actions = core.handle(reading("alpha", secs(2), 1));

    assert_eq!(starts(&actions), vec![]);
    assert_eq!(
        core.status("alpha").unwrap().held,
        vec!["credentials".to_string()]
    );
}

#[test]
fn an_unreadable_file_alone_holds_a_project_that_declares_no_credentials() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let files = vec![credential_file("/secrets/alpha.env", "unreadable")];

    let actions = core.handle(credentials_missing("alpha", secs(1), &[], files.clone()));

    assert_eq!(
        published(&actions),
        vec![credentials_held_published(&[], files)]
    );
    assert_eq!(
        core.status("alpha").unwrap().held,
        vec!["credentials".to_string()]
    );
}

#[test]
fn the_status_gives_the_credentials_cause_while_held_and_none_after_release() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let files = vec![credential_file("/secrets/alpha.env", "malformed")];
    assert_eq!(core.status("alpha").unwrap().credentials_hold, None);

    core.handle(credentials_missing(
        "alpha",
        secs(1),
        &[&["TOKEN"]],
        files.clone(),
    ));
    assert_eq!(
        core.status("alpha").unwrap().credentials_hold,
        Some(credentials_cause(&[&["TOKEN"]], files))
    );

    core.handle(probe_answered("alpha", secs(2)));
    assert_eq!(core.status("alpha").unwrap().credentials_hold, None);
}

#[test]
fn a_probe_that_found_credentials_missing_is_asked_again_one_base_interval_on() {
    let mut core = core_after_first_probe();

    let actions = core.handle(token_missing("alpha", secs(1)));

    assert!(
        actions.contains(&probe_timer("alpha", secs(61))),
        "expected a probe timer at 61s, got {actions:?}"
    );
    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(61)));
}

#[test]
fn the_credentials_reask_fires_as_a_probe_and_repeated_misses_keep_asking_each_base_interval() {
    let mut core = core_after_first_probe();
    let mut asked = Vec::new();
    let mut at = secs(1);

    for _ in 0..3 {
        let missing = core.handle(token_missing("alpha", at));
        assert!(
            missing.contains(&probe_timer("alpha", at + secs(60))),
            "expected a probe timer at {:?}, got {missing:?}",
            at + secs(60)
        );
        at += secs(60);
        asked.extend(core.handle(Event::TimerFired {
            timer: Timer::Probe("alpha".to_string()),
            at,
        }));
        at += secs(1);
    }

    assert_eq!(
        asked,
        vec![
            Action::Probe {
                project: "alpha".to_string()
            };
            3
        ]
    );
}

#[test]
fn repeated_misses_publish_the_hold_only_once() {
    let mut core = core_after_first_probe();
    let mut written = Vec::new();

    written.extend(published(&core.handle(token_missing("alpha", secs(1)))));
    core.handle(Event::TimerFired {
        timer: Timer::Probe("alpha".to_string()),
        at: secs(61),
    });
    written.extend(published(&core.handle(token_missing("alpha", secs(62)))));

    assert_eq!(
        written,
        vec![credentials_held_published(&[&["TOKEN"]], Vec::new())]
    );
}

#[test]
fn credentials_missing_for_a_child_about_to_start_set_no_probe_beyond_the_one_already_due() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(reading("alpha", secs(10), 0));
    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(70)));

    let actions = core.handle(token_missing("alpha", secs(20)));

    assert_eq!(
        actions
            .iter()
            .filter(|a| matches!(a, Action::SetTimer { .. } | Action::Probe { .. }))
            .collect::<Vec<_>>(),
        Vec::<&Action>::new()
    );
    assert_eq!(core.status("alpha").unwrap().next_probe, Some(secs(70)));
    assert_eq!(
        published(&actions),
        vec![credentials_held_published(&[&["TOKEN"]], Vec::new())]
    );
}

#[test]
fn an_answer_to_a_probe_ends_the_credentials_hold_once_and_starts_the_waiting_demand() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(token_missing("alpha", secs(1)));
    core.handle(reading("alpha", secs(2), 1));

    let answer = core.handle(probe_answered("alpha", secs(3)));
    let again = core.handle(probe_answered("alpha", secs(4)));

    assert_eq!(published(&answer), vec![credentials_hold_ended_published()]);
    assert_eq!(starts(&answer), vec![("alpha".to_string(), 0)]);
    assert_eq!(published(&again), vec![]);
}

#[test]
fn the_reading_that_follows_the_answer_starts_the_child_the_release_made_possible() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(token_missing("alpha", secs(1)));

    let answer = core.handle(probe_answered("alpha", secs(3)));
    let counted = core.handle(reading("alpha", secs(3), 1));

    assert_eq!(published(&answer), vec![credentials_hold_ended_published()]);
    assert_eq!(starts(&counted), vec![("alpha".to_string(), 0)]);
    assert_eq!(core.status("alpha").unwrap().held, Vec::<String>::new());
}

#[test]
fn the_probe_recovered_comes_before_the_credentials_hold_end() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(failed_probe("alpha", secs(1)));
    core.handle(token_missing("alpha", secs(2)));

    let answer = core.handle(probe_answered("alpha", secs(3)));

    assert_eq!(
        published(&answer),
        vec![
            probe_recovered_published(),
            credentials_hold_ended_published()
        ]
    );
}

#[test]
fn an_answer_for_a_project_not_held_for_credentials_publishes_no_hold_end() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(held("alpha", "quota", secs(1)));

    let answer = core.handle(probe_answered("alpha", secs(2)));

    assert_eq!(published(&answer), vec![]);
    assert_eq!(core.status("alpha").unwrap().held, vec!["quota"]);
}

#[test]
fn a_credentials_re_ask_is_not_taken_early_by_a_childs_exit_that_leaves_a_slot_nobody_may_fill() {
    let (mut core, _) = core_at(two_projects_in_a_pool_of_one(), secs(0));
    let child = a_slot_nobody_may_fill(&mut core);
    let due = core.status("alpha").unwrap().next_probe.unwrap();
    core.handle(Event::TimerFired {
        timer: Timer::Probe("alpha".to_string()),
        at: due,
    });
    let miss = due + secs(1);
    core.handle(token_missing("alpha", miss));
    let reask = miss + secs(60);

    let ended = core.handle(Event::ChildEnded {
        child,
        at: miss + secs(9),
    });
    let fired = core.handle(Event::TimerFired {
        timer: Timer::Probe("alpha".to_string()),
        at: reask,
    });

    assert_eq!(probes(&ended), Vec::<String>::new());
    assert_eq!(core.status("alpha").unwrap().next_probe, None);
    assert_eq!(probes(&fired), vec!["alpha".to_string()]);
}

#[test]
fn an_accepted_request_does_not_take_a_credentials_re_ask_early() {
    let mut core = core_after_first_probe();
    core.handle(token_missing("alpha", secs(1)));

    let asked = core.handle(check_now("alpha", secs(5)));
    let fired = core.handle(Event::TimerFired {
        timer: Timer::Probe("alpha".to_string()),
        at: secs(61),
    });

    assert_eq!(probes(&asked), Vec::<String>::new());
    assert_eq!(probes(&fired), vec!["alpha".to_string()]);
}

fn demand_of(research: usize, work: usize, recover: usize) -> Demand {
    Demand {
        recover,
        research,
        work,
        security: 0,
    }
}

fn demand_changed(project: &str, research: u64, work: u64, recover: u64) -> events::Event {
    events::Event::DemandChanged {
        project: project.to_string(),
        research,
        work,
        recover,
        security: 0,
    }
}

fn open_blocker(issue: &str, blocker: &str) -> katabatic::demand::Held {
    katabatic::demand::Held {
        issue: issue.to_string(),
        blocker: blocker.to_string(),
        state: katabatic::demand::BlockerState::Open,
        error: None,
    }
}

fn unreadable_blocker(issue: &str, blocker: &str, error: &str) -> katabatic::demand::Held {
    katabatic::demand::Held {
        state: katabatic::demand::BlockerState::Unreadable,
        error: Some(error.to_string()),
        ..open_blocker(issue, blocker)
    }
}

fn blocked(issue: &str, blocker: &str, owner: Option<&str>) -> events::BlockedIssue {
    events::BlockedIssue {
        issue: issue.to_string(),
        blocker: blocker.to_string(),
        project: owner.map(str::to_string),
        state: "open".to_string(),
        error: None,
    }
}

fn blockers_changed(project: &str, issues: Vec<events::BlockedIssue>) -> events::Event {
    events::Event::ExternalBlockersChanged {
        project: project.to_string(),
        issues,
    }
}

fn reading_holding(
    project: &str,
    at: Duration,
    held: Vec<katabatic::demand::Held>,
    held_on_route: u64,
) -> Event {
    Event::Reading {
        held,
        held_on_route,
        project: project.to_string(),
        at,
        seen: at,
        demand: demand_of(0, 0, 0),
        in_progress: BTreeMap::new(),
    }
}

fn demand_events(actions: &[Action]) -> Vec<events::Event> {
    published(actions)
        .into_iter()
        .filter(|e| matches!(e, events::Event::DemandChanged { .. }))
        .collect()
}

fn blocker_events(actions: &[Action]) -> Vec<events::Event> {
    published(actions)
        .into_iter()
        .filter(|e| matches!(e, events::Event::ExternalBlockersChanged { .. }))
        .collect()
}

#[test]
fn a_first_reading_writes_demand_changed_even_when_every_count_is_zero() {
    let (mut core, _) = core_at(config(2, vec![project("alpha"), project("beta")]), secs(0));

    let first = core.handle(reading("alpha", secs(1), 0));
    let other = core.handle(reading("beta", secs(2), 0));

    assert_eq!(
        demand_events(&first),
        vec![demand_changed("alpha", 0, 0, 0)]
    );
    assert_eq!(demand_events(&other), vec![demand_changed("beta", 0, 0, 0)]);
}

#[test]
fn a_repeated_reading_writes_no_demand_changed_and_a_different_one_writes_again() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let mut written_for = |at, demand| demand_events(&core.handle(reading_of("alpha", at, demand)));

    assert_eq!(
        written_for(secs(1), demand_of(0, 0, 0)),
        vec![demand_changed("alpha", 0, 0, 0)]
    );
    assert_eq!(written_for(secs(2), demand_of(0, 0, 0)), vec![]);
    assert_eq!(
        written_for(secs(3), demand_of(2, 1, 3)),
        vec![demand_changed("alpha", 2, 1, 3)]
    );
    assert_eq!(written_for(secs(4), demand_of(2, 1, 3)), vec![]);
    assert_eq!(
        written_for(secs(5), demand_of(2, 1, 0)),
        vec![demand_changed("alpha", 2, 1, 0)]
    );
}

#[test]
fn a_change_only_in_security_demand_writes_demand_changed_with_it() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let mut written_for = |at, security| {
        let demand = Demand {
            security,
            ..demand_of(0, 0, 0)
        };
        demand_events(&core.handle(reading_of("alpha", at, demand)))
    };

    assert_eq!(written_for(secs(1), 0).len(), 1);
    assert_eq!(
        written_for(secs(2), 2),
        vec![events::Event::DemandChanged {
            project: "alpha".into(),
            research: 0,
            work: 0,
            recover: 0,
            security: 2,
        }]
    );
    assert_eq!(written_for(secs(3), 2), vec![]);
}
#[test]
fn a_stale_reading_still_writes_demand_changed_and_the_next_is_compared_with_it() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(reading_seen(
        "alpha",
        secs(10),
        secs(10),
        demand_of(0, 0, 0),
    ));

    let stale = core.handle(reading_seen("alpha", secs(12), secs(5), demand_of(0, 1, 0)));
    let repeat = core.handle(reading_seen(
        "alpha",
        secs(13),
        secs(13),
        demand_of(0, 1, 0),
    ));

    assert_eq!(
        demand_events(&stale),
        vec![demand_changed("alpha", 0, 1, 0)]
    );
    assert_eq!(demand_events(&repeat), vec![]);
}

#[test]
fn the_status_gives_the_latest_counts_none_before_the_first_reading() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    assert_eq!(core.status("alpha").unwrap().demand, None);

    core.handle(reading_of("alpha", secs(1), demand_of(0, 0, 0)));
    assert_eq!(
        core.status("alpha").unwrap().demand,
        Some(demand_of(0, 0, 0))
    );

    core.handle(reading_of("alpha", secs(2), demand_of(1, 2, 3)));
    assert_eq!(
        core.status("alpha").unwrap().demand,
        Some(demand_of(1, 2, 3))
    );

    // The Program counts a reading it saw last whether or not the core drops it as stale.
    core.handle(reading_seen("alpha", secs(4), secs(1), demand_of(4, 5, 6)));
    assert_eq!(
        core.status("alpha").unwrap().demand,
        Some(demand_of(4, 5, 6))
    );
}

#[test]
fn a_reading_writes_demand_changed_then_blockers_changed_before_its_own_events() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let reading = Event::Reading {
        held: vec![open_blocker("7", "other/repo#5")],
        held_on_route: 0,
        project: "alpha".to_string(),
        at: secs(1),
        seen: secs(1),
        demand: demand_of(0, 0, 0),
        in_progress: BTreeMap::from([(Kind::Work, untraced(&["9"]))]),
    };

    let events = published(&core.handle(reading));

    assert_eq!(events.len(), 3, "{events:?}");
    assert_eq!(events[0], demand_changed("alpha", 0, 0, 0));
    assert_eq!(
        events[1],
        blockers_changed("alpha", vec![blocked("7", "other/repo#5", None)])
    );
    assert!(
        matches!(events[2], events::Event::Held { .. }),
        "the foreign claim Hold comes last, got {:?}",
        events[2]
    );
}

#[test]
fn a_recovering_reading_writes_probe_recovered_before_demand_changed() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(failed_probe("alpha", secs(1)));

    let mut actions = core.handle(probe_answered("alpha", secs(3)));
    actions.extend(core.handle(reading_holding(
        "alpha",
        secs(3),
        vec![open_blocker("7", "other/repo#5")],
        0,
    )));

    assert_eq!(
        published(&actions),
        vec![
            probe_recovered_published(),
            demand_changed("alpha", 0, 0, 0),
            blockers_changed("alpha", vec![blocked("7", "other/repo#5", None)]),
        ]
    );
}

#[test]
fn a_first_empty_blocker_reading_writes_nothing_and_a_return_to_empty_writes_an_empty_list() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let first = core.handle(reading_holding("alpha", secs(1), Vec::new(), 0));
    assert_eq!(blocker_events(&first), vec![]);

    core.handle(reading_holding(
        "alpha",
        secs(2),
        vec![open_blocker("7", "o/r#5")],
        0,
    ));
    let empty = core.handle(reading_holding("alpha", secs(3), Vec::new(), 0));

    assert_eq!(
        blocker_events(&empty),
        vec![blockers_changed("alpha", vec![])]
    );
}

#[test]
fn blockers_changed_is_written_only_when_the_sorted_list_differs_from_the_last() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let one = || open_blocker("7", "other/repo#5");
    let eight = || unreadable_blocker("8", "other/repo#6", "tracker said no");
    let eight_listed = || events::BlockedIssue {
        state: "unreadable".to_string(),
        error: Some("tracker said no".to_string()),
        ..blocked("8", "other/repo#6", None)
    };
    let steps = [
        (vec![], vec![]),
        (
            vec![one()],
            vec![blockers_changed(
                "alpha",
                vec![blocked("7", "other/repo#5", None)],
            )],
        ),
        (
            vec![one(), eight()],
            vec![blockers_changed(
                "alpha",
                vec![blocked("7", "other/repo#5", None), eight_listed()],
            )],
        ),
        // The same set in another order is no change.
        (vec![eight(), one()], vec![]),
        (vec![], vec![blockers_changed("alpha", vec![])]),
        (vec![], vec![]),
    ];

    for (n, (held, expected)) in steps.into_iter().enumerate() {
        let at = secs(1 + n as u64);
        let actions = core.handle(reading_holding("alpha", at, held, 0));
        assert_eq!(blocker_events(&actions), expected, "step {n}");
    }
}

#[test]
fn the_status_gives_the_blockers_and_the_count_held_on_the_route_as_they_stand() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let one = || vec![open_blocker("7", "other/repo#5")];
    let one_listed = || vec![blocked("7", "other/repo#5", None)];
    let two = || {
        vec![
            open_blocker("7", "other/repo#5"),
            unreadable_blocker("8", "other/repo#6", "tracker said no"),
        ]
    };
    let two_listed = || {
        let mut listed = one_listed();
        listed.push(events::BlockedIssue {
            state: "unreadable".to_string(),
            error: Some("tracker said no".to_string()),
            ..blocked("8", "other/repo#6", None)
        });
        listed
    };
    let steps = [
        (vec![], vec![], 0, 0),
        (one(), one_listed(), 2, 1),
        // The count alone moves, so it writes no event.
        (one(), one_listed(), 3, 0),
        (two(), two_listed(), 3, 1),
        (vec![], vec![], 0, 1),
    ];

    for (n, (held, listed, on_route, events_written)) in steps.into_iter().enumerate() {
        let actions = core.handle(reading_holding("alpha", secs(1 + n as u64), held, on_route));
        let status = core.status("alpha").unwrap();
        assert_eq!(status.external_blockers, listed, "step {n}");
        assert_eq!(status.held_on_route, on_route, "step {n}");
        assert_eq!(blocker_events(&actions).len(), events_written, "step {n}");
    }
}

#[test]
fn a_stale_reading_still_writes_blockers_changed_and_moves_the_status() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    core.handle(reading_holding("alpha", secs(10), Vec::new(), 0));
    let stale = Event::Reading {
        held: vec![open_blocker("7", "o/r#5")],
        held_on_route: 4,
        project: "alpha".to_string(),
        at: secs(12),
        seen: secs(5),
        demand: demand_of(0, 0, 0),
        in_progress: BTreeMap::new(),
    };

    let actions = core.handle(stale);

    assert_eq!(
        blocker_events(&actions),
        vec![blockers_changed("alpha", vec![blocked("7", "o/r#5", None)])]
    );
    let status = core.status("alpha").unwrap();
    assert_eq!(status.external_blockers, vec![blocked("7", "o/r#5", None)]);
    assert_eq!(status.held_on_route, 4);
}

#[test]
fn the_held_list_is_in_issue_then_blocker_order_as_text() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));

    core.handle(reading_holding(
        "alpha",
        secs(1),
        vec![
            open_blocker("7", "o/r#5"),
            open_blocker("10", "o/r#9"),
            open_blocker("10", "o/r#10"),
        ],
        0,
    ));

    let order: Vec<(String, String)> = core
        .status("alpha")
        .unwrap()
        .external_blockers
        .into_iter()
        .map(|b| (b.issue, b.blocker))
        .collect();
    let pair = |i: &str, b: &str| (i.to_string(), b.to_string());
    assert_eq!(
        order,
        vec![
            pair("10", "o/r#10"),
            pair("10", "o/r#9"),
            pair("7", "o/r#5")
        ]
    );
}

#[test]
fn a_blocker_an_issue_and_an_error_from_the_launcher_are_escaped_and_clipped() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let long = "x".repeat(10_000);

    let actions = core.handle(reading_holding(
        "alpha",
        secs(1),
        vec![
            unreadable_blocker(&long, "other/repo#5\u{202e}", "bad\nline\\here"),
            open_blocker("8", "o/r#6"),
        ],
        0,
    ));

    let events::Event::ExternalBlockersChanged { issues, .. } = &blocker_events(&actions)[0] else {
        unreachable!()
    };
    let cleaned = issues
        .iter()
        .find(|b| b.blocker.starts_with("other"))
        .unwrap();
    assert_eq!(cleaned.blocker, r"other/repo#5\u{202e}");
    assert_eq!(cleaned.error.as_deref(), Some(r"bad\nline\\here"));
    assert!(cleaned.issue.len() < long.len(), "{}", cleaned.issue.len());
}

fn tracked(name: &str, tracker: &str, scope: &str, route: &str) -> ProjectConfig {
    ProjectConfig {
        tracker: tracker.to_string(),
        scope: scope.to_string(),
        route: route.to_string(),
        ..project(name)
    }
}

fn on_github(name: &str, scope: &str, route: &str) -> ProjectConfig {
    tracked(name, "github", scope, route)
}

/// The Project the core names as the owner of `blocker` held by `holder`; the reading must be
/// written for the blocker, so an unfilled core fails here rather than naming nobody.
fn owner_named(projects: Vec<ProjectConfig>, holder: &str, blocker: &str) -> Option<String> {
    let (mut core, _) = core_at(config(2, projects), secs(0));
    let actions = core.handle(reading_holding(
        holder,
        secs(1),
        vec![open_blocker("1", blocker)],
        0,
    ));
    let events = blocker_events(&actions);
    let [events::Event::ExternalBlockersChanged { issues, .. }] = &events[..] else {
        panic!("expected one external-blockers-changed for {blocker}, got {events:?}");
    };
    issues[0].project.clone()
}

fn some(name: &str) -> Option<String> {
    Some(name.to_string())
}

#[test]
fn a_blocker_names_the_one_other_project_sharing_its_scope_on_the_same_tracker() {
    let projects = || {
        vec![
            on_github("a", "example/shared", ""),
            on_github("b", "example/shared", ""),
            on_github("c", "example/elsewhere", ""),
        ]
    };
    assert_eq!(owner_named(projects(), "a", "12"), some("b"));
    assert_eq!(owner_named(projects(), "a", "example/shared#12"), some("b"));
    assert_eq!(owner_named(projects(), "a", "#12"), some("b"));
}

#[test]
fn a_project_with_a_narrower_route_is_never_named() {
    let projects = vec![
        on_github("a", "example/shared", "label=a"),
        on_github("b", "example/shared", "label=b"),
    ];
    assert_eq!(owner_named(projects, "a", "12"), None);
}

#[test]
fn a_short_reference_is_in_the_holders_own_scope_and_names_a_whole_scope_project() {
    let projects = || {
        vec![
            on_github("api", "example/app", "label=api"),
            on_github("all", "example/app", ""),
        ]
    };
    assert_eq!(owner_named(projects(), "api", "#9"), some("all"));
    assert_eq!(owner_named(projects(), "api", "9"), some("all"));
    assert_eq!(owner_named(projects(), "api", "#"), None);
    assert_eq!(owner_named(projects(), "api", "#x"), None);
}

#[test]
fn a_blocker_two_other_projects_could_own_names_neither() {
    let same_scope = vec![
        on_github("a", "example/shared", ""),
        on_github("b", "example/shared", ""),
        on_github("c", "example/shared", ""),
    ];
    assert_eq!(owner_named(same_scope, "a", "12"), None);
    let other_scope = vec![
        on_github("a", "example/a", ""),
        on_github("b", "example/b", ""),
        on_github("c", "example/b", ""),
    ];
    assert_eq!(owner_named(other_scope, "a", "example/b#4"), None);
}

#[test]
fn a_reference_into_the_holders_own_scope_names_no_project() {
    let projects = vec![
        on_github("a", "example/a", ""),
        on_github("b", "example/b", ""),
    ];
    assert_eq!(owner_named(projects, "a", "example/a#9"), None);
}

#[test]
fn a_whole_scope_project_in_another_scope_is_named_whatever_the_letter_case() {
    let projects = || {
        vec![
            on_github("a", "example/a", "label=a"),
            on_github("b", "example/b", ""),
        ]
    };
    assert_eq!(owner_named(projects(), "a", "example/b#4"), some("b"));
    assert_eq!(owner_named(projects(), "a", "Example/B#4"), some("b"));
}

#[test]
fn a_jira_key_is_owned_by_the_one_other_project_on_its_key_prefix() {
    let jira = |name: &str, scope: &str, route: &str| tracked(name, "jira", scope, route);
    let projects = || {
        vec![
            jira("billing", "ENG", "component=billing"),
            jira("eng", "ENG", ""),
            jira("ops", "OPS", ""),
        ]
    };
    assert_eq!(owner_named(projects(), "billing", "OPS-5"), some("ops"));
    assert_eq!(owner_named(projects(), "billing", "ENG-12"), some("eng"));
    assert_eq!(owner_named(projects(), "billing", "OPS-"), None);
    assert_eq!(owner_named(projects(), "billing", "-5"), None);
    assert_eq!(owner_named(projects(), "billing", "OPS-x"), None);
}

#[test]
fn an_unrecognised_reference_names_no_project() {
    let projects = || {
        vec![
            on_github("a", "example/app", "label=a"),
            on_github("b", "example/app", ""),
        ]
    };
    assert_eq!(owner_named(projects(), "a", "9"), some("b"));
    assert_eq!(owner_named(projects(), "a", "ENG"), None);
    assert_eq!(owner_named(projects(), "a", "foo#9"), None);
    assert_eq!(owner_named(projects(), "a", "example/app#x"), None);
}

#[test]
fn a_blocker_on_another_host_is_owned_by_no_project() {
    let projects = vec![
        on_github("a", "example/a", ""),
        on_github("b", "example/b", ""),
    ];
    assert_eq!(
        owner_named(projects, "a", "https://git.example/example/b#4"),
        None
    );
}

#[test]
fn a_project_on_another_tracker_is_never_the_owner_and_the_tracker_name_is_compared_exactly() {
    let other_tracker = vec![
        on_github("a", "example/a", ""),
        tracked("b", "gitea", "example/b", ""),
    ];
    assert_eq!(owner_named(other_tracker, "a", "example/b#4"), None);
    let other_case = vec![
        on_github("a", "example/a", ""),
        tracked("b", "GitHub", "example/b", ""),
    ];
    assert_eq!(owner_named(other_case, "a", "example/b#4"), None);
}

// The Program builds its owners from enabled Projects alone; a disabled one is not guessed at.
#[test]
fn a_disabled_project_is_not_named_as_an_owner() {
    let disabled = ProjectConfig {
        enabled: false,
        ..on_github("b", "example/b", "")
    };
    let projects = vec![on_github("a", "example/a", ""), disabled];
    assert_eq!(owner_named(projects, "a", "example/b#4"), None);
}

fn pause_until(ends: Duration) -> Pause {
    Pause {
        ends,
        ends_stamp: String::new(),
        made: None,
        origin: None,
    }
}

/// Reports the facts of `child`'s end and then the end, as the Program does. A Child that could
/// not be started is given back instead of ended.
fn reports(core: &mut Core, child: ChildId, end: ChildEnd, at: Duration) -> Vec<Action> {
    let not_started = end.exit == ChildExit::NotStarted;
    let mut gap = core.handle(Event::ChildEndReported { child, end, at });
    let mut actions = core.handle(if not_started {
        Event::ChildNotStarted { child, at }
    } else {
        Event::ChildEnded { child, at }
    });
    gap.extend(actions.clone());
    actions.extend(gap_over(core, &gap));
    actions
}

/// The Project's failure count and whether it is Backing off after two failures and then a Child
/// that ended as `end` says: 3 and Backing off when `end` counts as a failure, 0 and not when it
/// counts as a complete, 2 and not when it counts neither way.
fn after_two_failures_then(end: ChildEnd) -> (u32, bool) {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let mut next = started(&core.handle(reading("alpha", secs(1), 10)))[0];
    for at in [10, 20] {
        next = started(&ends(&mut core, next, Ending::Failed, secs(at)))[0];
    }
    reports(&mut core, next, end, secs(30));
    let status = core.status("alpha").unwrap();
    (status.failures, status.backing_off)
}

const FAILS: (u32, bool) = (3, true);
const COMPLETES: (u32, bool) = (0, false);
const NEITHER: (u32, bool) = (2, false);

fn exited(code: i32, unclaimed: Option<Unclaimed>) -> ChildExit {
    ChildExit::Exited { code, unclaimed }
}

/// A Child that claimed an issue and ended as `exit` with no settled record.
fn claimed_end(exit: ChildExit) -> ChildEnd {
    ChildEnd {
        settled: None,
        stopped_on_request: false,
        exit,
        claimed: true,
    }
}

/// A Child that claimed nothing and exited with `unclaimed` as what its code says.
fn unclaimed_end(code: i32, unclaimed: Unclaimed) -> ChildEnd {
    ChildEnd {
        claimed: false,
        ..claimed_end(exited(code, Some(unclaimed)))
    }
}

fn settled_end(complete: bool, note: Option<SettleNote>) -> ChildEnd {
    ChildEnd {
        settled: Some(Settled { complete, note }),
        ..claimed_end(exited(1, None))
    }
}

#[test]
fn a_child_whose_settle_is_complete_counts_as_a_complete() {
    assert_eq!(after_two_failures_then(settled_end(true, None)), COMPLETES);
}

#[test]
fn a_child_whose_settle_failed_counts_as_a_failure() {
    assert_eq!(after_two_failures_then(settled_end(false, None)), FAILS);
}

#[test]
fn a_child_whose_settle_has_no_outcome_and_no_note_counts_as_a_failure() {
    // A settle that names no outcome is the same as one that failed.
    let end = ChildEnd {
        exit: exited(0, None),
        ..settled_end(false, None)
    };
    assert_eq!(after_two_failures_then(end), FAILS);
}

#[test]
fn a_child_whose_settle_gave_up_on_a_budget_or_a_model_limit_counts_neither_way() {
    for note in [SettleNote::BudgetExhausted, SettleNote::LimitGiveUp] {
        assert_eq!(
            after_two_failures_then(settled_end(false, Some(note))),
            NEITHER,
            "{note:?}"
        );
    }
}

#[test]
fn a_settled_child_stopped_on_request_counts_neither_way_unless_it_completed() {
    for note in [None, Some(SettleNote::BudgetExhausted)] {
        let end = ChildEnd {
            stopped_on_request: true,
            ..settled_end(false, note)
        };
        assert_eq!(after_two_failures_then(end), NEITHER, "{note:?}");
    }
    let completed = ChildEnd {
        stopped_on_request: true,
        ..settled_end(true, None)
    };
    assert_eq!(after_two_failures_then(completed), COMPLETES);
}

#[test]
fn an_unsettled_child_stopped_on_request_counts_neither_way() {
    for end in [
        ChildEnd {
            stopped_on_request: true,
            ..claimed_end(exited(1, None))
        },
        unclaimed_end(7, Unclaimed::StoppedOnRequest),
        ChildEnd {
            stopped_on_request: true,
            ..claimed_end(ChildExit::Killed)
        },
    ] {
        assert_eq!(after_two_failures_then(end.clone()), NEITHER, "{end:?}");
    }
}

#[test]
fn a_child_that_found_the_box_absent_counts_neither_way() {
    assert_eq!(
        after_two_failures_then(unclaimed_end(8, Unclaimed::BoxAbsent)),
        NEITHER
    );
}

#[test]
fn a_child_that_exited_cleanly_with_no_claim_counts_neither_way() {
    // The claim was lost or already in flight.
    assert_eq!(
        after_two_failures_then(unclaimed_end(0, Unclaimed::NothingClaimed)),
        NEITHER
    );
}

#[test]
fn a_child_that_claimed_and_exited_unsettled_counts_as_a_failure() {
    for end in [claimed_end(exited(1, None)), claimed_end(exited(0, None))] {
        assert_eq!(after_two_failures_then(end.clone()), FAILS, "{end:?}");
    }
}

#[test]
fn a_child_that_claimed_nothing_and_failed_counts_as_a_failure() {
    assert_eq!(
        after_two_failures_then(unclaimed_end(1, Unclaimed::Failed)),
        FAILS
    );
}

#[test]
fn a_child_with_an_invalid_config_and_no_settle_counts_as_a_failure() {
    assert_eq!(
        after_two_failures_then(unclaimed_end(6, Unclaimed::ConfigInvalid)),
        FAILS
    );
}

#[test]
fn a_child_killed_by_a_signal_or_timed_out_without_a_settle_counts_as_a_failure() {
    for exit in [ChildExit::Killed, ChildExit::TimedOut] {
        assert_eq!(
            after_two_failures_then(claimed_end(exit)),
            FAILS,
            "{exit:?}"
        );
    }
}

#[test]
fn a_child_that_found_nothing_has_no_ending_to_count() {
    for unclaimed in [Unclaimed::NothingToDo, Unclaimed::NoneDispatchable] {
        assert_eq!(
            after_two_failures_then(unclaimed_end(2, unclaimed)),
            NEITHER,
            "{unclaimed:?}"
        );
    }
}

#[test]
fn a_child_that_could_not_be_started_counts_as_a_failure_when_its_facts_are_reported() {
    let end = ChildEnd {
        claimed: false,
        ..claimed_end(ChildExit::NotStarted)
    };
    assert_eq!(after_two_failures_then(end), FAILS);
}

#[test]
fn a_leftover_child_that_ended_unwatched_counts_neither_way() {
    let end = ChildEnd {
        claimed: false,
        ..claimed_end(ChildExit::Unwatched)
    };
    assert_eq!(after_two_failures_then(end), NEITHER);
}

fn security_demand(n: usize) -> Demand {
    Demand {
        security: n,
        ..work_demand(0)
    }
}

#[test]
fn a_security_child_that_finds_nothing_starts_no_security_child_until_a_probe_begun_after_its_exit()
{
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let demand = Demand {
        work: 1,
        ..security_demand(1)
    };
    let scanner = started(&core.handle(reading_of("alpha", secs(1), demand.clone())))[0];
    core.handle(Event::ChildFoundNothing {
        child: scanner,
        at: secs(10),
    });
    let ended = core.handle(Event::ChildEnded {
        child: scanner,
        at: secs(10),
    });
    assert_eq!(kinds(&ended), vec![Kind::Work]);
    let worker = started(&ended)[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: worker,
        at: secs(11),
    });

    let stale = core.handle(Event::ChildEnded {
        child: worker,
        at: secs(12),
    });
    let before = core.handle(reading_seen("alpha", secs(13), secs(5), demand.clone()));
    let after = core.handle(reading_of("alpha", secs(70), demand));

    assert_eq!(kinds(&stale), vec![]);
    assert_eq!(kinds(&before), vec![]);
    assert_eq!(kinds(&after), vec![Kind::Security]);
}

#[test]
fn a_security_child_that_finds_nothing_twice_never_counts_and_leaves_the_run_unbroken() {
    let (mut core, _) = core_at(config(1, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading_of("alpha", secs(1), security_demand(10))))[0];
    let (_, last) = ending_each(&mut core, first, &[Ending::Failed, Ending::Failed]);
    let mut scanner = last.expect("a security Child started");
    assert_eq!(core.status("alpha").unwrap().failures, 2);

    for at in [100, 200] {
        core.handle(Event::ChildFoundNothing {
            child: scanner,
            at: secs(at),
        });
        let actions = core.handle(Event::ChildEnded {
            child: scanner,
            at: secs(at),
        });
        assert_eq!(backing_off_records(&actions), vec![]);
        scanner = started(&core.handle(reading_of("alpha", secs(at + 60), security_demand(10))))[0];
        let status = core.status("alpha").unwrap();
        assert_eq!(status.failures, 2);
        assert_eq!(status.empty_exits, 0);
        assert!(!status.backing_off);
    }

    let last = ends(&mut core, scanner, Ending::Failed, secs(300));

    assert_eq!(backing_off_records(&last).len(), 1);
    let status = core.status("alpha").unwrap();
    assert_eq!(status.failures, 3);
    assert!(status.backing_off);
}

#[test]
fn a_security_childs_claim_does_not_reset_the_empty_exit_count() {
    let mut core = core_with_work_spent();
    assert_eq!(core.status("alpha").unwrap().empty_exits, 1);
    let scanner = started(&core.handle(reading_of("alpha", secs(70), security_demand(1))))[0];

    core.handle(Event::ChildClaimed {
        subject: Subject::Source("web".into()),
        child: scanner,
        at: secs(71),
    });

    assert_eq!(core.status("alpha").unwrap().empty_exits, 1);
}

/// Two counted failures of work Children, then the security Child that starts in their
/// place, not yet claimed.
fn security_child_after_two_failures(core: &mut Core) -> ChildId {
    let first = started(&core.handle(reading("alpha", secs(1), 10)))[0];
    let (_, last) = ending_each(core, first, &[Ending::Failed, Ending::Failed]);
    assert_eq!(core.status("alpha").unwrap().failures, 2);
    let demand = Demand {
        work: 10,
        ..security_demand(1)
    };
    core.handle(reading_of("alpha", secs(50), demand));
    let ended = ends(
        core,
        last.expect("a work Child started"),
        Ending::Excused,
        secs(60),
    );
    assert_eq!(kinds(&ended), vec![Kind::Security]);
    started(&ended)[0]
}

#[test]
fn a_security_sweep_that_failed_after_its_box_started_counts_neither_way() {
    for ending in [Ending::Failed, Ending::SettledFailing] {
        let (mut core, _) = core_at(short_gap_config(1, vec![project("alpha")]), secs(0));
        let scanner = security_child_after_two_failures(&mut core);
        core.handle(Event::ChildClaimed {
            subject: Subject::Source("web".into()),
            child: scanner,
            at: secs(61),
        });

        let actions = ends(&mut core, scanner, ending, secs(100));

        assert_eq!(backing_off_records(&actions), vec![], "{ending:?}");
        let status = core.status("alpha").unwrap();
        assert_eq!(status.failures, 2, "{ending:?}");
        assert!(!status.backing_off, "{ending:?}");
    }
}

/// A security Child that has claimed its source while work Children fail `failures` times.
fn claimed_security_child_beside_failures(core: &mut Core, failures: usize) -> ChildId {
    let demand = Demand {
        work: 10,
        ..security_demand(1)
    };
    let scanner = started(&core.handle(reading_of("alpha", secs(1), demand)))[0];
    let work = started(&core.handle(Event::ChildClaimed {
        subject: Subject::Source("web".into()),
        child: scanner,
        at: secs(2),
    }))[0];
    ending_each(core, work, &vec![Ending::Failed; failures]);
    assert_eq!(core.status("alpha").unwrap().failures, failures as u32);
    scanner
}

#[test]
fn a_security_complete_after_its_box_started_does_not_reset_the_count() {
    let (mut core, _) = core_at(short_gap_config(2, vec![project("alpha")]), secs(0));
    let scanner = claimed_security_child_beside_failures(&mut core, 2);

    ends(&mut core, scanner, Ending::Complete, secs(100));

    assert_eq!(core.status("alpha").unwrap().failures, 2);
}

#[test]
fn a_security_complete_after_its_box_started_does_not_end_backing_off() {
    let (mut core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    let scanner = claimed_security_child_beside_failures(&mut core, 3);
    assert!(core.status("alpha").unwrap().backing_off);

    let actions = ends(&mut core, scanner, Ending::Complete, secs(100));

    assert_eq!(published(&actions), vec![]);
    let status = core.status("alpha").unwrap();
    assert!(status.backing_off);
    assert_eq!(status.failures, 3);
}

#[test]
fn a_security_child_that_failed_before_its_box_started_counts_as_any_child() {
    let (mut core, _) = core_at(short_gap_config(1, vec![project("alpha")]), secs(0));
    let first = started(&core.handle(reading_of("alpha", secs(1), security_demand(10))))[0];

    let (actions, _) = ending_each(&mut core, first, &[Ending::Failed; 3]);

    assert_eq!(backing_off_records(&actions).len(), 1);
    let status = core.status("alpha").unwrap();
    assert_eq!(status.failures, 3);
    assert!(status.backing_off);
}

#[test]
fn a_security_child_whose_starting_turn_expired_counts_one_failure() {
    let (mut core, _) = core_at(short_gap_config(1, vec![project("alpha")]), secs(0));
    let scanner = started(&core.handle(reading_of("alpha", secs(1), security_demand(10))))[0];

    core.handle(Event::TimerFired {
        timer: Timer::Turn(scanner),
        at: secs(5),
    });
    assert_eq!(core.status("alpha").unwrap().failures, 1);
    ends(&mut core, scanner, Ending::Failed, secs(6));

    assert_eq!(core.status("alpha").unwrap().failures, 1);
}

#[test]
fn a_backing_off_project_with_only_security_demand_starts_nothing_at_the_wait() {
    let (mut core, _) = core_at(config(3, vec![project("alpha")]), secs(0));
    backing_off_alpha(&mut core, work_demand(10));

    let read = core.handle(reading_of("alpha", secs(100), security_demand(3)));

    assert_eq!(kinds(&read), vec![]);
    assert_eq!(kinds(&core.handle(trial_fired(secs(330)))), vec![]);
}

#[test]
fn a_backing_off_project_starts_no_security_child_beside_its_trial_child() {
    let (mut core, _) = core_at(config(4, vec![project("alpha")]), secs(0));
    backing_off_alpha(&mut core, work_demand(10));
    let mixed = Demand {
        research: 1,
        work: 1,
        ..security_demand(3)
    };
    core.handle(reading_of("alpha", secs(100), mixed));

    let fired = core.handle(trial_fired(secs(330)));
    let claimed = core.handle(Event::ChildClaimed {
        subject: Subject::Issue("1".into()),
        child: started(&fired)[0],
        at: secs(331),
    });

    assert_eq!(kinds(&fired), vec![Kind::Research]);
    assert_eq!(kinds(&claimed), vec![]);
}

#[test]
fn no_security_child_starts_for_a_held_paused_or_asleep_project() {
    let (mut held_core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    held_core.handle(held("alpha", "quota", secs(1)));
    let (mut paused_core, _) = core_at(config(2, vec![project("alpha")]), secs(0));
    paused_core.handle(paused("alpha", secs(1000), secs(1)));
    let (mut asleep_core, _) = core_at(daytime_host(2, vec![project("alpha")]), secs(0));

    for (core, at) in [
        (&mut held_core, secs(2)),
        (&mut paused_core, secs(2)),
        (&mut asleep_core, hours(1)),
    ] {
        let actions = core.handle(reading_of("alpha", at, security_demand(1)));
        assert_eq!(starts(&actions), vec![]);
    }
}

#[test]
fn a_running_security_child_is_not_stopped_when_its_project_falls_asleep() {
    let (mut core, _) = core_at(mid_morning_host(2, vec![project("alpha")]), secs(0));
    let scanner = started(&core.handle(reading_of("alpha", secs(1), security_demand(1))))[0];
    core.handle(Event::ChildClaimed {
        subject: Subject::Source("web".into()),
        child: scanner,
        at: secs(2),
    });

    let actions = core.handle(fired(window("alpha"), hours(7)));

    assert!(core.status("alpha").unwrap().asleep);
    assert_eq!(core.status("alpha").unwrap().running, 1);
    assert!(!actions.contains(&Action::AbortChild { child: scanner }));
}
