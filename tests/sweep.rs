use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::launch::{Host, Project, Run, start, state_dir};
use katabatic::sweep::{Cause, Sweeper, Swept};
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
        Sweeper::new()
            .sweep(&self.host, &self.project, time_limit, tx)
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
        tx,
    )
    .unwrap();
    rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let child = read_record(&fx);

    assert_eq!(swept["args"], serde_json::json!(["late-merges"]));
    assert_eq!(
        swept["cwd"].as_str().unwrap(),
        state_dir(&fx.host, "demo").to_str().unwrap()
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
        }
    );
    let leftovers: Vec<_> = fs::read_dir(state_dir(&fx.host, "demo"))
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
    assert_eq!(output.parent().unwrap(), state_dir(&fx.host, "demo"));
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
    assert_eq!(output.parent().unwrap(), state_dir(&fx.host, "demo"));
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
            skipped_logs: vec!["open /state/logs/run-123.log: permission denied".into()],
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
        }
    );
}
