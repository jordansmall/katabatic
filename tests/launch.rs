use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use katabatic::launch::{
    self, Host, Project, REPORT_FD, Report, Run, read_credentials, report_pipe,
};
use katabatic::schedule::StateDirectory;
use katabatic::state_root::{project_dir, projects};
use serde_json::Value;

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// `launch::start` with the credentials read first, as the core does.
fn start(
    host: &Host,
    project: &Project,
    run: Run,
    reports: mpsc::Sender<Report>,
) -> std::io::Result<launch::Signaller> {
    launch::start(host, project, run, read_credentials(host, project), reports)
}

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
    output: Option<String>,
    env: BTreeMap<String, String>,
    report_pipe: Option<OwnedFd>,
}

impl Fixture {
    fn new(label: &str) -> Fixture {
        let root = unique_dir(label);
        let host = Host {
            state_root: root.join("state"),
            katabatic_bins: vec![],
            secret_command_bins: vec![],
            extra_vars: BTreeMap::new(),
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
            output: None,
            env: BTreeMap::new(),
            report_pipe: None,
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
                output: self.output.clone(),
                env: self.env.clone(),
                report_pipe: self.report_pipe.take(),
            },
            tx,
        )
        .unwrap();
        let report = next_report(&rx);
        let record = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
        (record, report)
    }
}

/// The next report that is not about the state directory.
fn next_report(rx: &Receiver<Report>) -> Report {
    loop {
        match rx
            .recv_timeout(Duration::from_secs(10))
            .expect("no report from the launcher")
        {
            Report::StateDirectory { .. } => {}
            report => return report,
        }
    }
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
fn a_run_with_output_leaves_the_launchers_stdout_in_the_named_state_file() {
    let mut fx = Fixture::new("output-stdout");
    fx.set_var("STAND_IN_STDOUT", "hello out");
    fx.output = Some("katabatic-out.txt".into());
    fx.run_once();

    let kept = fs::read_to_string(fx.state_dir().join("katabatic-out.txt")).unwrap();
    assert_eq!(kept, "hello out");
}

#[test]
fn a_run_with_output_keeps_stderr_in_the_same_file_as_stdout() {
    let mut fx = Fixture::new("output-both");
    fx.set_var("STAND_IN_STDOUT", "to out;");
    fx.set_var("STAND_IN_STDERR", "to err;");
    fx.output = Some("katabatic-out.txt".into());
    fx.run_once();

    let kept = fs::read_to_string(fx.state_dir().join("katabatic-out.txt")).unwrap();
    assert_eq!(kept, "to out;to err;");
}

#[test]
fn an_output_name_that_is_not_a_katabatic_file_is_refused_and_creates_nothing() {
    for name in [
        "",
        "out.txt",
        "katabatic",
        "katabatic-a/b",
        "katabatic-/../x",
        "../katabatic-x",
        "/katabatic-x",
        "katabatic-a\0b",
    ] {
        let mut fx = Fixture::new("output-refused");
        fx.output = Some(name.into());
        let (tx, _rx) = mpsc::channel();
        let err = start(
            &fx.host,
            &fx.project,
            Run {
                args: vec![],
                time_limit: Duration::from_secs(30),
                output: fx.output.clone(),
                env: BTreeMap::new(),
                report_pipe: None,
            },
            tx,
        )
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput, "{name:?}");
        assert!(!fx.host.state_root.exists(), "{name:?} created state");
    }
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

impl Fixture {
    /// Starts the stand-in once and returns every report up to and including the final one.
    fn run_reports(&mut self) -> Vec<Report> {
        self.set_var("STAND_IN_RECORD", self.record_path().to_str().unwrap());
        let (tx, rx) = mpsc::channel();
        start(
            &self.host,
            &self.project,
            Run {
                args: vec![],
                time_limit: Duration::from_secs(30),
                output: self.output.clone(),
                env: self.env.clone(),
                report_pipe: self.report_pipe.take(),
            },
            tx,
        )
        .unwrap();
        let mut reports = vec![];
        loop {
            let report = rx
                .recv_timeout(Duration::from_secs(10))
                .expect("no final report from the launcher");
            let last = !matches!(report, Report::StateDirectory { .. });
            reports.push(report);
            if last {
                return reports;
            }
        }
    }

    fn stamp_time(&self) -> u64 {
        let stamp = fs::read(self.state_dir().join("katabatic-stamp.json")).unwrap();
        let stamp: Value = serde_json::from_slice(&stamp).unwrap();
        stamp["created_at_unix"].as_u64().unwrap()
    }
}

#[test]
fn first_start_reports_the_state_directory_created_with_the_stamp_time_it_wrote() {
    let mut fx = Fixture::new("report-created");
    let reports = fx.run_reports();

    assert_eq!(
        reports[0],
        Report::StateDirectory {
            project: "demo".into(),
            directory: StateDirectory::Created {
                stamped_at_unix: fx.stamp_time()
            },
        }
    );
}

#[test]
fn second_start_reports_the_existing_stamp_time_and_leaves_the_stamp_alone() {
    let mut fx = Fixture::new("report-stamped");
    fx.run_reports();
    let stamp_path = fx.state_dir().join("katabatic-stamp.json");
    let before = fs::read(&stamp_path).unwrap();

    std::thread::sleep(Duration::from_millis(1100));
    let reports = fx.run_reports();

    assert_eq!(
        reports[0],
        Report::StateDirectory {
            project: "demo".into(),
            directory: StateDirectory::Stamped {
                at_unix: fx.stamp_time()
            },
        }
    );
    assert_eq!(fs::read(&stamp_path).unwrap(), before);
}

#[test]
fn an_existing_directory_without_a_stamp_is_reported_unstamped_and_stays_so() {
    let mut fx = Fixture::new("report-unstamped");
    fs::create_dir_all(fx.state_dir()).unwrap();
    let reports = fx.run_reports();

    assert_eq!(
        reports[0],
        Report::StateDirectory {
            project: "demo".into(),
            directory: StateDirectory::Unstamped,
        }
    );
    assert!(!fx.state_dir().join("katabatic-stamp.json").exists());
}

#[test]
fn an_oversized_stamp_file_is_reported_unstamped() {
    let mut fx = Fixture::new("report-oversized-stamp");
    fs::create_dir_all(fx.state_dir()).unwrap();
    // Valid JSON, but only after more whitespace than any real stamp needs.
    let stamp = format!("{}{{\"created_at_unix\": 1}}", " ".repeat(64 * 1024));
    fs::write(fx.state_dir().join("katabatic-stamp.json"), stamp).unwrap();
    let reports = fx.run_reports();

    assert_eq!(
        reports[0],
        Report::StateDirectory {
            project: "demo".into(),
            directory: StateDirectory::Unstamped,
        }
    );
}

#[test]
fn the_state_directory_report_comes_before_the_exit() {
    let mut fx = Fixture::new("report-order");
    let reports = fx.run_reports();

    assert!(matches!(
        reports.as_slice(),
        [
            Report::StateDirectory { .. },
            Report::Exited { code: Some(0), .. }
        ]
    ));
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
        output: None,
        env: BTreeMap::new(),
        report_pipe: None,
    };
    for name in ["", ".", "..", "a/b", "a\0b"] {
        let project = Project {
            name: name.into(),
            launcher: fx.project.launcher.clone(),
            runtime_bin: fx.project.runtime_bin.clone(),
            helper_bins: vec![],
            credentials: vec![],
            optional: vec![],
            secrets_file: None,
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
        credentials: vec![],
        optional: vec![],
        secrets_file: None,
    };
    let (tx, _rx) = mpsc::channel();
    let err = start(&fx.host, &project, run(), tx).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    assert!(
        !fx.host.state_root.exists(),
        "nothing created for rejected input"
    );
}

#[test]
fn nothing_from_the_katabatic_process_environment_reaches_the_launcher() {
    assert!(
        std::env::var_os("CARGO_MANIFEST_DIR").is_some(),
        "cargo sets this for test runs"
    );
    let mut fx = Fixture::new("noinherit");
    let (record, _) = fx.run_once();
    assert!(record["env"].get("CARGO_MANIFEST_DIR").is_none());
}

fn current_user() -> (String, String) {
    use std::ffi::CStr;
    let mut buf = vec![0 as libc::c_char; 4096];
    // SAFETY: an all-zero passwd is a valid out-parameter for getpwuid_r.
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: buf and pwd outlive the call; the strings it fills in point into buf.
    let rc = unsafe {
        libc::getpwuid_r(
            libc::geteuid(),
            &mut pwd,
            buf.as_mut_ptr(),
            buf.len(),
            &mut result,
        )
    };
    assert!(rc == 0 && !result.is_null(), "no passwd entry for euid");
    // SAFETY: on success pw_dir and pw_name are NUL-terminated strings inside buf.
    let text = |p: *const libc::c_char| unsafe { CStr::from_ptr(p) }.to_str().unwrap().to_owned();
    (text(pwd.pw_dir), text(pwd.pw_name))
}

fn env_of(record: &Value) -> BTreeMap<String, String> {
    record["env"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
        .collect()
}

#[test]
fn the_launcher_environment_is_the_fixed_base_and_nothing_else() {
    let mut fx = Fixture::new("base");
    fx.project.helper_bins = vec!["/helpers/a".into(), "/helpers/b".into()];
    fx.host.katabatic_bins = vec!["/katabatic/bin".into(), "/katabatic/libexec".into()];
    let (record, _) = fx.run_once();

    let (home, user) = current_user();
    let runtime = fx.project.runtime_bin.display();
    let mut expected: BTreeMap<String, String> = [
        (
            "PATH",
            format!("{runtime}:/helpers/a:/helpers/b:/katabatic/bin:/katabatic/libexec"),
        ),
        ("HOME", home),
        ("USER", user),
        ("TMPDIR", "/tmp".to_owned()),
        ("LANG", "C.UTF-8".to_owned()),
        (
            "GIT_CONFIG_GLOBAL",
            fx.host.git_config.display().to_string(),
        ),
        ("GIT_CONFIG_NOSYSTEM", "1".to_owned()),
        ("STAND_IN_RECORD", fx.record_path().display().to_string()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    if !cfg!(target_os = "macos") {
        let uid = unsafe { libc::geteuid() };
        expected.insert("XDG_RUNTIME_DIR".to_owned(), format!("/run/user/{uid}"));
    }
    assert_eq!(env_of(&record), expected);
}

#[cfg(target_os = "macos")]
#[test]
fn the_launcher_environment_has_no_runtime_dir_on_macos() {
    let mut fx = Fixture::new("no-xdg");
    let (record, _) = fx.run_once();
    let env = env_of(&record);
    assert!(!env.contains_key("XDG_RUNTIME_DIR"), "{env:?}");
    assert_eq!(env["TMPDIR"], "/tmp");
}

#[test]
fn a_declared_extra_variable_reaches_the_launcher() {
    let mut fx = Fixture::new("extra");
    fx.set_var("PUBLIC_ENDPOINT", "https://example.invalid");
    let (record, _) = fx.run_once();
    assert_eq!(
        env_of(&record).get("PUBLIC_ENDPOINT").map(String::as_str),
        Some("https://example.invalid")
    );
}

#[test]
fn two_starts_with_the_same_inputs_get_the_same_environment() {
    let mut fx = Fixture::new("repeat");
    fx.set_var("PUBLIC_ENDPOINT", "https://example.invalid");
    let (first, _) = fx.run_once();
    let (second, _) = fx.run_once();
    assert_eq!(env_of(&first), env_of(&second));
}

#[test]
fn extra_variables_that_shadow_the_base_or_are_malformed_are_rejected() {
    let bad = [
        ("PATH", "/bin"),
        ("HOME", "/root"),
        ("USER", "root"),
        ("XDG_RUNTIME_DIR", "/x"),
        ("TMPDIR", "/x"),
        ("LANG", "C"),
        ("GIT_CONFIG_GLOBAL", "/x"),
        ("GIT_CONFIG_NOSYSTEM", "0"),
        ("", "v"),
        ("A=B", "v"),
        ("A\0B", "v"),
        ("A", "v\0w"),
    ];
    for (key, value) in bad {
        let mut fx = Fixture::new("badvar");
        fx.set_var(key, value);
        let (tx, _rx) = mpsc::channel();
        let err = start(
            &fx.host,
            &fx.project,
            Run {
                args: vec![],
                time_limit: Duration::from_secs(30),
                output: None,
                env: BTreeMap::new(),
                report_pipe: None,
            },
            tx,
        )
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput, "{key:?}");
        assert!(
            !fx.host.state_root.exists(),
            "nothing created for rejected input"
        );
    }
}

#[test]
fn search_path_directories_that_are_relative_malformed_or_not_utf8_are_rejected() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    type Mutate = fn(&mut Fixture);
    let cases: [(&str, Mutate); 5] = [
        ("relative runtime_bin", |fx| {
            fx.project.runtime_bin = "bin".into();
        }),
        ("helper dir containing ':'", |fx| {
            fx.project.helper_bins = vec!["/opt/a:b".into()];
        }),
        ("relative katabatic_bins entry", |fx| {
            fx.host.katabatic_bins = vec!["bin".into()];
        }),
        ("non-UTF-8 runtime_bin", |fx| {
            fx.project.runtime_bin = OsStr::from_bytes(b"/tmp/\xff").into();
        }),
        ("non-UTF-8 git_config", |fx| {
            fx.host.git_config = OsStr::from_bytes(b"/tmp/\xff").into();
        }),
    ];
    for (label, mutate) in cases {
        let mut fx = Fixture::new("badpath");
        mutate(&mut fx);
        let (tx, _rx) = mpsc::channel();
        let err = start(
            &fx.host,
            &fx.project,
            Run {
                args: vec![],
                time_limit: Duration::from_secs(30),
                output: None,
                env: BTreeMap::new(),
                report_pipe: None,
            },
            tx,
        )
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput, "{label}");
        assert!(
            !fx.host.state_root.exists(),
            "{label}: nothing created for rejected input"
        );
    }
}

fn wait_for_record(path: &Path) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(bytes) = fs::read(path) {
            return serde_json::from_slice(&bytes).unwrap();
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("the launcher never wrote its record");
}

#[test]
fn a_run_past_its_time_limit_is_ended_and_reported() {
    let mut fx = Fixture::new("timeout");
    let record_path = fx.record_path();
    fx.set_var("STAND_IN_RECORD", record_path.to_str().unwrap());
    fx.set_var("STAND_IN_HANG", "1");
    let (tx, rx) = mpsc::channel();
    let began = Instant::now();
    start(
        &fx.host,
        &fx.project,
        Run {
            args: vec![],
            time_limit: Duration::from_millis(300),
            output: None,
            env: BTreeMap::new(),
            report_pipe: None,
        },
        tx,
    )
    .unwrap();

    let record = wait_for_record(&record_path);
    let report = next_report(&rx);
    assert!(began.elapsed() < Duration::from_secs(5), "ended late");
    assert_eq!(
        report,
        Report::TimedOut {
            project: "demo".into(),
            time_limit: Duration::from_millis(300)
        }
    );
    assert!(
        rx.recv_timeout(Duration::from_millis(500)).is_err(),
        "exactly one report per start"
    );

    let pid = record["pid"].as_i64().unwrap() as libc::pid_t;
    // SAFETY: signal 0 only checks that the process exists.
    let rc = unsafe { libc::kill(pid, 0) };
    assert_eq!(rc, -1, "the launcher is still running");
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
}

#[test]
fn an_unrepresentable_time_limit_never_ends_the_run() {
    let mut fx = Fixture::new("maxlimit");
    let record_path = fx.record_path();
    fx.set_var("STAND_IN_RECORD", record_path.to_str().unwrap());
    fx.set_var("STAND_IN_EXIT", "3");
    let (tx, rx) = mpsc::channel();
    start(
        &fx.host,
        &fx.project,
        Run {
            args: vec![],
            time_limit: Duration::MAX,
            output: None,
            env: BTreeMap::new(),
            report_pipe: None,
        },
        tx,
    )
    .unwrap();

    assert_eq!(
        next_report(&rx),
        Report::Exited {
            project: "demo".into(),
            code: Some(3),
            signal: None
        }
    );
}

#[test]
fn a_directory_under_projects_that_matches_no_project_is_left_untouched() {
    let mut fx = Fixture::new("stray");
    let projects = projects(&fx.host.state_root);
    fs::create_dir_all(projects.join("stray")).unwrap();
    fs::write(projects.join("stray").join("notes.txt"), "keep me").unwrap();
    fx.set_var("STAND_IN_TREE", projects.to_str().unwrap());

    let (record, _) = fx.run_once();
    let tree = &record["tree"];
    assert!(tree.get("stray").is_some(), "the stray dir is still there");
    assert_eq!(tree["stray/notes.txt"], "keep me");
    assert!(
        tree.get("demo").is_some(),
        "the started Project has its dir"
    );
}

#[test]
fn project_dir_names_the_directory_the_launcher_runs_in_without_creating_it() {
    let mut fx = Fixture::new("state-dir-path");
    let path = project_dir(&fx.host.state_root, "demo");
    assert!(!path.exists());

    let (record, _) = fx.run_once();
    let cwd = fs::canonicalize(record["cwd"].as_str().unwrap()).unwrap();
    assert_eq!(cwd, fs::canonicalize(path).unwrap());
}

#[test]
fn each_start_appends_its_pid_to_the_starts_file() {
    let mut fx = Fixture::new("starts");
    let starts = fx.root.join("starts.txt");
    fx.set_var("STAND_IN_STARTS", starts.to_str().unwrap());

    let (first, _) = fx.run_once();
    let (second, _) = fx.run_once();

    let lines: Vec<String> = fs::read_to_string(&starts)
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    assert_eq!(lines, [first["pid"].to_string(), second["pid"].to_string()]);
}

#[test]
fn a_launcher_told_to_wait_for_a_file_runs_until_it_exists() {
    let mut fx = Fixture::new("wait-for");
    let gate = fx.root.join("gate");
    fx.set_var("STAND_IN_WAIT_FOR", gate.to_str().unwrap());
    let record = fx.record_path();
    fx.set_var("STAND_IN_RECORD", record.to_str().unwrap());

    let (tx, rx) = mpsc::channel();
    start(
        &fx.host,
        &fx.project,
        Run {
            args: vec![],
            time_limit: Duration::from_secs(30),
            output: None,
            env: BTreeMap::new(),
            report_pipe: None,
        },
        tx,
    )
    .unwrap();
    wait_for_record(&record);
    assert!(matches!(
        rx.recv_timeout(Duration::from_secs(10)),
        Ok(Report::StateDirectory { .. })
    ));
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());

    fs::write(&gate, "").unwrap();
    assert_eq!(
        next_report(&rx),
        Report::Exited {
            project: "demo".into(),
            code: Some(0),
            signal: None
        }
    );
}

#[test]
fn a_run_with_a_report_pipe_hands_the_launcher_it_as_fd_3() {
    let mut fx = Fixture::new("report-pipe");
    let (mut read_end, write_end) = report_pipe().unwrap();
    fx.report_pipe = Some(write_end);
    let text = "{\"a\":1}\n{\"b\":2}\n";
    fx.set_var("STAND_IN_REPORT", text);
    let (record, _) = fx.run_once();

    assert_eq!(REPORT_FD, 3);
    assert!(record["fds"].as_array().unwrap().contains(&Value::from(3)));
    assert_eq!(record["env"]["SPINDRIFT_REPORT_FD"], "3");
    assert_eq!(record["report_fd_is_pipe"], true);
    // EOF only arrives once every copy of the write end is gone, the parent's included.
    let mut got = String::new();
    read_end.read_to_string(&mut got).unwrap();
    assert_eq!(got, text);
}

#[test]
fn a_run_without_a_report_pipe_has_no_fd_3_and_no_report_variable() {
    let mut fx = Fixture::new("no-report-pipe");
    let (record, _) = fx.run_once();

    assert!(!record["fds"].as_array().unwrap().contains(&Value::from(3)));
    assert!(record["env"].get("SPINDRIFT_REPORT_FD").is_none());
    assert_eq!(record["report_fd_is_pipe"], false);
}

#[test]
fn a_per_run_variable_reaches_the_launcher() {
    let mut fx = Fixture::new("run-env");
    fx.env.insert("PER_RUN".into(), "yes".into());
    let (record, _) = fx.run_once();

    assert_eq!(record["env"]["PER_RUN"], "yes");
}

#[test]
fn per_run_variables_that_shadow_the_base_or_are_malformed_are_refused() {
    for (name, value) in [
        ("", "x"),
        ("A=B", "x"),
        ("PATH", "x"),
        ("GIT_CONFIG_GLOBAL", "x"),
        ("GIT_CONFIG_NOSYSTEM", "0"),
        ("SPINDRIFT_REPORT_FD", "9"),
        ("OK", "a\0b"),
    ] {
        let mut fx = Fixture::new("run-env-invalid");
        fx.env.insert(name.into(), value.into());
        let (tx, _rx) = mpsc::channel();
        let run = Run {
            args: vec![],
            time_limit: Duration::from_secs(30),
            output: None,
            env: fx.env.clone(),
            report_pipe: None,
        };
        let error = start(&fx.host, &fx.project, run, tx).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput, "{name:?}");
        assert!(!fx.state_dir().exists());
    }
}

#[test]
fn a_credential_rule_with_no_alternatives_is_refused() {
    let mut fx = Fixture::new("empty-credential-rule");
    fx.project.credentials = vec![vec![]];
    let (tx, _rx) = mpsc::channel();
    let run = Run {
        args: vec![],
        time_limit: Duration::from_secs(30),
        output: None,
        env: fx.env.clone(),
        report_pipe: None,
    };
    let error = start(&fx.host, &fx.project, run, tx).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert!(!fx.state_dir().exists());
}

#[test]
fn a_held_start_drops_the_report_pipe_so_its_reader_sees_eof() {
    let mut fx = Fixture::new("held-report-pipe");
    fx.project.credentials = vec![vec!["GH_TOKEN".into()]];
    let (mut read_end, write_end) = report_pipe().unwrap();
    fx.report_pipe = Some(write_end);
    let (tx, rx) = mpsc::channel();
    let run = Run {
        args: vec![],
        time_limit: Duration::from_secs(30),
        output: None,
        env: BTreeMap::new(),
        report_pipe: fx.report_pipe.take(),
    };
    start(&fx.host, &fx.project, run, tx).unwrap();

    assert!(matches!(next_report(&rx), Report::Held { .. }));
    let mut got = String::new();
    read_end.read_to_string(&mut got).unwrap();
    assert_eq!(got, "");
}

#[test]
fn a_credential_cannot_replace_a_per_run_or_report_variable() {
    use std::os::unix::fs::PermissionsExt;

    let mut fx = Fixture::new("credential-shadow");
    let file = fx.root.join("host.secrets");
    fs::write(
        &file,
        "SPINDRIFT_REPORT_FD=9\nSPINDRIFT_SKIP_LATE_MERGE_SWEEP=0\n",
    )
    .unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    fx.host.secrets_file = Some(file);
    fx.project.credentials = vec![
        vec!["SPINDRIFT_REPORT_FD".into()],
        vec!["SPINDRIFT_SKIP_LATE_MERGE_SWEEP".into()],
    ];
    fx.env
        .insert("SPINDRIFT_SKIP_LATE_MERGE_SWEEP".into(), "1".into());
    let (_read_end, write_end) = report_pipe().unwrap();
    fx.report_pipe = Some(write_end);
    let (record, _) = fx.run_once();

    assert_eq!(record["env"]["SPINDRIFT_REPORT_FD"], "3");
    assert_eq!(record["env"]["SPINDRIFT_SKIP_LATE_MERGE_SWEEP"], "1");
}

#[test]
fn a_script_beside_the_launcher_path_picks_each_runs_variables_and_logs_in_order() {
    let mut fx = Fixture::new("script");
    let bin = fx.root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(stand_in(), bin.join("demo")).unwrap();
    fx.project.launcher = bin.join("demo");
    let log = fx.root.join("log");
    let script = serde_json::json!({
        "env": { "STAND_IN_RECORD": fx.record_path() },
        "log": log,
        "runs": { "dispatch": [{ "STAND_IN_EXIT": "3" }, { "STAND_IN_EXIT": "4" }] },
    });
    fs::write(bin.join("demo.script.json"), script.to_string()).unwrap();

    let mut lines = Vec::new();
    // The third run is past the end of the list and repeats the last entry.
    for expected in [3, 4, 4] {
        let (tx, rx) = mpsc::channel();
        start(
            &fx.host,
            &fx.project,
            Run {
                args: vec!["dispatch".into()],
                time_limit: Duration::from_secs(30),
                output: None,
                env: BTreeMap::new(),
                report_pipe: None,
            },
            tx,
        )
        .unwrap();
        let report = next_report(&rx);
        assert_eq!(
            report,
            Report::Exited {
                project: "demo".into(),
                code: Some(expected),
                signal: None
            }
        );
        let record: Value = serde_json::from_slice(&fs::read(fx.record_path()).unwrap()).unwrap();
        let pid = record["pid"].as_u64().unwrap();
        lines.push(format!("start dispatch {pid}"));
        lines.push(format!("exit {pid}"));
    }
    assert_eq!(
        fs::read_to_string(&log)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        lines
    );
}

/// The launcher's PATH is the fixed base, so the test names git and sh by absolute path.
fn on_search_path(program: &str) -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| panic!("{program} is not on the test's PATH"))
}

#[test]
fn git_in_the_launcher_reads_only_the_declared_configuration() {
    let mut fx = Fixture::new("git-identity");
    fs::write(
        &fx.host.git_config,
        "[user]\n\tname = Declared Name\n\temail = declared@example.invalid\n",
    )
    .unwrap();
    let git = on_search_path("git");
    let script = fx.root.join("launcher.sh");
    fs::write(
        &script,
        format!(
            "{git} config --get user.name\n\
             {git} config --get user.email\n\
             {git} ls-remote --get-url https://github.com/example/demo\n\
             {git} config --list --show-origin\n",
            git = git.display(),
        ),
    )
    .unwrap();
    // Run through sh rather than exec the script: a concurrent test's fork can hold the
    // write fd open, and exec of a file open for writing fails with ETXTBSY.
    fx.project.launcher = on_search_path("sh");
    fx.output = Some("katabatic-git.out".into());
    let (tx, rx) = mpsc::channel();
    start(
        &fx.host,
        &fx.project,
        Run {
            args: vec![script.to_str().unwrap().into()],
            time_limit: Duration::from_secs(30),
            output: fx.output.clone(),
            env: BTreeMap::new(),
            report_pipe: None,
        },
        tx,
    )
    .unwrap();
    assert!(matches!(
        next_report(&rx),
        Report::Exited { code: Some(0), .. }
    ));

    let out = fs::read_to_string(fx.state_dir().join("katabatic-git.out")).unwrap();
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        lines[..3],
        [
            "Declared Name",
            "declared@example.invalid",
            "https://github.com/example/demo"
        ]
    );
    let origin = format!("file:{}", fx.host.git_config.display());
    for line in &lines[3..] {
        assert!(line.starts_with(&origin), "setting from elsewhere: {line}");
    }
}

#[test]
fn start_runs_on_the_credentials_it_is_given_and_reads_no_secrets_file() {
    use std::os::unix::fs::PermissionsExt;

    let mut fx = Fixture::new("credentials-given");
    let file = fx.root.join("host.secrets");
    fs::write(&file, "GH_TOKEN=first\n").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    fx.host.secrets_file = Some(file.clone());
    fx.project.credentials = vec![vec!["GH_TOKEN".into()]];
    let credentials = read_credentials(&fx.host, &fx.project);
    fs::remove_file(&file).unwrap();

    let record = fx.record_path();
    fx.set_var("STAND_IN_RECORD", record.to_str().unwrap());
    let (tx, rx) = mpsc::channel();
    let run = Run {
        args: vec![],
        time_limit: Duration::from_secs(30),
        output: None,
        env: BTreeMap::new(),
        report_pipe: None,
    };
    launch::start(&fx.host, &fx.project, run, credentials, tx).unwrap();

    assert!(matches!(next_report(&rx), Report::Exited { .. }));
    let record: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    assert_eq!(record["env"]["GH_TOKEN"], "first");
}
