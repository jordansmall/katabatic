use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::launch::{Host, Project, Report, Run, start};
use serde_json::Value;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "katabatic-{label}-{}-{}-{nanos}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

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
        "stand-in launcher missing at {}; build it with `cargo build --examples` (plain `cargo test` does this)",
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
        let root = unique_dir(label);
        let host = Host {
            state_root: root.join("state"),
            katabatic_bins: vec![],
            extra_vars: BTreeMap::new(),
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

    /// Writes a Secrets file readable by its owner only, whatever the umask.
    fn secrets(&self, file: &str, body: &str) -> PathBuf {
        let path = self.root.join(file);
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        path
    }

    fn declare(&mut self, names: &[&str]) {
        self.project.credential_names = names.iter().map(|n| n.to_string()).collect();
    }

    /// Starts the stand-in once and returns what it recorded plus the report.
    fn run_once(&mut self) -> (Value, Report) {
        let record = self.root.join("record.json");
        let _ = fs::remove_file(&record);
        self.host
            .extra_vars
            .insert("STAND_IN_RECORD".into(), record.to_str().unwrap().into());
        let (tx, rx) = mpsc::channel();
        start(
            &self.host,
            &self.project,
            Run {
                args: vec![],
                time_limit: Duration::from_secs(30),
            },
            tx,
        )
        .unwrap();
        let report = next_report(&rx);
        let record = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
        (record, report)
    }
}

fn next_report(rx: &Receiver<Report>) -> Report {
    rx.recv_timeout(Duration::from_secs(10))
        .expect("no report from the launcher")
}

#[test]
fn a_declared_name_from_the_host_wide_file_reaches_the_launcher() {
    let mut fx = Fixture::new("secret-host");
    fx.host.secrets_file = Some(fx.secrets("host.secrets", "API_TOKEN=s3cret\n"));
    fx.declare(&["API_TOKEN"]);

    let (record, _) = fx.run_once();

    assert_eq!(record["env"]["API_TOKEN"], "s3cret");
}

#[test]
fn a_name_the_project_does_not_declare_is_dropped_without_error() {
    let mut fx = Fixture::new("secret-undeclared");
    fx.host.secrets_file = Some(fx.secrets("host.secrets", "WANTED=yes\nOTHER=no\n"));
    fx.declare(&["WANTED"]);

    let (record, report) = fx.run_once();

    assert_eq!(record["env"]["WANTED"], "yes");
    assert!(record["env"].get("OTHER").is_none());
    assert!(matches!(report, Report::Exited { code: Some(0), .. }));
}

#[test]
fn shell_syntax_in_a_value_arrives_as_literal_data() {
    let mut fx = Fixture::new("secret-literal");
    let marker = fx.root.join("pwned");
    let body = format!(
        "TOKEN=$(touch {m})\nX=`touch {m}`\nY='quoted'\nZ=a=b $HOME \"d\"\n",
        m = marker.display()
    );
    fx.host.secrets_file = Some(fx.secrets("host.secrets", &body));
    fx.declare(&["TOKEN", "X", "Y", "Z"]);

    let (record, _) = fx.run_once();

    let m = marker.display();
    assert_eq!(record["env"]["TOKEN"], format!("$(touch {m})").as_str());
    assert_eq!(record["env"]["X"], format!("`touch {m}`").as_str());
    assert_eq!(record["env"]["Y"], "'quoted'");
    assert_eq!(record["env"]["Z"], "a=b $HOME \"d\"");
    assert!(!marker.exists(), "a Secrets file must never be run");
}

#[test]
fn the_projects_own_value_wins_over_the_host_wide_one() {
    let mut fx = Fixture::new("secret-precedence");
    fx.host.secrets_file = Some(fx.secrets("host.secrets", "SHARED=host\nONLY_HOST=h\n"));
    fx.project.secrets_file = Some(fx.secrets("project.secrets", "SHARED=project\n"));
    fx.declare(&["SHARED", "ONLY_HOST"]);

    let (record, _) = fx.run_once();

    assert_eq!(record["env"]["SHARED"], "project");
    assert_eq!(record["env"]["ONLY_HOST"], "h");
}

#[test]
fn a_value_rotated_between_starts_reaches_only_the_second_launcher() {
    let mut fx = Fixture::new("secret-rotation");
    let file = fx.secrets("host.secrets", "TOKEN=old\n");
    fx.host.secrets_file = Some(file);
    fx.declare(&["TOKEN"]);

    let (first, _) = fx.run_once();
    fx.secrets("host.secrets", "TOKEN=new\n");
    let (second, _) = fx.run_once();

    assert_eq!(first["env"]["TOKEN"], "old");
    assert_eq!(second["env"]["TOKEN"], "new");
}
