use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::demand::AskForDemand;
use katabatic::errand::{Errand, Errands, Read, Replacement, Started};
use katabatic::launch::{Host, Project, Report, Run, read_credentials, start};
use katabatic::schedule::StateDirectory;
use katabatic::state_root::project_dir;
use katabatic::sweep::{Cause, LateMergeSweep, Swept};
use serde_json::Value;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn stand_in() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let path = exe
        .parent()
        .and_then(Path::parent)
        .unwrap()
        .join("examples")
        .join("stand_in");
    assert!(
        path.is_file(),
        "stand-in launcher missing at {}; build it with `cargo build --examples`",
        path.display()
    );
    path
}

struct Fixture {
    root: PathBuf,
    host: Host,
    project: Project,
}

impl Fixture {
    fn new(label: &str) -> Fixture {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "katabatic-sweep-{label}-{}-{}-{nanos}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        let mut extra_vars = BTreeMap::new();
        extra_vars.insert(
            "STAND_IN_RECORD".to_string(),
            root.join("record.json").to_str().unwrap().to_string(),
        );
        let host = Host {
            state_root: root.join("state"),
            katabatic_bins: vec![],
            secret_command_bins: vec![],
            extra_vars,
            git_config: root.join("gitconfig"),
            secrets_file: None,
        };
        let project = Project {
            name: "demo".into(),
            launcher: stand_in(),
            runtime_bin: root.join("runtime-bin"),
            helper_bins: vec![],
            credentials: vec![],
            secrets_file: None,
        };
        Fixture {
            root,
            host,
            project,
        }
    }

    fn set_var(&mut self, key: &str, value: &str) {
        self.host.extra_vars.insert(key.into(), value.into());
    }

    fn sweep(&self) -> Swept {
        self.sweep_within(Duration::from_secs(5))
    }

    fn sweep_within(&self, time_limit: Duration) -> Swept {
        let (tx, rx) = mpsc::channel();
        Errands::default()
            .start(
                LateMergeSweep,
                &self.host,
                &self.project,
                time_limit,
                read_credentials(&self.host, &self.project),
                tx,
            )
            .unwrap();
        rx.recv_timeout(Duration::from_secs(10))
            .expect("no message from the sweep")
    }
}

fn read_record(fx: &Fixture) -> Value {
    serde_json::from_slice(&fs::read(fx.root.join("record.json")).unwrap()).unwrap()
}

#[test]
fn the_launcher_is_asked_for_late_merges_in_the_state_dir_with_a_probes_environment() {
    let fx = Fixture::new("record");
    fx.sweep();
    let swept = read_record(&fx);

    fs::remove_file(fx.root.join("record.json")).unwrap();
    let (tx, rx) = mpsc::channel();
    start(
        &fx.host,
        &fx.project,
        Run {
            args: vec![],
            time_limit: Duration::from_secs(5),
            output: None,
            env: BTreeMap::new(),
            report_pipe: None,
        },
        read_credentials(&fx.host, &fx.project),
        tx,
    )
    .unwrap();
    while let Report::StateDirectory { .. } = rx.recv_timeout(Duration::from_secs(10)).unwrap() {}
    let child = read_record(&fx);

    assert_eq!(swept["args"], serde_json::json!(["late-merges"]));
    assert_eq!(
        swept["cwd"].as_str().unwrap(),
        project_dir(&fx.host.state_root, "demo").to_str().unwrap()
    );
    assert_eq!(swept["env"], child["env"]);
}

#[test]
fn a_launcher_that_exits_zero_has_swept_the_project_and_leaves_no_output_file() {
    let mut fx = Fixture::new("swept");
    fx.set_var("STAND_IN_STDOUT", "swept 3 late merges\n");
    assert_eq!(
        fx.sweep(),
        Swept::Swept {
            project: "demo".into(),
            skipped_logs: vec![],
            late_merges: vec![],
        }
    );
    let leftovers: Vec<_> = fs::read_dir(project_dir(&fx.host.state_root, "demo"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("katabatic-late-merge-sweep"))
        .collect();
    assert!(leftovers.is_empty(), "left behind: {leftovers:?}");
}

#[test]
fn a_failed_sweep_names_a_file_holding_its_output_and_is_not_a_hold() {
    let mut fx = Fixture::new("failed");
    fx.set_var("STAND_IN_STDERR", "spindrift: could not reach the forge\n");
    fx.set_var("STAND_IN_EXIT", "1");
    let Swept::Failed {
        project,
        cause,
        output: Some(output),
        ..
    } = fx.sweep()
    else {
        panic!("expected a failed sweep naming an output file");
    };
    assert_eq!(project, "demo");
    assert_eq!(
        cause,
        Cause::Exited {
            code: Some(1),
            signal: None
        }
    );
    assert_eq!(
        output.parent().unwrap(),
        project_dir(&fx.host.state_root, "demo")
    );
    assert!(
        fs::read_to_string(&output)
            .unwrap()
            .contains("could not reach the forge")
    );
}

#[test]
fn a_launcher_that_hangs_is_ended_at_the_time_limit_and_reported_as_a_failed_sweep() {
    let mut fx = Fixture::new("hang");
    fx.set_var("STAND_IN_STDOUT", "sweeping...\n");
    fx.set_var("STAND_IN_HANG", "1");
    let limit = Duration::from_millis(200);
    let Swept::Failed {
        project,
        cause,
        output: Some(output),
        ..
    } = fx.sweep_within(limit)
    else {
        panic!("expected a failed sweep naming an output file");
    };
    assert_eq!(project, "demo");
    assert_eq!(cause, Cause::TimedOut { time_limit: limit });
    assert_eq!(
        output.parent().unwrap(),
        project_dir(&fx.host.state_root, "demo")
    );
    assert!(fs::read_to_string(&output).unwrap().contains("sweeping..."));
}

#[test]
fn a_project_missing_credentials_is_a_failed_sweep_with_no_output_and_the_launcher_never_starts() {
    let mut fx = Fixture::new("held");
    let secrets = fx.root.join("host.secrets");
    fs::write(&secrets, "OTHER=1\n").unwrap();
    fs::set_permissions(&secrets, fs::Permissions::from_mode(0o600)).unwrap();
    fx.host.secrets_file = Some(secrets);
    fx.project.credentials = vec![vec!["GH_TOKEN".into()]];
    assert_eq!(
        fx.sweep(),
        Swept::Failed {
            project: "demo".into(),
            cause: Cause::MissingCredentials {
                missing: vec![vec!["GH_TOKEN".into()]],
                files: vec![],
            },
            output: None,
            skipped_logs: vec![],
            late_merges: vec![],
        }
    );
    assert!(!fx.root.join("record.json").exists());
}

const SKIP_PREFIX: &str = "    ?? skipping unreadable log: ";

#[test]
fn a_skipped_log_warning_is_carried_with_the_project_it_was_swept_for() {
    let mut fx = Fixture::new("skipped");
    fx.set_var(
        "STAND_IN_STDERR",
        &format!("{SKIP_PREFIX}open /state/logs/run-123.log: permission denied\n"),
    );
    fx.set_var(
        "STAND_IN_STDOUT",
        "reconcile: recorded 1 late merge(s): #12\n",
    );
    assert_eq!(
        fx.sweep(),
        Swept::Swept {
            project: "demo".into(),
            late_merges: vec![],
            skipped_logs: vec!["open /state/logs/run-123.log: permission denied".into()],
        }
    );
}

#[test]
fn the_issues_of_a_late_merge_line_are_carried_in_the_order_it_lists_them() {
    let mut fx = Fixture::new("late-merges");
    fx.set_var(
        "STAND_IN_STDOUT",
        "reconcile: recorded 2 late merge(s): box:12@2026-05-01T10:20:30.000Z, box:7@2026-05-02T00:00:01.123Z\n",
    );
    assert_eq!(
        fx.sweep(),
        Swept::Swept {
            project: "demo".into(),
            skipped_logs: vec![],
            late_merges: vec!["12".into(), "7".into()],
        }
    );
}

#[test]
fn a_late_merge_with_no_issue_is_dropped_from_among_the_others() {
    let mut fx = Fixture::new("late-merge-empty");
    fx.set_var(
        "STAND_IN_STDOUT",
        "reconcile: recorded 3 late merge(s): box:12@2026-05-01T10:20:30.000Z, box:@2026-05-01T10:20:30.000Z, box:7@2026-05-02T00:00:01.123Z\n",
    );
    assert_eq!(
        fx.sweep(),
        Swept::Swept {
            project: "demo".into(),
            skipped_logs: vec![],
            late_merges: vec!["12".into(), "7".into()],
        }
    );
}

#[test]
fn control_characters_in_a_carried_issue_are_replaced() {
    let mut fx = Fixture::new("late-merge-control");
    fx.set_var(
        "STAND_IN_STDOUT",
        "reconcile: recorded 1 late merge(s): box:1\x1b[31m@2026-05-01T10:20:30.000Z\n",
    );
    assert_eq!(
        fx.sweep(),
        Swept::Swept {
            project: "demo".into(),
            skipped_logs: vec![],
            late_merges: vec!["1\u{FFFD}[31m".into()],
        }
    );
}

#[test]
fn several_skipped_log_warnings_are_carried_in_the_order_they_were_written() {
    let mut fx = Fixture::new("skipped-several");
    fx.set_var(
        "STAND_IN_STDERR",
        &format!(
            "{SKIP_PREFIX}open /state/logs/run-123.log: permission denied\n\
             {SKIP_PREFIX}parse /state/logs/run-9.log: unexpected end of file\n"
        ),
    );
    assert_eq!(
        fx.sweep(),
        Swept::Swept {
            project: "demo".into(),
            skipped_logs: vec![
                "open /state/logs/run-123.log: permission denied".into(),
                "parse /state/logs/run-9.log: unexpected end of file".into(),
            ],
            late_merges: vec![],
        }
    );
}

#[test]
fn a_failed_sweep_still_carries_the_skipped_log_warnings_written_before_it_failed() {
    let mut fx = Fixture::new("skipped-failed");
    fx.set_var(
        "STAND_IN_STDERR",
        &format!(
            "{SKIP_PREFIX}open /state/logs/run-123.log: permission denied\n\
             reconcile: could not reach the forge\n"
        ),
    );
    fx.set_var("STAND_IN_EXIT", "1");
    let Swept::Failed {
        project,
        cause,
        skipped_logs,
        ..
    } = fx.sweep()
    else {
        panic!("expected a failed sweep");
    };
    assert_eq!(project, "demo");
    assert_eq!(
        cause,
        Cause::Exited {
            code: Some(1),
            signal: None
        }
    );
    assert_eq!(
        skipped_logs,
        vec!["open /state/logs/run-123.log: permission denied".to_string()]
    );
}

#[test]
fn a_failed_sweep_still_carries_the_late_merges_it_recorded_before_it_failed() {
    let mut fx = Fixture::new("late-merges-failed");
    fx.set_var(
        "STAND_IN_STDOUT",
        "reconcile: recorded 1 late merge(s): box:12@2026-05-01T10:20:30.000Z\n",
    );
    fx.set_var("STAND_IN_EXIT", "1");
    let Swept::Failed { late_merges, .. } = fx.sweep() else {
        panic!("expected a failed sweep");
    };
    assert_eq!(late_merges, vec!["12".to_string()]);
}

#[test]
fn control_characters_in_a_carried_skipped_log_message_are_replaced() {
    let mut fx = Fixture::new("skipped-control");
    fx.set_var(
        "STAND_IN_STDERR",
        &format!("{SKIP_PREFIX}bad\x1b[31m.log\n"),
    );
    assert_eq!(
        fx.sweep(),
        Swept::Swept {
            project: "demo".into(),
            skipped_logs: vec!["bad\u{FFFD}[31m.log".into()],
            late_merges: vec![],
        }
    );
}

fn start_lines(path: &Path) -> usize {
    fs::read_to_string(path).map_or(0, |text| text.lines().count())
}

fn wait_for_starts(path: &Path, count: usize) {
    for _ in 0..500 {
        if start_lines(path) >= count {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("the launcher never reached {count} starts");
}

/// A fixture whose launcher records each start and then waits for the gate file.
fn gated(label: &str) -> (Fixture, PathBuf, PathBuf) {
    let mut fx = Fixture::new(label);
    let starts = fx.root.join("starts");
    let gate = fx.root.join("gate");
    fx.set_var("STAND_IN_STARTS", starts.to_str().unwrap());
    fx.set_var("STAND_IN_WAIT_FOR", gate.to_str().unwrap());
    (fx, starts, gate)
}

#[test]
fn a_second_sweep_while_one_runs_is_refused_and_the_launcher_starts_once() {
    let (fx, starts, gate) = gated("single-flight");
    let mut sweeper = Errands::default();
    let (tx, rx) = mpsc::channel();
    let limit = Duration::from_secs(20);
    assert_eq!(
        sweeper
            .start(
                LateMergeSweep,
                &fx.host,
                &fx.project,
                limit,
                read_credentials(&fx.host, &fx.project),
                tx.clone()
            )
            .unwrap(),
        Started::Started
    );
    wait_for_starts(&starts, 1);
    assert_eq!(
        sweeper
            .start(
                LateMergeSweep,
                &fx.host,
                &fx.project,
                limit,
                read_credentials(&fx.host, &fx.project),
                tx.clone()
            )
            .unwrap(),
        Started::AlreadyOut
    );
    fs::write(&gate, "").unwrap();
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(10)).unwrap(),
        Swept::Swept {
            project: "demo".into(),
            skipped_logs: vec![],
            late_merges: vec![],
        }
    );
    assert!(rx.recv_timeout(Duration::from_millis(500)).is_err());
    assert_eq!(start_lines(&starts), 1);

    assert_eq!(
        sweeper
            .start(
                LateMergeSweep,
                &fx.host,
                &fx.project,
                limit,
                read_credentials(&fx.host, &fx.project),
                tx
            )
            .unwrap(),
        Started::Started
    );
    rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(start_lines(&starts), 2);
}

#[test]
fn a_sweep_requested_on_receiving_swept_is_never_refused() {
    let (fx, starts, gate) = gated("resweep");
    fs::write(&gate, "").unwrap();
    let mut sweeper = Errands::default();
    let (tx, rx) = mpsc::channel();
    let limit = Duration::from_secs(20);
    for round in 1..=3 {
        assert_eq!(
            sweeper
                .start(
                    LateMergeSweep,
                    &fx.host,
                    &fx.project,
                    limit,
                    read_credentials(&fx.host, &fx.project),
                    tx.clone()
                )
                .unwrap(),
            Started::Started,
            "round {round}"
        );
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(10)).unwrap(),
            Swept::Swept { .. }
        ));
    }
    assert_eq!(start_lines(&starts), 3);
}

#[test]
fn a_sweep_for_another_project_is_not_refused_by_a_running_one() {
    let (fx, starts, gate) = gated("two-projects");
    let mut sweeper = Errands::default();
    let (tx, rx) = mpsc::channel();
    let limit = Duration::from_secs(20);
    sweeper
        .start(
            LateMergeSweep,
            &fx.host,
            &fx.project,
            limit,
            read_credentials(&fx.host, &fx.project),
            tx.clone(),
        )
        .unwrap();
    wait_for_starts(&starts, 1);
    let other = Project {
        name: "other".into(),
        launcher: fx.project.launcher.clone(),
        runtime_bin: fx.project.runtime_bin.clone(),
        helper_bins: vec![],
        credentials: vec![],
        secrets_file: None,
    };
    assert_eq!(
        sweeper
            .start(
                LateMergeSweep,
                &fx.host,
                &other,
                limit,
                read_credentials(&fx.host, &other),
                tx
            )
            .unwrap(),
        Started::Started
    );
    fs::write(&gate, "").unwrap();
    let mut swept = Vec::new();
    for _ in 0..2 {
        match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            Swept::Swept { project, .. } => swept.push(project),
            other => panic!("unexpected message {other:?}"),
        }
    }
    swept.sort();
    assert_eq!(swept, ["demo", "other"]);
    assert_eq!(start_lines(&starts), 2);
}

#[test]
fn a_start_that_fails_does_not_leave_the_project_marked_running() {
    let mut fx = Fixture::new("start-error");
    let launcher = fx.project.launcher.clone();
    fx.project.launcher = PathBuf::from("stand_in");
    let mut sweeper = Errands::default();
    let (tx, rx) = mpsc::channel();
    let limit = Duration::from_secs(5);
    assert!(
        sweeper
            .start(
                LateMergeSweep,
                &fx.host,
                &fx.project,
                limit,
                read_credentials(&fx.host, &fx.project),
                tx.clone()
            )
            .is_err()
    );
    fx.project.launcher = launcher;
    assert_eq!(
        sweeper
            .start(
                LateMergeSweep,
                &fx.host,
                &fx.project,
                limit,
                read_credentials(&fx.host, &fx.project),
                tx
            )
            .unwrap(),
        Started::Started
    );
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(10)).unwrap(),
        Swept::Swept {
            project: "demo".into(),
            skipped_logs: vec![],
            late_merges: vec![],
        }
    );
}

#[test]
fn a_sweep_and_a_probe_for_the_same_project_run_together() {
    let (mut fx, starts, gate) = gated("with-probe");
    fx.set_var(
        "STAND_IN_STDOUT",
        r#"{"v":1,"kinds":{"work":{"ready":1},"research":{"ready":0},"recover":{"ready":0}},"error":null}"#,
    );
    let limit = Duration::from_secs(20);
    let mut errands = Errands::default();
    let (sweep_tx, sweep_rx) = mpsc::channel();
    let (probe_tx, probe_rx) = mpsc::channel();
    assert_eq!(
        errands
            .start(
                LateMergeSweep,
                &fx.host,
                &fx.project,
                limit,
                read_credentials(&fx.host, &fx.project),
                sweep_tx
            )
            .unwrap(),
        Started::Started
    );
    wait_for_starts(&starts, 1);
    assert_eq!(
        errands
            .start(
                AskForDemand,
                &fx.host,
                &fx.project,
                limit,
                read_credentials(&fx.host, &fx.project),
                probe_tx
            )
            .unwrap(),
        Started::Started
    );
    wait_for_starts(&starts, 2);

    fs::write(&gate, "").unwrap();
    sweep_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    probe_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(start_lines(&starts), 2);
}

#[test]
fn a_probe_running_does_not_refuse_a_sweep_for_the_same_project() {
    let (fx, starts, gate) = gated("probe-first");
    let limit = Duration::from_secs(20);
    let mut errands = Errands::default();
    let (sweep_tx, sweep_rx) = mpsc::channel();
    let (probe_tx, probe_rx) = mpsc::channel();
    assert_eq!(
        errands
            .start(
                AskForDemand,
                &fx.host,
                &fx.project,
                limit,
                read_credentials(&fx.host, &fx.project),
                probe_tx
            )
            .unwrap(),
        Started::Started
    );
    wait_for_starts(&starts, 1);
    assert_eq!(
        errands
            .start(
                LateMergeSweep,
                &fx.host,
                &fx.project,
                limit,
                read_credentials(&fx.host, &fx.project),
                sweep_tx
            )
            .unwrap(),
        Started::Started
    );
    wait_for_starts(&starts, 2);

    fs::write(&gate, "").unwrap();
    sweep_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    probe_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(start_lines(&starts), 2);
}

/// A kept log holding a skipped-log warning, at a path in a fresh fixture.
fn kept_log(label: &str) -> PathBuf {
    let fx = Fixture::new(label);
    let path = fx.root.join("katabatic-late-merge-sweep-1-0.log");
    fs::write(&path, format!("{SKIP_PREFIX}run-1.log: gone\n")).unwrap();
    path
}

#[test]
fn the_sweep_asks_for_late_merges_and_a_replacement_ends_it_early() {
    assert_eq!(LateMergeSweep.args(), ["late-merges"]);
    assert_eq!(LateMergeSweep::LOG, "late-merge-sweep");
    assert_eq!(LateMergeSweep::REPLACEMENT, Replacement::EndsEarly);
}

#[test]
fn reading_an_exit_zero_answers_swept_with_what_the_log_carried_and_removes_the_log() {
    let path = kept_log("read-swept");
    let read = LateMergeSweep::read(
        Report::Exited {
            project: "demo".into(),
            code: Some(0),
            signal: None,
        },
        &path,
    );
    assert_eq!(
        read,
        Read::Answer(Swept::Swept {
            project: "demo".into(),
            skipped_logs: vec!["run-1.log: gone".into()],
            late_merges: vec![],
        })
    );
    assert!(!path.exists());
}

#[test]
fn reading_any_other_exit_answers_a_failed_sweep_naming_the_kept_log() {
    for (code, signal) in [(Some(1), None), (None, Some(9))] {
        let path = kept_log("read-exited");
        let read = LateMergeSweep::read(
            Report::Exited {
                project: "demo".into(),
                code,
                signal,
            },
            &path,
        );
        assert_eq!(
            read,
            Read::Answer(Swept::Failed {
                project: "demo".into(),
                cause: Cause::Exited { code, signal },
                output: Some(path.clone()),
                skipped_logs: vec!["run-1.log: gone".into()],
                late_merges: vec![],
            })
        );
        assert!(path.exists());
    }
}

#[test]
fn reading_a_time_out_answers_a_failed_sweep_naming_the_kept_log() {
    let path = kept_log("read-timed-out");
    let time_limit = Duration::from_secs(7);
    let read = LateMergeSweep::read(
        Report::TimedOut {
            project: "demo".into(),
            time_limit,
        },
        &path,
    );
    assert_eq!(
        read,
        Read::Answer(Swept::Failed {
            project: "demo".into(),
            cause: Cause::TimedOut { time_limit },
            output: Some(path.clone()),
            skipped_logs: vec!["run-1.log: gone".into()],
            late_merges: vec![],
        })
    );
    assert!(path.exists());
}

#[test]
fn reading_a_hold_answers_a_failed_sweep_with_no_output_and_nothing_carried() {
    let path = kept_log("read-held");
    let read = LateMergeSweep::read(
        Report::Held {
            project: "demo".into(),
            missing: vec![vec!["GH_TOKEN".into()]],
            files: vec![],
        },
        &path,
    );
    assert_eq!(
        read,
        Read::Answer(Swept::Failed {
            project: "demo".into(),
            cause: Cause::MissingCredentials {
                missing: vec![vec!["GH_TOKEN".into()]],
                files: vec![],
            },
            output: None,
            skipped_logs: vec![],
            late_merges: vec![],
        })
    );
}

#[test]
fn the_state_directory_is_not_a_sweeps_answer() {
    let read = LateMergeSweep::read(
        Report::StateDirectory {
            project: "demo".into(),
            directory: StateDirectory::Unstamped,
        },
        &kept_log("read-directory"),
    );
    assert_eq!(read, Read::Nothing);
}
