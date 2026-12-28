use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use katabatic::box_build::{self, BoxBuilt, BuildBox, Building};
use katabatic::errand::{Errand, Errands, Read, Replacement};
use katabatic::launch::{Host, Project, Report};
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
        Errands::default()
            .start_uncredentialed(
                BuildBox::new(&self.nix_dir()),
                &self.host,
                &self.project,
                time_limit,
                tx,
            )
            .unwrap();
        loop {
            match rx
                .recv_timeout(Duration::from_secs(10))
                .expect("no answer from the build")
            {
                Building::Built(built) => return built,
                Building::StateDirectory { .. } => {}
            }
        }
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
        project_dir(&fx.host.state_root, "demo").to_str().unwrap()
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
fn a_secret_command_in_a_present_secrets_file_is_never_run() {
    let fx = Fixture::new("secret-command");
    let marker = fx.root.join("ran");
    let script = fx.root.join("command");
    fs::write(
        &script,
        format!("#!/bin/sh\n/bin/echo > {}\n", marker.display()),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    for file in ["project-secrets", "host-secrets"] {
        let path = fx.root.join(file);
        fs::write(&path, format!("GH_TOKEN_CMD={}\n", script.display())).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let built = fx.build();

    assert_eq!(built.result, box_build::Outcome::Passed);
    assert!(!marker.exists());
}

#[test]
fn a_build_that_exits_zero_passes_and_names_a_kept_file_holding_its_output() {
    let mut fx = Fixture::new("passed");
    fx.set_var("STAND_IN_STDOUT", "built the box\n");
    fx.set_var("STAND_IN_STDERR", "nix: copying paths\n");
    let built = fx.build();

    assert_eq!(built.project, "demo");
    assert_eq!(built.result, box_build::Outcome::Passed);
    assert_eq!(
        built.output.parent().unwrap(),
        project_dir(&fx.host.state_root, "demo")
    );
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

#[test]
fn a_build_that_exits_nonzero_fails_with_its_code_and_names_a_kept_file_holding_its_output() {
    let mut fx = Fixture::new("failed");
    fx.set_var("STAND_IN_EXIT", "3");
    fx.set_var("STAND_IN_STDOUT", "building\n");
    fx.set_var("STAND_IN_STDERR", "error: out of disk\n");
    let built = fx.build();

    assert_eq!(built.project, "demo");
    assert_eq!(
        built.result,
        box_build::Outcome::Failed {
            code: Some(3),
            signal: None
        }
    );
    assert_eq!(
        built.output.parent().unwrap(),
        project_dir(&fx.host.state_root, "demo")
    );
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
    assert!(text.contains("building"), "{text:?}");
    assert!(text.contains("error: out of disk"), "{text:?}");
}

#[test]
fn a_build_killed_by_a_signal_fails_with_the_signal_and_names_its_output() {
    let mut fx = Fixture::new("signalled");
    fx.set_var("STAND_IN_KILL", &libc::SIGKILL.to_string());
    fx.set_var("STAND_IN_STDERR", "nix: building\n");
    let built = fx.build();

    assert_eq!(
        built.result,
        box_build::Outcome::Failed {
            code: None,
            signal: Some(libc::SIGKILL)
        }
    );
    assert_eq!(
        built.output.parent().unwrap(),
        project_dir(&fx.host.state_root, "demo")
    );
    let text = fs::read_to_string(&built.output).unwrap();
    assert!(text.contains("nix: building"), "{text:?}");
}

#[test]
fn a_build_past_its_time_limit_is_reported_timed_out_and_leaves_no_process_of_its_group() {
    let mut fx = Fixture::new("timed-out");
    let descendant = fx.root.join("descendant.pid");
    fx.set_var("STAND_IN_HANG", "1");
    fx.set_var("STAND_IN_DESCENDANT", descendant.to_str().unwrap());
    fx.set_var("STAND_IN_STDERR", "nix: still building\n");
    let time_limit = Duration::from_secs(2);
    let built = fx.build_within(time_limit);

    assert_eq!(built.result, box_build::Outcome::TimedOut { time_limit });
    assert_eq!(
        built.output.parent().unwrap(),
        project_dir(&fx.host.state_root, "demo")
    );
    let text = fs::read_to_string(&built.output).unwrap();
    assert!(text.contains("nix: still building"), "{text:?}");

    let launcher = read_record(&fx)["pid"].as_i64().unwrap() as libc::pid_t;
    let descendant: libc::pid_t = fs::read_to_string(&descendant)
        .expect("the stand-in never started a descendant")
        .trim()
        .parse()
        .unwrap();
    for pid in [launcher, descendant] {
        let deadline = Instant::now() + Duration::from_secs(5);
        while process_exists(pid) {
            assert!(
                Instant::now() < deadline,
                "process {pid} outlived the build"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// A zombie counts as gone: an orphaned descendant waits on whatever reaps for the test's
/// namespace, which may never do so.
fn process_exists(pid: libc::pid_t) -> bool {
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat
            .rsplit_once(')')
            .is_none_or(|(_, rest)| !rest.trim_start().starts_with('Z')),
        Err(_) => false,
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

#[test]
fn a_launcher_that_cannot_be_spawned_fails_the_start_but_still_reports_the_fresh_state_directory() {
    let mut fx = Fixture::new("no-launcher");
    fx.project.launcher = fx.root.join("no-such-launcher");
    let (tx, rx) = mpsc::channel();
    let mut errands = Errands::default();

    let result = errands.start_uncredentialed(
        BuildBox::new(&fx.nix_dir()),
        &fx.host,
        &fx.project,
        Duration::from_secs(5),
        tx,
    );

    assert!(result.is_err());
    assert_eq!(errands.out(), 0);
    let Building::StateDirectory { project, .. } = rx
        .recv_timeout(Duration::from_secs(1))
        .expect("the state directory was not reported")
    else {
        panic!("not the state directory");
    };
    assert_eq!(project, "demo");
    assert!(rx.try_recv().is_err());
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
