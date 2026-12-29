use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::errand::{Errand, Errands, Read, Replacement};
use katabatic::launch::{Host, Project, Report};
use katabatic::runtime_check::{self, CheckRuntime, Checking, RuntimeChecked};
use katabatic::schedule::StateDirectory;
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
            "katabatic-runtime-check-{label}-{}-{}-{nanos}",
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
            katabatic_bins: vec![root.join("katabatic-bin")],
            secret_command_bins: vec![],
            extra_vars,
            git_config: root.join("gitconfig"),
            secrets_file: Some(root.join("host-secrets")),
        };
        let project = Project {
            name: "demo".into(),
            launcher: stand_in(),
            runtime_bin: root.join("runtime-bin"),
            helper_bins: vec![root.join("helper-bin")],
            credentials: vec![vec!["GH_TOKEN".into()]],
            optional: vec![],
            secrets_file: Some(root.join("project-secrets")),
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

    fn check(&self) -> RuntimeChecked {
        self.check_within(false, Duration::from_secs(5))
    }

    fn check_within(&self, require_delegation: bool, time_limit: Duration) -> RuntimeChecked {
        let (tx, rx) = mpsc::channel();
        Errands::default()
            .start_uncredentialed(
                CheckRuntime { require_delegation },
                &self.host,
                &self.project,
                time_limit,
                tx,
            )
            .unwrap();
        loop {
            match rx
                .recv_timeout(Duration::from_secs(10))
                .expect("no answer from the check")
            {
                Checking::Checked(checked) => return checked,
                Checking::StateDirectory { .. } => {}
            }
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

const PASSING: &str = r#"{"v":1,"pass":true,"rows":[{"name":"runtime","outcome":"pass","output":"runtime \"bwrap\" found on PATH","remedy":""}]}"#;

#[test]
fn a_passing_document_is_reported_passed_naming_the_kept_file_despite_stderr_text() {
    let mut fx = Fixture::new("passed");
    fx.set_var("STAND_IN_STDOUT", &format!("{PASSING}\n"));
    fx.set_var("STAND_IN_STDERR", "doctor: warming up\n");
    let checked = fx.check();

    assert_eq!(checked.project, "demo");
    assert_eq!(checked.result, runtime_check::Outcome::Passed);
    assert_eq!(
        checked.output.parent().unwrap(),
        project_dir(&fx.host.state_root, "demo")
    );
    assert!(
        checked
            .output
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("katabatic-runtime-check-")
    );
    let text = fs::read_to_string(&checked.output).unwrap();
    assert!(text.contains(PASSING), "{text:?}");
    assert!(text.contains("doctor: warming up"), "{text:?}");
}

/// The lines of spindrift's own fixture of what `doctor --runtime-only` writes.
fn fixture_documents() -> Vec<Value> {
    let src = std::env::var("KATABATIC_SPINDRIFT_SRC").expect(
        "KATABATIC_SPINDRIFT_SRC must name the pinned spindrift source; \
         run the tests inside `nix develop .#ci`",
    );
    let path = Path::new(&src).join("contracts/doctor-runtime-only/records.jsonl");
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn each_failing_document_of_spindrifts_fixture_is_reported_failed_with_its_fail_rows_only() {
    let documents = fixture_documents();
    let mut failing = 0;
    for document in documents.iter().filter(|d| d["pass"] == false) {
        failing += 1;
        let mut fx = Fixture::new("failed");
        fx.set_var("STAND_IN_STDOUT", &format!("{document}\n"));
        fx.set_var("STAND_IN_EXIT", "1");
        let checked = fx.check();

        let rows: Vec<runtime_check::FailingRow> = document["rows"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["outcome"] == "fail")
            .map(|row| runtime_check::FailingRow {
                name: row["name"].as_str().unwrap().to_string(),
                output: row["output"].as_str().unwrap().to_string(),
                remedy: row["remedy"].as_str().unwrap().to_string(),
            })
            .collect();
        assert!(!rows.is_empty(), "a failing fixture line has a fail row");
        assert_eq!(checked.result, runtime_check::Outcome::Failed { rows });
        assert_eq!(
            checked.output.parent().unwrap(),
            project_dir(&fx.host.state_root, "demo")
        );
        assert!(checked.output.is_file());
    }
    assert!(failing > 0, "the fixture holds no failing document");
}

#[test]
fn each_passing_document_of_spindrifts_fixture_is_reported_passed() {
    let documents = fixture_documents();
    let mut passing = 0;
    for document in documents.iter().filter(|d| d["pass"] == true) {
        passing += 1;
        let mut fx = Fixture::new("fixture-passed");
        fx.set_var("STAND_IN_STDOUT", &format!("{document}\n"));
        assert_eq!(fx.check().result, runtime_check::Outcome::Passed);
    }
    assert!(passing > 0, "the fixture holds no passing document");
}

#[test]
fn a_check_that_exits_with_only_text_is_reported_no_result_naming_the_kept_file() {
    let mut fx = Fixture::new("unread");
    fx.set_var("STAND_IN_STDERR", "doctor: unknown flag --runtime-only\n");
    fx.set_var("STAND_IN_EXIT", "1");
    let checked = fx.check();

    assert_eq!(checked.result, runtime_check::Outcome::NoResult);
    assert_eq!(
        checked.output.parent().unwrap(),
        project_dir(&fx.host.state_root, "demo")
    );
    let text = fs::read_to_string(&checked.output).unwrap();
    assert!(
        text.contains("doctor: unknown flag --runtime-only"),
        "{text:?}"
    );
}

#[test]
fn a_passing_document_from_a_check_that_exits_non_zero_is_reported_no_result() {
    let mut fx = Fixture::new("pass-nonzero");
    fx.set_var("STAND_IN_STDOUT", &format!("{PASSING}\n"));
    fx.set_var("STAND_IN_EXIT", "1");

    assert_eq!(fx.check().result, runtime_check::Outcome::NoResult);
}

#[test]
fn a_document_with_an_unknown_version_is_ignored_and_reported_no_result() {
    let mut fx = Fixture::new("version-two");
    fx.set_var(
        "STAND_IN_STDOUT",
        &format!("{}\n", PASSING.replacen(r#""v":1"#, r#""v":2"#, 1)),
    );

    assert_eq!(fx.check().result, runtime_check::Outcome::NoResult);
}

fn exited(code: Option<i32>) -> Report {
    Report::Exited {
        project: "demo".into(),
        code,
        signal: None,
    }
}

fn check_runtime() -> CheckRuntime {
    CheckRuntime {
        require_delegation: false,
    }
}

fn read_answer(report: Report, path: &Path) -> RuntimeChecked {
    match check_runtime().read(report, path) {
        Read::Answer(Checking::Checked(checked)) => {
            assert_eq!(checked.project, "demo");
            assert_eq!(checked.output, path);
            checked
        }
        other => panic!("not an answer: {other:?}"),
    }
}

#[test]
fn reading_a_time_out_answers_timed_out() {
    let time_limit = Duration::from_secs(7);
    let report = Report::TimedOut {
        project: "demo".into(),
        time_limit,
    };
    assert_eq!(
        read_answer(report, Path::new("/kept/runtime-check.log")).result,
        runtime_check::Outcome::TimedOut { time_limit }
    );
}

#[test]
fn reading_the_state_directory_is_heard_before_the_answer() {
    let directory = StateDirectory::Created { stamped_at_unix: 5 };
    let read = check_runtime().read(
        Report::StateDirectory {
            project: "demo".into(),
            directory,
        },
        Path::new("/kept/runtime-check.log"),
    );
    assert_eq!(
        read,
        Read::Before(Checking::StateDirectory {
            project: "demo".into(),
            directory
        })
    );
}

#[test]
fn reading_an_exit_zero_with_a_passing_document_in_the_kept_file_answers_passed() {
    let fx = Fixture::new("read-passed");
    let kept = fx.root.join("kept.log");
    fs::write(&kept, format!("doctor: warming up\n{PASSING}\n")).unwrap();

    assert_eq!(
        read_answer(exited(Some(0)), &kept).result,
        runtime_check::Outcome::Passed
    );
}

#[test]
fn reading_an_exit_with_no_kept_file_answers_no_result() {
    let fx = Fixture::new("read-missing");

    assert_eq!(
        read_answer(exited(Some(0)), &fx.root.join("absent.log")).result,
        runtime_check::Outcome::NoResult
    );
}

#[test]
fn a_runtime_check_is_asked_for_the_runtime_only_doctor_and_a_replacement_waits_for_it() {
    let delegating = CheckRuntime {
        require_delegation: true,
    };
    assert_eq!(check_runtime().args(), ["doctor", "--runtime-only"]);
    assert_eq!(
        delegating.args(),
        ["doctor", "--runtime-only", "--require-cgroup-delegation"]
    );
    assert!(check_runtime().path_tail().is_empty());
    assert_eq!(CheckRuntime::REPLACEMENT, Replacement::WaitsFor);
}
