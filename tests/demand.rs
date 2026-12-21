use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::demand::{Cause, Prober, Reading};
use katabatic::launch::{Host, Project, Run, start, state_dir};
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
            extra_vars,
            secrets_file: None,
        };
        let project = Project {
            name: "demo".into(),
            launcher: stand_in(),
            runtime_bin: root.join("runtime-bin"),
            helper_bins: vec![],
            credential_names: vec![],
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
        Prober::new()
            .probe(&self.host, &self.project, Duration::from_secs(5), tx)
            .unwrap();
        rx.recv_timeout(Duration::from_secs(10))
            .expect("no reading from the probe")
    }
}

fn counts(work: u64, research: u64, recover: u64) -> Reading {
    Reading::Counts {
        project: "demo".into(),
        work,
        research,
        recover,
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

// spindrift's own golden line, cmd/launcher/demand_test.go at eced6598.
const SPINDRIFT_GOLDEN: &str = r#"{"v":1,"kinds":{"work":{"ready":2,"held_on_route":0,"held":[],"in_progress":{"unmarked":[],"marked_locked":[],"marked_free":[]}},"research":{"ready":1,"in_progress":{"unmarked":[],"marked_locked":[],"marked_free":[]}},"recover":{"ready":0}},"error":null}"#;

#[test]
fn spindrifts_own_golden_line_decodes() {
    let mut fx = Fixture::new("golden");
    fx.set_var("STAND_IN_STDOUT", SPINDRIFT_GOLDEN);
    assert_eq!(fx.probe(), counts(2, 1, 0));
}

#[test]
fn a_populated_record_decodes() {
    let mut fx = Fixture::new("populated");
    fx.set_var(
        "STAND_IN_STDOUT",
        r#"{"v":1,"kinds":{"work":{"ready":4,"held_on_route":1,"held":[{"issue":"7","blocker":"5","state":"open"}],"in_progress":{"unmarked":["8"],"marked_locked":["9"],"marked_free":["10"]}},"research":{"ready":0,"in_progress":{"unmarked":["11"],"marked_locked":[],"marked_free":[]}},"recover":{"ready":5}},"error":null}"#,
    );
    assert_eq!(fx.probe(), counts(4, 0, 5));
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
            signal: None
        }
    );
    assert_eq!(output.parent().unwrap(), state_dir(&fx.host, "demo"));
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
fn a_successful_probe_leaves_no_output_file_behind() {
    let mut fx = Fixture::new("discard");
    fx.set_var(
        "STAND_IN_STDOUT",
        r#"{"v":1,"kinds":{"work":{"ready":1},"research":{"ready":0},"recover":{"ready":0}},"error":null}"#,
    );
    assert_eq!(fx.probe(), counts(1, 0, 0));
    let leftovers: Vec<_> = fs::read_dir(state_dir(&fx.host, "demo"))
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
        },
        tx,
    )
    .unwrap();
    rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let child = read_record(&fx);

    assert_eq!(
        probed["args"],
        serde_json::json!(["demand", "--include-stranded"])
    );
    assert_eq!(
        probed["cwd"].as_str().unwrap(),
        state_dir(&fx.host, "demo").to_str().unwrap()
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
    assert_eq!(output.parent().unwrap(), state_dir(&fx.host, "demo"));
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
    Prober::new()
        .probe(&fx.host, &fx.project, limit, tx)
        .unwrap();
    let reading = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("no reading from a hung probe");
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
    fx.project.credential_names = vec!["GH_TOKEN".into()];
    assert_eq!(
        fx.probe(),
        Reading::CouldNotAsk {
            project: "demo".into(),
            cause: Cause::Held {
                missing: vec!["GH_TOKEN".into()],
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
