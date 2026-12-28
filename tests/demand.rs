use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::demand::{AskForDemand, BlockerState, Cause, Held, LauncherError, Reading};
use katabatic::errand::{Errand, Errands, Read, Replacement, Started};
use katabatic::launch::{Host, Project, Report, Run, read_credentials, start};
use katabatic::schedule::{InProgress, Kind, StateDirectory};
use katabatic::state_root::project_dir;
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
            "katabatic-demand-{label}-{}-{}-{nanos}",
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

    fn probe(&self) -> Reading {
        let (tx, rx) = mpsc::channel();
        Errands::default()
            .start(
                AskForDemand,
                &self.host,
                &self.project,
                Duration::from_secs(5),
                read_credentials(&self.host, &self.project),
                tx,
            )
            .unwrap();
        answer(&rx)
    }
}

/// The next reading that answers a probe; the state directory report before it is not one.
fn answer(rx: &mpsc::Receiver<Reading>) -> Reading {
    loop {
        match rx
            .recv_timeout(Duration::from_secs(10))
            .expect("no reading from the probe")
        {
            Reading::StateDirectory { .. } => {}
            reading => return reading,
        }
    }
}

fn counts(work: u64, research: u64, recover: u64) -> Reading {
    Reading::Counts {
        project: "demo".into(),
        work,
        research,
        recover,
        in_progress: BTreeMap::from([
            (Kind::Research, InProgress::default()),
            (Kind::Work, InProgress::default()),
        ]),
        held: vec![],
        held_on_route: 0,
    }
}

#[test]
fn a_scripted_answer_yields_its_counts() {
    let mut fx = Fixture::new("counts");
    fx.set_var(
        "STAND_IN_STDOUT",
        r#"{"v":1,"kinds":{"work":{"ready":3},"research":{"ready":2},"recover":{"ready":1}},"error":null}"#,
    );
    assert_eq!(fx.probe(), counts(3, 2, 1));
}

#[test]
fn zero_counts_are_an_answer() {
    let mut fx = Fixture::new("zero");
    fx.set_var(
        "STAND_IN_STDOUT",
        r#"{"v":1,"kinds":{"work":{"ready":0},"research":{"ready":0},"recover":{"ready":0}},"error":null}"#,
    );
    assert_eq!(fx.probe(), counts(0, 0, 0));
}

// spindrift's own golden line, cmd/launcher/demand_test.go at dda6afe9.
const SPINDRIFT_GOLDEN: &str = r#"{"v":1,"kinds":{"work":{"ready":2,"held_on_route":0,"held":[],"in_progress":{"unmarked":[],"marked_locked":[],"marked_free":[]}},"research":{"ready":1,"in_progress":{"unmarked":[],"marked_locked":[],"marked_free":[]}},"recover":{"ready":0}},"error":null}"#;

#[test]
fn spindrifts_own_golden_line_decodes() {
    let mut fx = Fixture::new("golden");
    fx.set_var("STAND_IN_STDOUT", SPINDRIFT_GOLDEN);
    assert_eq!(fx.probe(), counts(2, 1, 0));
}

#[test]
fn the_probe_reports_the_state_directory_before_its_reading() {
    let mut fx = Fixture::new("state-directory-first");
    fx.set_var("STAND_IN_STDOUT", SPINDRIFT_GOLDEN);
    let (tx, rx) = mpsc::channel();
    Errands::default()
        .start(
            AskForDemand,
            &fx.host,
            &fx.project,
            Duration::from_secs(5),
            read_credentials(&fx.host, &fx.project),
            tx,
        )
        .unwrap();
    let wait = Duration::from_secs(10);
    let Reading::StateDirectory { project, directory } = rx.recv_timeout(wait).unwrap() else {
        panic!("expected the state directory first");
    };
    assert_eq!(project, "demo");
    assert!(matches!(directory, StateDirectory::Created { .. }));
    assert_eq!(rx.recv_timeout(wait).unwrap(), counts(2, 1, 0));
}

#[test]
fn a_probe_that_fails_to_start_still_reports_the_state_directory_it_created() {
    let mut fx = Fixture::new("start-fails");
    fx.project.launcher = fx.root.join("no-such-launcher");
    let (tx, rx) = mpsc::channel();
    let result = Errands::default().start(
        AskForDemand,
        &fx.host,
        &fx.project,
        Duration::from_secs(5),
        read_credentials(&fx.host, &fx.project),
        tx,
    );
    assert!(result.is_err());
    let Reading::StateDirectory { project, directory } =
        rx.recv_timeout(Duration::from_secs(10)).unwrap()
    else {
        panic!("expected the state directory");
    };
    assert_eq!(project, "demo");
    assert!(matches!(directory, StateDirectory::Created { .. }));
    assert!(project_dir(&fx.host.state_root, "demo").is_dir());
}

fn ids(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| id.to_string()).collect()
}

#[test]
fn each_kinds_in_progress_issues_are_reported_in_their_group() {
    let mut fx = Fixture::new("in-progress");
    fx.set_var(
        "STAND_IN_STDOUT",
        r#"{"v":1,"kinds":{"work":{"ready":0,"held_on_route":0,"held":[],"in_progress":{"unmarked":["8"],"marked_locked":["9"],"marked_free":["10"]}},"research":{"ready":0,"in_progress":{"unmarked":["11","12"],"marked_locked":["13"],"marked_free":["14"]}},"recover":{"ready":0}},"error":null}"#,
    );
    let Reading::Counts { in_progress, .. } = fx.probe() else {
        panic!("expected Counts");
    };
    assert_eq!(
        in_progress.get(&Kind::Work),
        Some(&InProgress {
            untraced: ids(&["8"]),
            live: ids(&["9"]),
            stranded: ids(&["10"]),
        })
    );
    assert_eq!(
        in_progress.get(&Kind::Research),
        Some(&InProgress {
            untraced: ids(&["11", "12"]),
            live: ids(&["13"]),
            stranded: ids(&["14"]),
        })
    );
}

#[test]
fn held_issues_are_reported_with_their_blocker_and_the_blockers_state() {
    let mut fx = Fixture::new("held-issues");
    fx.set_var(
        "STAND_IN_STDOUT",
        r#"{"v":1,"kinds":{"work":{"ready":0,"held_on_route":2,"held":[{"issue":"7","blocker":"other/repo#5","state":"open"},{"issue":"8","blocker":"other/repo#6","state":"unreadable","error":"tracker said no"}],"in_progress":{"unmarked":[],"marked_locked":[],"marked_free":[]}},"research":{"ready":0,"in_progress":{"unmarked":[],"marked_locked":[],"marked_free":[]}},"recover":{"ready":0}},"error":null}"#,
    );
    let Reading::Counts {
        held,
        held_on_route,
        ..
    } = fx.probe()
    else {
        panic!("expected Counts");
    };
    assert_eq!(held_on_route, 2);
    assert_eq!(
        held,
        vec![
            Held {
                issue: "7".into(),
                blocker: "other/repo#5".into(),
                state: BlockerState::Open,
                error: None,
            },
            Held {
                issue: "8".into(),
                blocker: "other/repo#6".into(),
                state: BlockerState::Unreadable,
                error: Some("tracker said no".into()),
            },
        ]
    );
}

#[test]
fn a_full_record_yields_its_counts_and_lists_in_one_reading() {
    let mut fx = Fixture::new("full-record");
    fx.set_var(
        "STAND_IN_STDOUT",
        r#"{"v":1,"kinds":{"work":{"ready":3,"held_on_route":4,"held":[{"issue":"7","blocker":"other/repo#5","state":"open"},{"issue":"8","blocker":"other/repo#6","state":"unreadable","error":"tracker said no"}],"in_progress":{"unmarked":["8"],"marked_locked":["9"],"marked_free":["10"]}},"research":{"ready":2,"in_progress":{"unmarked":["11","12"],"marked_locked":["13"],"marked_free":["14"]}},"recover":{"ready":1}},"error":null}"#,
    );
    assert_eq!(
        fx.probe(),
        Reading::Counts {
            project: "demo".into(),
            work: 3,
            research: 2,
            recover: 1,
            in_progress: BTreeMap::from([
                (
                    Kind::Research,
                    InProgress {
                        untraced: ids(&["11", "12"]),
                        live: ids(&["13"]),
                        stranded: ids(&["14"]),
                    },
                ),
                (
                    Kind::Work,
                    InProgress {
                        untraced: ids(&["8"]),
                        live: ids(&["9"]),
                        stranded: ids(&["10"]),
                    },
                ),
            ]),
            held: vec![
                Held {
                    issue: "7".into(),
                    blocker: "other/repo#5".into(),
                    state: BlockerState::Open,
                    error: None,
                },
                Held {
                    issue: "8".into(),
                    blocker: "other/repo#6".into(),
                    state: BlockerState::Unreadable,
                    error: Some("tracker said no".into()),
                },
            ],
            held_on_route: 4,
        }
    );
}

#[test]
fn a_blocker_state_spindrift_did_not_define_makes_the_record_undecodable() {
    let mut fx = Fixture::new("held-unknown-state");
    fx.set_var(
        "STAND_IN_STDOUT",
        r#"{"v":1,"kinds":{"work":{"ready":1,"held":[{"issue":"7","blocker":"5","state":"closed"}]},"research":{"ready":0},"recover":{"ready":0}},"error":null}"#,
    );
    let Reading::CouldNotAsk { cause, .. } = fx.probe() else {
        panic!("expected CouldNotAsk");
    };
    assert_eq!(cause, Cause::Undecodable);
}

#[test]
fn noise_on_stderr_beside_the_record_does_not_break_decoding() {
    let mut fx = Fixture::new("noise");
    fx.set_var("STAND_IN_STDERR", "warning: something {odd}\nnot json\n");
    fx.set_var(
        "STAND_IN_STDOUT",
        r#"{"v":1,"kinds":{"work":{"ready":1},"research":{"ready":1},"recover":{"ready":1}},"error":null}
"#,
    );
    assert_eq!(fx.probe(), counts(1, 1, 1));
}

#[test]
fn a_failed_ask_is_could_not_ask_and_keeps_the_output() {
    let mut fx = Fixture::new("failure");
    let message = r#"{"v":1,"error":{"class":"tracker","message":"boom"}}"#;
    fx.set_var("STAND_IN_STDOUT", message);
    fx.set_var("STAND_IN_EXIT", "3");
    let Reading::CouldNotAsk {
        project,
        cause,
        output: Some(output),
    } = fx.probe()
    else {
        panic!("expected CouldNotAsk naming an output file");
    };
    assert_eq!(project, "demo");
    assert_eq!(
        cause,
        Cause::Exited {
            code: Some(3),
            signal: None,
            error: Some(LauncherError {
                class: "tracker".into(),
                message: "boom".into()
            })
        }
    );
    assert_eq!(
        output.parent().unwrap(),
        project_dir(&fx.host.state_root, "demo")
    );
    assert!(
        output
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("katabatic-")
    );
    assert!(fs::read_to_string(&output).unwrap().contains(message));
}

#[test]
fn a_record_of_another_version_carries_no_error_on_a_failed_ask() {
    let mut fx = Fixture::new("failure-v2");
    fx.set_var(
        "STAND_IN_STDOUT",
        r#"{"v":2,"error":{"class":"tracker","message":"boom"}}"#,
    );
    fx.set_var("STAND_IN_EXIT", "3");
    let Reading::CouldNotAsk { cause, .. } = fx.probe() else {
        panic!("expected CouldNotAsk");
    };
    assert_eq!(
        cause,
        Cause::Exited {
            code: Some(3),
            signal: None,
            error: None
        }
    );
}

#[test]
fn a_successful_probe_leaves_no_output_file_behind() {
    let mut fx = Fixture::new("discard");
    fx.set_var(
        "STAND_IN_STDOUT",
        r#"{"v":1,"kinds":{"work":{"ready":1},"research":{"ready":0},"recover":{"ready":0}},"error":null}"#,
    );
    assert_eq!(fx.probe(), counts(1, 0, 0));
    let leftovers: Vec<_> = fs::read_dir(project_dir(&fx.host.state_root, "demo"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("katabatic-demand"))
        .collect();
    assert!(leftovers.is_empty(), "left behind: {leftovers:?}");
}

fn read_record(fx: &Fixture) -> Value {
    serde_json::from_slice(&fs::read(fx.root.join("record.json")).unwrap()).unwrap()
}

#[test]
fn the_launcher_is_asked_to_demand_in_the_state_dir_with_a_childs_environment() {
    let mut fx = Fixture::new("record");
    fx.set_var(
        "STAND_IN_STDOUT",
        r#"{"v":1,"kinds":{"work":{"ready":0},"research":{"ready":0},"recover":{"ready":0}},"error":null}"#,
    );
    fx.probe();
    let probed = read_record(&fx);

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

    assert_eq!(
        probed["args"],
        serde_json::json!(["demand", "--include-stranded", "--answer-cache"])
    );
    assert_eq!(
        probed["cwd"].as_str().unwrap(),
        project_dir(&fx.host.state_root, "demo").to_str().unwrap()
    );
    assert_eq!(probed["env"], child["env"]);
}

// 2026-12-21T15:04:05Z: 20808 days since the epoch, plus 15:04:05.
const RESET_EPOCH_SECS: u64 = 20808 * 86_400 + 15 * 3_600 + 4 * 60 + 5;

#[test]
fn a_rate_limit_refusal_with_a_reset_carries_the_reset_and_keeps_the_output() {
    let mut fx = Fixture::new("rate-limited");
    let message = r#"{"v":1,"error":{"class":"rate_limited","message":"rate limited","reset":"2026-12-21T15:04:05Z"}}"#;
    fx.set_var("STAND_IN_STDOUT", message);
    fx.set_var("STAND_IN_EXIT", "4");
    let Reading::RateLimited {
        project,
        reset,
        output,
    } = fx.probe()
    else {
        panic!("expected RateLimited");
    };
    assert_eq!(project, "demo");
    assert_eq!(
        reset,
        Some(UNIX_EPOCH + Duration::from_secs(RESET_EPOCH_SECS))
    );
    assert_eq!(
        output.parent().unwrap(),
        project_dir(&fx.host.state_root, "demo")
    );
    assert!(fs::read_to_string(&output).unwrap().contains(message));
}

fn rate_limited_with(fx: &mut Fixture, error: &str, exit: &str) -> Reading {
    fx.set_var("STAND_IN_STDOUT", &format!(r#"{{"v":1,"error":{error}}}"#));
    fx.set_var("STAND_IN_EXIT", exit);
    fx.probe()
}

#[test]
fn a_rate_limit_refusal_without_a_usable_reset_is_still_rate_limited() {
    for (label, error) in [
        ("none", r#"{"class":"rate_limited","message":"slow down"}"#),
        (
            "garbled",
            r#"{"class":"rate_limited","message":"m","reset":"tomorrow"}"#,
        ),
        (
            "month",
            r#"{"class":"rate_limited","message":"m","reset":"2026-13-21T15:04:05Z"}"#,
        ),
    ] {
        let mut fx = Fixture::new(&format!("rl-{label}"));
        let reading = rate_limited_with(&mut fx, error, "4");
        assert!(
            matches!(reading, Reading::RateLimited { reset: None, .. }),
            "{label}: {reading:?}"
        );
    }
}

#[test]
fn the_rate_limit_class_needs_the_rate_limit_exit_code_to_count() {
    let mut fx = Fixture::new("rl-wrong-exit");
    let reading = rate_limited_with(&mut fx, r#"{"class":"rate_limited","message":"m"}"#, "3");
    assert!(
        matches!(reading, Reading::CouldNotAsk { .. }),
        "{reading:?}"
    );
}

#[test]
fn a_probe_that_hangs_is_ended_and_could_not_ask_with_its_output_kept() {
    let mut fx = Fixture::new("hang");
    fx.set_var("STAND_IN_STDOUT", "asking...\n");
    fx.set_var("STAND_IN_HANG", "1");
    let limit = Duration::from_millis(300);
    let (tx, rx) = mpsc::channel();
    Errands::default()
        .start(
            AskForDemand,
            &fx.host,
            &fx.project,
            limit,
            read_credentials(&fx.host, &fx.project),
            tx,
        )
        .unwrap();
    let reading = answer(&rx);
    let Reading::CouldNotAsk {
        project,
        cause,
        output: Some(output),
    } = reading
    else {
        panic!("expected CouldNotAsk naming an output file, got {reading:?}");
    };
    assert_eq!(project, "demo");
    assert_eq!(cause, Cause::TimedOut { time_limit: limit });
    assert!(fs::read_to_string(&output).unwrap().contains("asking..."));
}

#[test]
fn a_held_project_is_could_not_ask_and_the_launcher_never_starts() {
    let mut fx = Fixture::new("held");
    let secrets = fx.root.join("host.secrets");
    fs::write(&secrets, "OTHER=1\n").unwrap();
    fs::set_permissions(&secrets, fs::Permissions::from_mode(0o600)).unwrap();
    fx.host.secrets_file = Some(secrets);
    fx.project.credentials = vec![vec!["GH_TOKEN".into()]];
    assert_eq!(
        fx.probe(),
        Reading::CouldNotAsk {
            project: "demo".into(),
            cause: Cause::Held {
                missing: vec![vec!["GH_TOKEN".into()]],
                files: vec![],
            },
            output: None,
        }
    );
    assert!(!fx.root.join("record.json").exists());
}

#[test]
fn an_exit_zero_without_a_version_one_record_is_undecodable_never_counts() {
    let counts_v2 = r#"{"v":2,"kinds":{"work":{"ready":3},"research":{"ready":2},"recover":{"ready":1}},"error":null}"#;
    for (label, stdout) in [("garbage", "not json\n"), ("v2", counts_v2)] {
        let mut fx = Fixture::new(&format!("undecodable-{label}"));
        fx.set_var("STAND_IN_STDOUT", stdout);
        let Reading::CouldNotAsk {
            cause,
            output: Some(output),
            ..
        } = fx.probe()
        else {
            panic!("{label}: expected CouldNotAsk naming an output file");
        };
        assert_eq!(cause, Cause::Undecodable, "{label}");
        assert!(fs::read_to_string(&output).unwrap().contains(stdout.trim()));
    }
}

#[test]
fn a_reset_in_january_and_february_is_read_in_its_own_year() {
    // 2024-02-29T00:00:00Z: 19723 days to 2024-01-01, plus 31 + 28.
    let mut fx = Fixture::new("rl-leap");
    let reading = rate_limited_with(
        &mut fx,
        r#"{"class":"rate_limited","message":"m","reset":"2024-02-29T00:00:00Z"}"#,
        "4",
    );
    let Reading::RateLimited { reset, .. } = reading else {
        panic!("expected RateLimited, got {reading:?}");
    };
    assert_eq!(
        reset,
        Some(UNIX_EPOCH + Duration::from_secs((19_723 + 31 + 28) * 86_400))
    );
}

#[test]
fn a_reset_on_a_day_the_month_does_not_have_is_not_usable() {
    for (label, reset) in [
        ("feb-31", "2026-02-31T00:00:00Z"),
        ("feb-29-common-year", "2026-02-29T00:00:00Z"),
        ("feb-29-century", "2100-02-29T00:00:00Z"),
        ("apr-31", "2026-04-31T00:00:00Z"),
    ] {
        let mut fx = Fixture::new(&format!("rl-{label}"));
        let error = format!(r#"{{"class":"rate_limited","message":"m","reset":"{reset}"}}"#);
        let reading = rate_limited_with(&mut fx, &error, "4");
        assert!(
            matches!(reading, Reading::RateLimited { reset: None, .. }),
            "{label}: {reading:?}"
        );
    }
}

const COUNTS_ANSWER: &str = r#"{"v":1,"kinds":{"work":{"ready":1},"research":{"ready":0},"recover":{"ready":0}},"error":null}"#;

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

fn gated(label: &str) -> (Fixture, PathBuf, PathBuf) {
    let mut fx = Fixture::new(label);
    let starts = fx.root.join("starts");
    let gate = fx.root.join("gate");
    fx.set_var("STAND_IN_STARTS", starts.to_str().unwrap());
    fx.set_var("STAND_IN_WAIT_FOR", gate.to_str().unwrap());
    fx.set_var("STAND_IN_STDOUT", COUNTS_ANSWER);
    (fx, starts, gate)
}

#[test]
fn a_second_probe_while_one_runs_is_refused_and_the_one_reading_answers_both() {
    let (fx, starts, gate) = gated("single-flight");
    let mut errands = Errands::default();
    let (tx, rx) = mpsc::channel();
    let limit = Duration::from_secs(20);
    assert_eq!(
        errands
            .start(
                AskForDemand,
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
        errands
            .start(
                AskForDemand,
                &fx.host,
                &fx.project,
                limit,
                read_credentials(&fx.host, &fx.project),
                tx
            )
            .unwrap(),
        Started::AlreadyOut
    );
    fs::write(&gate, "").unwrap();
    assert_eq!(answer(&rx), counts(1, 0, 0));
    assert!(rx.recv_timeout(Duration::from_millis(500)).is_err());
    assert_eq!(start_lines(&starts), 1);
}

#[test]
fn a_probe_requested_on_receiving_a_reading_is_never_refused() {
    let (fx, starts, gate) = gated("reprobe");
    fs::write(&gate, "").unwrap();
    let mut errands = Errands::default();
    let (tx, rx) = mpsc::channel();
    let limit = Duration::from_secs(20);
    for round in 1..=3 {
        assert_eq!(
            errands
                .start(
                    AskForDemand,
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
        assert_eq!(answer(&rx), counts(1, 0, 0));
    }
    assert_eq!(start_lines(&starts), 3);
}

#[test]
fn a_probe_for_another_project_is_not_refused_by_a_running_one() {
    let (fx, starts, gate) = gated("two-projects");
    let mut errands = Errands::default();
    let (tx, rx) = mpsc::channel();
    let limit = Duration::from_secs(20);
    errands
        .start(
            AskForDemand,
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
        errands
            .start(
                AskForDemand,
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
    for _ in 0..2 {
        answer(&rx);
    }
    assert_eq!(start_lines(&starts), 2);
}

#[test]
fn a_start_that_fails_does_not_leave_the_project_marked_running() {
    let mut fx = Fixture::new("start-error");
    fx.set_var("STAND_IN_STDOUT", COUNTS_ANSWER);
    let launcher = fx.project.launcher.clone();
    fx.project.launcher = PathBuf::from("stand_in");
    let mut errands = Errands::default();
    let (tx, rx) = mpsc::channel();
    let limit = Duration::from_secs(5);
    assert!(
        errands
            .start(
                AskForDemand,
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
        errands
            .start(
                AskForDemand,
                &fx.host,
                &fx.project,
                limit,
                read_credentials(&fx.host, &fx.project),
                tx
            )
            .unwrap(),
        Started::Started
    );
    assert_eq!(answer(&rx), counts(1, 0, 0));
}

fn demand_outputs(fx: &Fixture) -> Vec<String> {
    fs::read_dir(project_dir(&fx.host.state_root, "demo"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("katabatic-demand"))
        .collect()
}

#[test]
fn a_launcher_that_cannot_spawn_leaves_no_output_file() {
    let mut fx = Fixture::new("no-launcher");
    fx.project.launcher = fx.root.join("no-such-launcher");
    let (tx, _rx) = mpsc::channel();
    assert!(
        Errands::default()
            .start(
                AskForDemand,
                &fx.host,
                &fx.project,
                Duration::from_secs(5),
                read_credentials(&fx.host, &fx.project),
                tx
            )
            .is_err()
    );
    let leftovers = demand_outputs(&fx);
    assert!(leftovers.is_empty(), "left behind: {leftovers:?}");
}

#[test]
fn a_kept_output_file_is_private_to_its_owner() {
    let mut fx = Fixture::new("private");
    fx.set_var("STAND_IN_STDOUT", "not an answer");
    fx.set_var("STAND_IN_EXIT", "3");
    let Reading::CouldNotAsk {
        output: Some(output),
        ..
    } = fx.probe()
    else {
        panic!("expected CouldNotAsk naming an output file");
    };
    let mode = fs::metadata(&output).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

/// A kept log holding `contents`, at a path in a fresh fixture.
fn kept_log(label: &str, contents: &str) -> PathBuf {
    let fx = Fixture::new(label);
    let path = fx.root.join("katabatic-demand-1-0.log");
    fs::write(&path, contents).unwrap();
    path
}

#[test]
fn the_probe_asks_for_demand_and_a_replacement_ends_it_early() {
    assert_eq!(
        AskForDemand.args(),
        ["demand", "--include-stranded", "--answer-cache"]
    );
    assert_eq!(AskForDemand::LOG, "demand");
    assert_eq!(AskForDemand::REPLACEMENT, Replacement::EndsEarly);
}

#[test]
fn reading_an_exit_zero_with_a_record_answers_its_counts_and_removes_the_log() {
    let path = kept_log("read-counts", COUNTS_ANSWER);
    let read = AskForDemand::read(
        Report::Exited {
            project: "demo".into(),
            code: Some(0),
            signal: None,
        },
        &path,
    );
    assert_eq!(read, Read::Answer(counts(1, 0, 0)));
    assert!(!path.exists());
}

#[test]
fn reading_a_failed_exit_answers_could_not_ask_naming_the_kept_log() {
    let message = r#"{"v":1,"error":{"class":"tracker","message":"boom"}}"#;
    let path = kept_log("read-failed", message);
    let read = AskForDemand::read(
        Report::Exited {
            project: "demo".into(),
            code: Some(3),
            signal: None,
        },
        &path,
    );
    assert_eq!(
        read,
        Read::Answer(Reading::CouldNotAsk {
            project: "demo".into(),
            cause: Cause::Exited {
                code: Some(3),
                signal: None,
                error: Some(LauncherError {
                    class: "tracker".into(),
                    message: "boom".into()
                })
            },
            output: Some(path.clone()),
        })
    );
    assert!(path.exists());
}

#[test]
fn reading_a_time_out_answers_could_not_ask_naming_the_kept_log() {
    let path = kept_log("read-timed-out", "asking...\n");
    let time_limit = Duration::from_secs(7);
    let read = AskForDemand::read(
        Report::TimedOut {
            project: "demo".into(),
            time_limit,
        },
        &path,
    );
    assert_eq!(
        read,
        Read::Answer(Reading::CouldNotAsk {
            project: "demo".into(),
            cause: Cause::TimedOut { time_limit },
            output: Some(path.clone()),
        })
    );
    assert!(path.exists());
}

#[test]
fn reading_a_hold_answers_could_not_ask_with_no_output() {
    let read = AskForDemand::read(
        Report::Held {
            project: "demo".into(),
            missing: vec![vec!["GH_TOKEN".into()]],
            files: vec![],
        },
        &kept_log("read-held", COUNTS_ANSWER),
    );
    assert_eq!(
        read,
        Read::Answer(Reading::CouldNotAsk {
            project: "demo".into(),
            cause: Cause::Held {
                missing: vec![vec!["GH_TOKEN".into()]],
                files: vec![],
            },
            output: None,
        })
    );
}
