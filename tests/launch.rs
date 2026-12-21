use std::collections::BTreeMap;
use std::fs;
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
        };
        let project = Project {
            name: "demo".into(),
            launcher: stand_in(),
            runtime_bin: root.join("runtime-bin"),
            helper_bins: vec![],
        };
        Fixture {
            root,
            host,
            project,
        }
    }

    fn record_path(&self) -> PathBuf {
        self.root.join("record.json")
    }

    fn state_dir(&self) -> PathBuf {
        self.host
            .state_root
            .join("projects")
            .join(&self.project.name)
    }

    fn set_var(&mut self, key: &str, value: &str) {
        self.host.extra_vars.insert(key.into(), value.into());
    }

    /// Starts the stand-in once and returns what it recorded plus the report.
    fn run_once(&mut self) -> (Value, Report) {
        let record = self.record_path();
        let _ = fs::remove_file(&record);
        self.set_var("STAND_IN_RECORD", record.to_str().unwrap());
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
fn launcher_runs_in_the_project_state_directory() {
    let mut fx = Fixture::new("cwd");
    let (record, report) = fx.run_once();

    let cwd = fs::canonicalize(record["cwd"].as_str().unwrap()).unwrap();
    assert_eq!(cwd, fs::canonicalize(fx.state_dir()).unwrap());
    assert_eq!(
        report,
        Report::Exited {
            project: "demo".into(),
            code: Some(0),
            signal: None
        }
    );
}

#[test]
fn launcher_exit_code_is_reported() {
    let mut fx = Fixture::new("exit");
    fx.set_var("STAND_IN_EXIT", "7");
    let (_, report) = fx.run_once();
    assert_eq!(
        report,
        Report::Exited {
            project: "demo".into(),
            code: Some(7),
            signal: None
        }
    );
}

#[test]
fn first_start_stamps_the_state_directory_and_second_start_keeps_the_stamp() {
    let mut fx = Fixture::new("stamp");
    fx.set_var("STAND_IN_TREE", fx.state_dir().to_str().unwrap());

    let (first, _) = fx.run_once();
    let stamp = first["tree"]["katabatic-stamp.json"]
        .as_str()
        .expect("stamp present after the first start");
    let stamp: Value = serde_json::from_str(stamp).unwrap();
    assert_eq!(stamp["created_by"], "katabatic");
    assert!(stamp["created_at_unix"].as_u64().unwrap() > 0);

    std::thread::sleep(Duration::from_millis(1100));
    let (second, _) = fx.run_once();
    assert_eq!(
        second["tree"]["katabatic-stamp.json"],
        first["tree"]["katabatic-stamp.json"]
    );
}

#[test]
fn an_existing_unstamped_state_directory_is_not_stamped() {
    let mut fx = Fixture::new("unstamped");
    fs::create_dir_all(fx.state_dir()).unwrap();
    fx.set_var("STAND_IN_TREE", fx.state_dir().to_str().unwrap());

    let (record, _) = fx.run_once();
    assert_eq!(record["tree"], serde_json::json!({}));
}

#[test]
fn unsafe_project_names_and_relative_launchers_are_rejected() {
    let fx = Fixture::new("invalid");
    let run = || Run {
        args: vec![],
        time_limit: Duration::from_secs(30),
    };
    for name in ["", ".", "..", "a/b", "a\0b"] {
        let project = Project {
            name: name.into(),
            launcher: fx.project.launcher.clone(),
            runtime_bin: fx.project.runtime_bin.clone(),
            helper_bins: vec![],
        };
        let (tx, _rx) = mpsc::channel();
        let err = start(&fx.host, &project, run(), tx).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput, "{name:?}");
    }
    let project = Project {
        name: "demo".into(),
        launcher: PathBuf::from("stand_in"),
        runtime_bin: fx.project.runtime_bin.clone(),
        helper_bins: vec![],
    };
    let (tx, _rx) = mpsc::channel();
    let err = start(&fx.host, &project, run(), tx).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    assert!(
        !fx.host.state_root.exists(),
        "nothing created for rejected input"
    );
}
