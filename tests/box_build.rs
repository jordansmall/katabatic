use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::box_build::{self, BoxBuilt, BuildBox, Building};
use katabatic::errand::{Errand, Errands, Read, Replacement};
use katabatic::launch::{Host, Project, Report};
use katabatic::schedule::StateDirectory;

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
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn a_nix_dir_that_is_not_a_plain_absolute_path_is_refused_before_anything_starts() {
    let mut fx = Fixture::new("bad-nix-dir");
    let starts = fx.root.join("starts");
    fx.set_var("STAND_IN_STARTS", starts.to_str().unwrap());
    let bad = ["nix-bin", "/nix/a:/nix/b"];
    for nix_dir in bad {
        let (tx, rx) = mpsc::channel();
        let mut errands = Errands::default();
        let result = errands.start_uncredentialed(
            BuildBox::new(Path::new(nix_dir)),
            &fx.host,
            &fx.project,
            Duration::from_secs(5),
            tx,
        );

        assert!(result.is_err(), "{nix_dir:?} was accepted");
        assert_eq!(errands.out(), 0);
        assert!(
            rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "{nix_dir:?} sent a message"
        );
    }
    assert!(!starts.exists(), "the launcher was started");
    assert!(!fx.root.join("record.json").exists());
}

fn exited(code: Option<i32>, signal: Option<i32>) -> Report {
    Report::Exited {
        project: "demo".into(),
        code,
        signal,
    }
}

fn read_answer(report: Report) -> BoxBuilt {
    let path = PathBuf::from("/kept/box-build.log");
    match BuildBox::new(Path::new("/nix-bin")).read(report, &path) {
        Read::Answer(Building::Built(built)) => {
            assert_eq!(built.project, "demo");
            assert_eq!(built.output, path);
            built
        }
        other => panic!("not an answer: {other:?}"),
    }
}

#[test]
fn reading_an_exit_zero_answers_passed() {
    assert_eq!(
        read_answer(exited(Some(0), None)).result,
        box_build::Outcome::Passed
    );
}

#[test]
fn reading_a_nonzero_exit_answers_failed_with_the_code() {
    assert_eq!(
        read_answer(exited(Some(3), None)).result,
        box_build::Outcome::Failed {
            code: Some(3),
            signal: None
        }
    );
}

#[test]
fn reading_a_signalled_exit_answers_failed_with_the_signal() {
    assert_eq!(
        read_answer(exited(None, Some(libc::SIGKILL))).result,
        box_build::Outcome::Failed {
            code: None,
            signal: Some(libc::SIGKILL)
        }
    );
}

#[test]
fn reading_a_time_out_answers_timed_out() {
    let time_limit = Duration::from_secs(7);
    let report = Report::TimedOut {
        project: "demo".into(),
        time_limit,
    };
    assert_eq!(
        read_answer(report).result,
        box_build::Outcome::TimedOut { time_limit }
    );
}

#[test]
fn reading_the_state_directory_is_heard_before_the_answer() {
    let directory = StateDirectory::Created { stamped_at_unix: 5 };
    let read = BuildBox::new(Path::new("/nix-bin")).read(
        Report::StateDirectory {
            project: "demo".into(),
            directory,
        },
        Path::new("/kept/box-build.log"),
    );
    assert_eq!(
        read,
        Read::Before(Building::StateDirectory {
            project: "demo".into(),
            directory
        })
    );
}

#[test]
fn a_box_build_is_asked_to_build_and_a_replacement_waits_for_it() {
    let build = BuildBox::new(Path::new("/nix-bin"));
    assert_eq!(build.args(), ["build"]);
    assert_eq!(build.path_tail(), [PathBuf::from("/nix-bin")]);
    assert_eq!(BuildBox::REPLACEMENT, Replacement::WaitsFor);
}
