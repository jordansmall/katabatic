use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::launch::{Host, Project, Run, start, state_dir};
use katabatic::sweep::{Sweeper, Swept};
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
        let (tx, rx) = mpsc::channel();
        Sweeper::new()
            .sweep(&self.host, &self.project, Duration::from_secs(5), tx)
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
