use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use katabatic::errand::{Errand, Errands, Read, Replacement, Started};
use katabatic::launch::{Host, Project, Report, Run, read_credentials};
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
            "katabatic-errand-{label}-{}-{}-{nanos}",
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
            optional: vec![],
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
}

fn read_record(fx: &Fixture) -> Value {
    serde_json::from_slice(&fs::read(fx.root.join("record.json")).unwrap()).unwrap()
}

/// What a test Errand's reader made of the launcher's Report.
#[derive(Debug, PartialEq)]
enum Heard {
    Exited { code: Option<i32>, output: PathBuf },
    TimedOut { output: PathBuf },
    Held,
    Directory,
}

fn heard(report: Report, output: &Path) -> Read<Heard> {
    match report {
        Report::Exited { code, .. } => Read::Answer(Heard::Exited {
            code,
            output: output.to_path_buf(),
        }),
        Report::TimedOut { .. } => Read::Answer(Heard::TimedOut {
            output: output.to_path_buf(),
        }),
        Report::Held { .. } => Read::Answer(Heard::Held),
        Report::StateDirectory { .. } => Read::Nothing,
    }
}

struct Quick;

impl Errand for Quick {
    type Message = Heard;
    const LOG: &'static str = "quick";
    const REPLACEMENT: Replacement = Replacement::EndsEarly;
    fn args(&self) -> Vec<String> {
        vec!["quick".into(), "--flag".into()]
    }
    fn read(&self, report: Report, output: &Path) -> Read<Heard> {
        heard(report, output)
    }
}

struct Patient;

impl Errand for Patient {
    type Message = Heard;
    const LOG: &'static str = "patient";
    const REPLACEMENT: Replacement = Replacement::WaitsFor;
    fn args(&self) -> Vec<String> {
        vec!["patient".into()]
    }
    fn read(&self, report: Report, output: &Path) -> Read<Heard> {
        heard(report, output)
    }
}

fn start<E: Errand<Message = Heard> + Send + 'static>(
    errands: &mut Errands,
    errand: E,
    fx: &Fixture,
    limit: Duration,
    tx: &mpsc::Sender<Heard>,
) -> std::io::Result<Started> {
    errands.start(
        errand,
        &fx.host,
        &fx.project,
        limit,
        read_credentials(&fx.host, &fx.project),
        tx.clone(),
    )
}

const WAIT: Duration = Duration::from_secs(10);

#[test]
fn an_errand_runs_with_its_args_in_the_state_dir_and_its_answer_names_the_kept_log() {
    let fx = Fixture::new("runs");
    let (tx, rx) = mpsc::channel();
    let mut errands = Errands::default();
    assert_eq!(
        start(&mut errands, Quick, &fx, Duration::from_secs(5), &tx).unwrap(),
        Started::Started
    );
    let Heard::Exited { code, output } = rx.recv_timeout(WAIT).expect("no answer") else {
        panic!("expected an exit");
    };
    assert_eq!(code, Some(0));
    let record = read_record(&fx);
    assert_eq!(record["args"], serde_json::json!(["quick", "--flag"]));
    // Canonical on both sides: getcwd resolves macOS's /tmp symlink to /private/tmp.
    assert_eq!(
        fs::canonicalize(record["cwd"].as_str().unwrap()).unwrap(),
        fs::canonicalize(project_dir(&fx.host.state_root, "demo")).unwrap()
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
            .starts_with("katabatic-quick-"),
        "{output:?}"
    );
}

#[test]
fn an_errand_is_cut_off_at_its_time_limit_and_the_reader_sees_it() {
    let mut fx = Fixture::new("timed-out");
    fx.set_var("STAND_IN_HANG", "1");
    let (tx, rx) = mpsc::channel();
    let mut errands = Errands::default();
    start(&mut errands, Quick, &fx, Duration::from_millis(300), &tx).unwrap();
    assert!(matches!(
        rx.recv_timeout(WAIT).expect("no answer"),
        Heard::TimedOut { .. }
    ));
}

#[test]
fn an_errand_cut_off_at_its_time_limit_leaves_no_process_of_its_group() {
    let mut fx = Fixture::new("group");
    let descendant = fx.root.join("descendant.pid");
    fx.set_var("STAND_IN_HANG", "1");
    fx.set_var("STAND_IN_DESCENDANT", descendant.to_str().unwrap());
    let (tx, rx) = mpsc::channel();
    let mut errands = Errands::default();
    start(&mut errands, Quick, &fx, Duration::from_secs(2), &tx).unwrap();
    assert!(matches!(
        rx.recv_timeout(WAIT).expect("no answer"),
        Heard::TimedOut { .. }
    ));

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
                "process {pid} outlived the errand"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// A zombie counts as gone: an orphaned descendant waits on whatever reaps for the test's
/// namespace, which may never do so.
fn process_exists(pid: libc::pid_t) -> bool {
    katabatic::child_record::start_token(pid as u32).is_some()
}

#[test]
fn an_errands_kept_log_holds_what_the_launcher_printed_whether_it_exits_or_is_cut_off() {
    let mut fx = Fixture::new("kept-log");
    fx.set_var("STAND_IN_STDOUT", "printed on stdout\n");
    fx.set_var("STAND_IN_STDERR", "printed on stderr\n");
    fx.set_var("STAND_IN_EXIT", "1");
    let (tx, rx) = mpsc::channel();
    let mut errands = Errands::default();
    start(&mut errands, Quick, &fx, Duration::from_secs(5), &tx).unwrap();
    let Heard::Exited { code, output } = rx.recv_timeout(WAIT).expect("no answer") else {
        panic!("expected an exit");
    };
    assert_eq!(code, Some(1));
    let log = fs::read_to_string(&output).unwrap();
    assert!(log.contains("printed on stdout"), "{log:?}");
    assert!(log.contains("printed on stderr"), "{log:?}");

    fx.set_var("STAND_IN_HANG", "1");
    start(&mut errands, Quick, &fx, Duration::from_millis(300), &tx).unwrap();
    let Heard::TimedOut { output } = rx.recv_timeout(WAIT).expect("no answer") else {
        panic!("expected a time out");
    };
    let log = fs::read_to_string(&output).unwrap();
    assert!(log.contains("printed on stdout"), "{log:?}");
}

#[test]
fn an_errand_is_out_from_its_start_until_its_answer_is_heard() {
    let fx = Fixture::new("out");
    let (tx, rx) = mpsc::channel();
    let mut errands = Errands::default();
    assert_eq!(errands.out(), 0);
    start(&mut errands, Quick, &fx, Duration::from_secs(5), &tx).unwrap();
    assert_eq!(errands.out(), 1);
    rx.recv_timeout(WAIT).expect("no answer");
    assert_eq!(errands.out(), 1);
    errands.heard();
    assert_eq!(errands.out(), 0);
    errands.heard();
    assert_eq!(errands.out(), 0);
}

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

/// A fixture whose launcher records each start and then waits for the gate file.
fn gated(label: &str) -> (Fixture, PathBuf, PathBuf) {
    let mut fx = Fixture::new(label);
    let starts = fx.root.join("starts");
    let gate = fx.root.join("gate");
    fx.set_var("STAND_IN_STARTS", starts.to_str().unwrap());
    fx.set_var("STAND_IN_WAIT_FOR", gate.to_str().unwrap());
    (fx, starts, gate)
}

#[test]
fn a_replacement_ends_an_errand_that_declares_it_but_waits_for_one_that_does_not() {
    let (fx, starts, gate) = gated("replacement");
    let (tx, rx) = mpsc::channel();
    let mut errands = Errands::default();
    let limit = Duration::from_secs(30);
    start(&mut errands, Quick, &fx, limit, &tx).unwrap();
    wait_for_starts(&starts, 1);
    errands.end_early();
    let Heard::Exited { code, .. } = rx
        .recv_timeout(WAIT)
        .expect("the ended errand never answered")
    else {
        panic!("expected an exit");
    };
    assert_eq!(code, None);

    start(&mut errands, Patient, &fx, limit, &tx).unwrap();
    wait_for_starts(&starts, 2);
    errands.end_early();
    assert!(rx.recv_timeout(Duration::from_millis(500)).is_err());
    fs::write(&gate, "").unwrap();
    let Heard::Exited { code, .. } = rx.recv_timeout(WAIT).expect("no answer once released") else {
        panic!("expected an exit");
    };
    assert_eq!(code, Some(0));
}

fn another_project(fx: &Fixture) -> Project {
    Project {
        name: "other".into(),
        launcher: fx.project.launcher.clone(),
        runtime_bin: fx.project.runtime_bin.clone(),
        helper_bins: vec![],
        credentials: vec![],
        optional: vec![],
        secrets_file: None,
    }
}

#[test]
fn a_second_errand_of_a_kind_for_a_project_is_refused_and_not_counted_but_others_run() {
    let (fx, starts, gate) = gated("single-flight");
    let (tx, rx) = mpsc::channel();
    let mut errands = Errands::default();
    let limit = Duration::from_secs(20);
    assert_eq!(
        start(&mut errands, Quick, &fx, limit, &tx).unwrap(),
        Started::Started
    );
    wait_for_starts(&starts, 1);
    assert_eq!(
        start(&mut errands, Quick, &fx, limit, &tx).unwrap(),
        Started::AlreadyOut
    );
    assert_eq!(errands.out(), 1);

    let other = another_project(&fx);
    assert_eq!(
        errands
            .start(
                Quick,
                &fx.host,
                &other,
                limit,
                read_credentials(&fx.host, &other),
                tx.clone()
            )
            .unwrap(),
        Started::Started
    );
    assert_eq!(
        start(&mut errands, Patient, &fx, limit, &tx).unwrap(),
        Started::Started
    );
    assert_eq!(errands.out(), 3);

    fs::write(&gate, "").unwrap();
    for _ in 0..3 {
        assert!(matches!(
            rx.recv_timeout(WAIT).unwrap(),
            Heard::Exited { code: Some(0), .. }
        ));
    }
    assert!(rx.recv_timeout(Duration::from_millis(500)).is_err());
    assert_eq!(start_lines(&starts), 3);
}

#[test]
fn an_errand_started_again_on_receiving_its_answer_is_never_refused() {
    let (fx, starts, gate) = gated("restart");
    fs::write(&gate, "").unwrap();
    let (tx, rx) = mpsc::channel();
    let mut errands = Errands::default();
    for round in 1..=30 {
        assert_eq!(
            start(&mut errands, Quick, &fx, Duration::from_secs(20), &tx).unwrap(),
            Started::Started,
            "round {round}"
        );
        rx.recv_timeout(WAIT).unwrap();
        errands.heard();
    }
    assert_eq!(start_lines(&starts), 30);
}

/// Reports the state directory while it is out, as a probe does.
struct Watcher;

impl Errand for Watcher {
    type Message = Heard;
    const LOG: &'static str = "watcher";
    const REPLACEMENT: Replacement = Replacement::WaitsFor;
    fn args(&self) -> Vec<String> {
        vec![]
    }
    fn read(&self, report: Report, output: &Path) -> Read<Heard> {
        match report {
            Report::StateDirectory { .. } => Read::Before(Heard::Directory),
            other => heard(other, output),
        }
    }
}

#[test]
fn a_failed_start_leaves_the_project_free_and_uncounted_but_still_sends_what_was_read() {
    let mut fx = Fixture::new("start-error");
    let launcher = fx.project.launcher.clone();
    fx.project.launcher = fx.root.join("no-such-launcher");
    let (tx, rx) = mpsc::channel();
    let mut errands = Errands::default();
    let limit = Duration::from_secs(5);
    assert!(start(&mut errands, Watcher, &fx, limit, &tx).is_err());
    assert_eq!(errands.out(), 0);
    assert_eq!(
        rx.try_recv().expect("the state directory was not sent"),
        Heard::Directory
    );

    fx.project.launcher = launcher;
    assert_eq!(
        start(&mut errands, Watcher, &fx, limit, &tx).unwrap(),
        Started::Started
    );
    assert_eq!(errands.out(), 1);
    assert_eq!(rx.recv_timeout(WAIT).unwrap(), Heard::Directory);
    assert!(matches!(
        rx.recv_timeout(WAIT).unwrap(),
        Heard::Exited { code: Some(0), .. }
    ));
}

#[test]
fn an_errand_runs_in_the_environment_of_a_plain_launch() {
    let fx = Fixture::new("env");
    let (tx, rx) = mpsc::channel();
    let mut errands = Errands::default();
    start(&mut errands, Quick, &fx, Duration::from_secs(5), &tx).unwrap();
    rx.recv_timeout(WAIT).expect("no answer");
    let errand = read_record(&fx);

    fs::remove_file(fx.root.join("record.json")).unwrap();
    let (plain_tx, plain_rx) = mpsc::channel();
    katabatic::launch::start(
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
        plain_tx,
    )
    .unwrap();
    while let Report::StateDirectory { .. } = plain_rx.recv_timeout(WAIT).unwrap() {}
    assert_eq!(errand["env"], read_record(&fx)["env"]);
}

#[test]
fn an_errand_for_a_project_missing_credentials_is_held_and_its_launcher_never_starts() {
    let mut fx = Fixture::new("held");
    let secrets = fx.root.join("host.secrets");
    fs::write(&secrets, "OTHER=1\n").unwrap();
    fs::set_permissions(&secrets, fs::Permissions::from_mode(0o600)).unwrap();
    fx.host.secrets_file = Some(secrets);
    fx.project.credentials = vec![vec!["GH_TOKEN".into()]];
    let (tx, rx) = mpsc::channel();
    let mut errands = Errands::default();
    assert_eq!(
        start(&mut errands, Quick, &fx, Duration::from_secs(5), &tx).unwrap(),
        Started::Started
    );
    assert_eq!(rx.recv_timeout(WAIT).expect("no answer"), Heard::Held);
    // A launcher wrongly started would be a moment behind the Held it followed.
    std::thread::sleep(Duration::from_millis(500));
    assert!(!fx.root.join("record.json").exists());
    assert_eq!(errands.out(), 1);
}

#[test]
fn each_errand_kind_has_its_own_log_name() {
    // LOG also keys single-flight per Project, so a shared name would make kinds refuse each other.
    let logs = [
        katabatic::demand::AskForDemand::LOG,
        katabatic::sweep::LateMergeSweep::LOG,
        katabatic::box_build::BuildBox::LOG,
        katabatic::runtime_check::CheckRuntime::LOG,
    ];
    for (i, log) in logs.iter().enumerate() {
        assert!(!logs[i + 1..].contains(log), "{log} names two Errand kinds");
    }
}

/// Starts uncredentialed, with its own directory last on the launcher's PATH.
struct Tailed(PathBuf);

impl Errand for Tailed {
    type Message = Heard;
    const LOG: &'static str = "tailed";
    const REPLACEMENT: Replacement = Replacement::EndsEarly;
    fn args(&self) -> Vec<String> {
        vec![]
    }
    fn path_tail(&self) -> Vec<PathBuf> {
        vec![self.0.clone()]
    }
    fn read(&self, report: Report, output: &Path) -> Read<Heard> {
        heard(report, output)
    }
}

fn start_uncredentialed(fx: &Fixture) -> Heard {
    let (tx, rx) = mpsc::channel();
    let mut errands = Errands::default();
    let tail = fx.root.join("tail-bin");
    assert_eq!(
        errands
            .start_uncredentialed(
                Tailed(tail),
                &fx.host,
                &fx.project,
                Duration::from_secs(5),
                tx,
            )
            .unwrap(),
        Started::Started
    );
    rx.recv_timeout(WAIT).expect("no answer")
}

fn secrets_file(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn an_uncredentialed_errand_has_no_credentials_and_its_path_tail_last_on_path() {
    let mut fx = Fixture::new("uncredentialed");
    fx.project.credentials = vec![vec!["GH_TOKEN".into()]];
    let heard = start_uncredentialed(&fx);
    let record = read_record(&fx);

    assert!(matches!(heard, Heard::Exited { code: Some(0), .. }));
    let path: Vec<&str> = record["env"]["PATH"].as_str().unwrap().split(':').collect();
    let root = fx.root.to_str().unwrap();
    assert_eq!(
        path,
        [format!("{root}/runtime-bin"), format!("{root}/tail-bin")]
    );
    assert!(record["env"].get("GH_TOKEN").is_none());
}

#[test]
fn a_secret_in_a_present_secrets_file_never_reaches_an_uncredentialed_errand() {
    let mut fx = Fixture::new("uncredentialed-secret");
    fx.host.secrets_file = Some(fx.root.join("host-secrets"));
    fx.project.secrets_file = Some(fx.root.join("project-secrets"));
    for file in ["project-secrets", "host-secrets"] {
        secrets_file(&fx.root.join(file), "GH_TOKEN=s3cret-token\n");
    }
    start_uncredentialed(&fx);
    let record = read_record(&fx);

    let env = record["env"].as_object().unwrap();
    assert!(!env.contains_key("GH_TOKEN"));
    assert!(
        env.values()
            .all(|v| !v.as_str().unwrap_or_default().contains("s3cret-token")),
        "{env:?}"
    );
}

#[test]
fn a_secret_command_in_a_present_secrets_file_is_never_run_for_an_uncredentialed_errand() {
    let mut fx = Fixture::new("uncredentialed-command");
    let marker = fx.root.join("ran");
    let script = fx.root.join("command");
    fs::write(
        &script,
        format!("#!/bin/sh\n/bin/echo > {}\n", marker.display()),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    fx.host.secrets_file = Some(fx.root.join("host-secrets"));
    fx.project.secrets_file = Some(fx.root.join("project-secrets"));
    for file in ["project-secrets", "host-secrets"] {
        secrets_file(
            &fx.root.join(file),
            &format!("GH_TOKEN_CMD={}\n", script.display()),
        );
    }
    start_uncredentialed(&fx);

    assert!(!marker.exists());
}

#[test]
fn an_uncredentialed_errand_for_a_project_missing_credentials_is_not_held() {
    let mut fx = Fixture::new("uncredentialed-not-held");
    let secrets = fx.root.join("host.secrets");
    secrets_file(&secrets, "OTHER=1\n");
    fx.host.secrets_file = Some(secrets);
    fx.project.credentials = vec![vec!["GH_TOKEN".into()]];

    assert!(matches!(
        start_uncredentialed(&fx),
        Heard::Exited { code: Some(0), .. }
    ));
    assert!(fx.root.join("record.json").exists());
}
