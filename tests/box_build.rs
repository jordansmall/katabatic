use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::box_build::{self, BoxBuilt};
use katabatic::launch::{Host, Project, state_dir};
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
            "katabatic-box-build-{label}-{}-{}-{nanos}",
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

    fn nix_dir(&self) -> PathBuf {
        self.root.join("nix-bin")
    }

    fn set_var(&mut self, key: &str, value: &str) {
        self.host.extra_vars.insert(key.into(), value.into());
    }

    fn build(&self) -> BoxBuilt {
        self.build_within(Duration::from_secs(5))
    }

    fn build_within(&self, time_limit: Duration) -> BoxBuilt {
        let (tx, rx) = mpsc::channel();
        box_build::build(&self.host, &self.project, &self.nix_dir(), time_limit, tx).unwrap();
        rx.recv_timeout(Duration::from_secs(10))
            .expect("no message from the build")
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
fn the_launcher_is_asked_to_build_in_the_state_dir_with_the_nix_dir_last_on_path_and_no_credentials()
 {
    let fx = Fixture::new("record");
    fx.build();
    let record = read_record(&fx);

    assert_eq!(record["args"], serde_json::json!(["build"]));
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
            format!("{root}/nix-bin"),
        ]
    );
    assert!(record["env"].get("GH_TOKEN").is_none());
}

#[test]
fn a_secret_in_a_present_secrets_file_never_reaches_the_launcher() {
    let fx = Fixture::new("secret");
    for file in ["project-secrets", "host-secrets"] {
        let path = fx.root.join(file);
        fs::write(&path, "GH_TOKEN=s3cret-token\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let built = fx.build();
    let record = read_record(&fx);

    assert_eq!(built.result, box_build::Outcome::Passed);
    let env = record["env"].as_object().unwrap();
    assert!(!env.contains_key("GH_TOKEN"));
    assert!(
        env.values()
            .all(|v| !v.as_str().unwrap_or_default().contains("s3cret-token")),
        "{env:?}"
    );
}

#[test]
fn a_build_that_exits_zero_passes_and_names_a_kept_file_holding_its_output() {
    let mut fx = Fixture::new("passed");
    fx.set_var("STAND_IN_STDOUT", "built the box\n");
    fx.set_var("STAND_IN_STDERR", "nix: copying paths\n");
    let built = fx.build();

    assert_eq!(built.project, "demo");
    assert_eq!(built.result, box_build::Outcome::Passed);
    assert_eq!(built.output.parent().unwrap(), state_dir(&fx.host, "demo"));
    assert!(
        built
            .output
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("katabatic-")
    );
    let text = fs::read_to_string(&built.output).unwrap();
    assert!(text.contains("built the box"), "{text:?}");
    assert!(text.contains("nix: copying paths"), "{text:?}");
}
