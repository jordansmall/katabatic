use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::launch::{Host, Project, state_dir};
use katabatic::runtime_check::{self, RuntimeChecked};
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
        self.check_with(false)
    }

    fn check_with(&self, require_delegation: bool) -> RuntimeChecked {
        let (tx, rx) = mpsc::channel();
        let (directories, _) = mpsc::channel();
        runtime_check::check(
            &self.host,
            &self.project,
            require_delegation,
            Duration::from_secs(5),
            tx,
            directories,
        )
        .unwrap();
        rx.recv_timeout(Duration::from_secs(10))
            .expect("no message from the check")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn read_record(fx: &Fixture) -> Value {
    serde_json::from_slice(&fs::read(fx.root.join("record.json")).unwrap()).unwrap()
}

#[test]
fn the_launcher_is_asked_for_the_runtime_only_doctor_in_the_state_dir_with_no_credentials_or_nix() {
    let fx = Fixture::new("record");
    fx.check();
    let record = read_record(&fx);

    assert_eq!(
        record["args"],
        serde_json::json!(["doctor", "--runtime-only"])
    );
    assert_eq!(
        record["cwd"].as_str().unwrap(),
        state_dir(&fx.host, "demo").to_str().unwrap()
    );
    let path: Vec<&str> = record["env"]["PATH"].as_str().unwrap().split(':').collect();
    let root = fx.root.to_str().unwrap();
    assert_eq!(
        path,
        [
            format!("{root}/runtime-bin"),
            format!("{root}/helper-bin"),
            format!("{root}/katabatic-bin"),
        ]
    );
    assert!(record["env"].get("GH_TOKEN").is_none());
}

#[test]
fn requiring_delegation_adds_the_delegation_flag() {
    let fx = Fixture::new("delegation");
    fx.check_with(true);

    assert_eq!(
        read_record(&fx)["args"],
        serde_json::json!(["doctor", "--runtime-only", "--require-cgroup-delegation"])
    );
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
        state_dir(&fx.host, "demo")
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
