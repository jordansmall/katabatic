use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::launch::{self, Host, Project, Report, Run, read_credentials};
use katabatic::secrets::FileProblem;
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
}

impl Fixture {
    fn new(label: &str) -> Fixture {
        let root = unique_dir(label);
        let host = Host {
            state_root: root.join("state"),
            katabatic_bins: vec![],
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
        self.project.credentials = names.iter().map(|n| vec![n.to_string()]).collect();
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

    /// Starts the stand-in without waiting for it; start() itself must succeed.
    fn start_only(&mut self, time_limit: Duration) -> Receiver<Report> {
        let record = self.record_path();
        self.host
            .extra_vars
            .insert("STAND_IN_RECORD".into(), record.to_str().unwrap().into());
        let (tx, rx) = mpsc::channel();
        start(
            &self.host,
            &self.project,
            Run {
                args: vec![],
                time_limit,
                output: None,
                env: BTreeMap::new(),
                report_pipe: None,
            },
            tx,
        )
        .unwrap();
        rx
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
                output: None,
                env: BTreeMap::new(),
                report_pipe: None,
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

#[test]
fn a_file_readable_by_other_starts_nothing_and_holds_the_project() {
    let mut fx = Fixture::new("hold-refused");
    let file = fx.secrets("host.secrets", "TOKEN=x\n");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    fx.host.secrets_file = Some(file.clone());
    fx.declare(&["TOKEN"]);

    let rx = fx.start_only(Duration::from_secs(30));

    assert_eq!(
        next_report(&rx),
        Report::Held {
            project: "demo".into(),
            missing: vec![vec!["TOKEN".into()]],
            files: vec![(file, FileProblem::ReadableByOther)],
        }
    );
    assert!(!fx.record_path().exists());
    assert!(!fx.state_dir().exists());
}

#[test]
fn a_missing_declared_name_starts_nothing_and_is_named_in_the_hold() {
    let mut fx = Fixture::new("hold-missing");
    fx.host.secrets_file = Some(fx.secrets("host.secrets", "HAVE=1\n"));
    fx.declare(&["HAVE", "ZED", "ABSENT"]);

    let rx = fx.start_only(Duration::from_secs(30));

    assert_eq!(
        next_report(&rx),
        Report::Held {
            project: "demo".into(),
            missing: vec![vec!["ABSENT".into()], vec!["ZED".into()]],
            files: vec![],
        }
    );
    assert!(!fx.record_path().exists());
    assert!(!fx.state_dir().exists());
}

#[test]
fn an_absent_file_starts_nothing_and_holds_even_with_no_names_declared() {
    let mut fx = Fixture::new("hold-absent");
    let file = fx.root.join("nowhere.secrets");
    fx.host.secrets_file = Some(file.clone());

    let rx = fx.start_only(Duration::from_secs(30));

    assert_eq!(
        next_report(&rx),
        Report::Held {
            project: "demo".into(),
            missing: vec![],
            files: vec![(file, FileProblem::Absent)],
        }
    );
    assert!(!fx.record_path().exists());
    assert!(!fx.state_dir().exists());
}

#[test]
fn an_unreadable_file_starts_nothing_and_holds_the_project() {
    // SAFETY: geteuid has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        // Root reads a mode 000 file, so the file would not be unreadable.
        eprintln!("skipped: running as root");
        return;
    }
    let mut fx = Fixture::new("hold-unreadable");
    let file = fx.secrets("host.secrets", "TOKEN=x\n");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
    fx.host.secrets_file = Some(file.clone());
    fx.declare(&["TOKEN"]);

    let rx = fx.start_only(Duration::from_secs(30));

    assert_eq!(
        next_report(&rx),
        Report::Held {
            project: "demo".into(),
            missing: vec![vec!["TOKEN".into()]],
            files: vec![(file, FileProblem::Unreadable)],
        }
    );
    assert!(!fx.record_path().exists());
    assert!(!fx.state_dir().exists());
}

#[test]
fn fixing_the_file_ends_the_hold_at_the_next_start() {
    let mut fx = Fixture::new("hold-fixed");
    let file = fx.secrets("host.secrets", "TOKEN=fine\n");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    fx.host.secrets_file = Some(file.clone());
    fx.declare(&["TOKEN"]);

    let rx = fx.start_only(Duration::from_secs(30));
    assert!(matches!(next_report(&rx), Report::Held { .. }));
    assert!(!fx.record_path().exists());

    fx.secrets("host.secrets", "TOKEN=fine\n");
    let (record, report) = fx.run_once();

    assert_eq!(record["env"]["TOKEN"], "fine");
    assert!(matches!(report, Report::Exited { code: Some(0), .. }));
}

#[test]
fn one_projects_hold_does_not_stop_another_project_starting() {
    let mut fx = Fixture::new("hold-isolated");
    fx.host.secrets_file = Some(fx.secrets("host.secrets", "SHARED=ok\n"));
    fx.project.secrets_file = Some(fx.root.join("nowhere.secrets"));
    fx.declare(&["SHARED"]);
    let rx = fx.start_only(Duration::from_secs(30));
    assert!(matches!(next_report(&rx), Report::Held { .. }));
    assert!(!fx.record_path().exists());

    fx.project = Project {
        name: "other".into(),
        launcher: stand_in(),
        runtime_bin: fx.root.join("runtime-bin"),
        helper_bins: vec![],
        credentials: vec![vec!["SHARED".into()]],
        secrets_file: None,
    };
    let (record, report) = fx.run_once();

    assert_eq!(record["env"]["SHARED"], "ok");
    assert!(matches!(report, Report::Exited { code: Some(0), .. }));
}

fn wait_for_file(path: &Path) {
    for _ in 0..1000 {
        if path.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("{} never appeared", path.display());
}

#[test]
fn a_later_hold_leaves_the_running_launcher_alone() {
    let mut fx = Fixture::new("hold-running");
    let file = fx.secrets("host.secrets", "TOKEN=original\n");
    fx.host.secrets_file = Some(file.clone());
    fx.host
        .extra_vars
        .insert("STAND_IN_HANG".into(), "1".into());
    fx.declare(&["TOKEN"]);

    let first = fx.start_only(Duration::from_secs(2));
    wait_for_file(&fx.record_path());
    let record: Value = serde_json::from_slice(&fs::read(fx.record_path()).unwrap()).unwrap();
    let pid = record["pid"].as_i64().unwrap() as i32;
    assert_eq!(record["env"]["TOKEN"], "original");

    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    let second = fx.start_only(Duration::from_secs(2));

    assert!(matches!(next_report(&second), Report::Held { .. }));
    // SAFETY: signal 0 only probes whether the process exists.
    assert_eq!(unsafe { libc::kill(pid, 0) }, 0, "the launcher was stopped");
    assert_eq!(
        next_report(&first),
        Report::TimedOut {
            project: "demo".into(),
            time_limit: Duration::from_secs(2),
        }
    );
}

#[test]
fn no_credential_value_appears_in_a_report_or_the_launchers_arguments() {
    const VALUE: &str = "zq7-distinct-value-91";
    let mut fx = Fixture::new("no-leak");
    fx.host.secrets_file = Some(fx.secrets("host.secrets", &format!("TOKEN={VALUE}\n")));
    fx.declare(&["TOKEN"]);

    let (record, report) = fx.run_once();
    assert_eq!(record["env"]["TOKEN"], VALUE);
    assert!(!record["args"].to_string().contains(VALUE));
    assert!(!format!("{report:?}").contains(VALUE));

    fx.declare(&["TOKEN", "OTHER"]);
    let rx = fx.start_only(Duration::from_secs(30));
    let held = next_report(&rx);
    assert!(matches!(held, Report::Held { .. }));
    assert!(!format!("{held:?}").contains(VALUE));

    fx.declare(&["TOKEN"]);
    fx.secrets(
        "host.secrets",
        &format!("TOKEN={VALUE}\nBAD LINE {VALUE}\n"),
    );
    let rx = fx.start_only(Duration::from_secs(30));
    let held = next_report(&rx);
    assert!(matches!(held, Report::Held { .. }));
    assert!(!format!("{held:?}").contains(VALUE));
}

#[test]
fn comment_and_blank_lines_are_skipped() {
    let mut fx = Fixture::new("parse-skip");
    fx.host.secrets_file = Some(fx.secrets("host.secrets", "# comment\n\nTOKEN=x\n# TOKEN=y\n"));
    fx.declare(&["TOKEN"]);

    let (record, _) = fx.run_once();

    assert_eq!(record["env"]["TOKEN"], "x");
}

#[test]
fn a_malformed_line_holds_the_project_and_names_its_line() {
    let cases: [(&str, &[u8]); 4] = [
        ("no equals sign", b"TOKEN=x\nJUSTWORDS\n"),
        ("name with a dash", b"TOKEN=x\nAPI-TOKEN=x\n"),
        ("name starting with a digit", b"TOKEN=x\n1X=y\n"),
        ("NUL in the line", b"TOKEN=x\nOTHER=a\0b\n"),
    ];
    let invalid_utf8: (&str, &[u8]) = ("invalid UTF-8", b"TOKEN=x\nOTHER=\xff\xfe\n");
    for (what, body) in cases.into_iter().chain([invalid_utf8]) {
        let mut fx = Fixture::new("parse-malformed");
        let file = fx.root.join("host.secrets");
        fs::write(&file, body).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        fx.host.secrets_file = Some(file.clone());
        fx.declare(&["TOKEN"]);

        let rx = fx.start_only(Duration::from_secs(30));

        assert_eq!(
            next_report(&rx),
            Report::Held {
                project: "demo".into(),
                missing: vec![vec!["TOKEN".into()]],
                files: vec![(file, FileProblem::Malformed { line: 2 })],
            },
            "{what}"
        );
        assert!(!fx.record_path().exists(), "{what}");
        assert!(!fx.state_dir().exists(), "{what}");
    }
}

#[test]
fn a_bad_credential_name_is_refused_and_nothing_starts() {
    let names = [
        "",
        "A=B",
        "A\0B",
        "PATH",
        "HOME",
        "USER",
        "XDG_RUNTIME_DIR",
        "TMPDIR",
        "LANG",
        "GIT_CONFIG_GLOBAL",
        "GIT_CONFIG_NOSYSTEM",
        "API-TOKEN",
        "1TOKEN",
    ];
    for name in names {
        let mut fx = Fixture::new("bad-credential-name");
        // The attack the PATH case guards against: a Secrets file overriding the base.
        fx.host.secrets_file = Some(fx.secrets("host.secrets", "PATH=/attacker/bin\n"));
        fx.declare(&[name]);
        fx.host.extra_vars.insert(
            "STAND_IN_RECORD".into(),
            fx.record_path().to_str().unwrap().into(),
        );

        let (tx, rx) = mpsc::channel();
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

        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput, "{name:?}");
        assert!(rx.try_recv().is_err(), "{name:?}");
        assert!(!fx.record_path().exists(), "{name:?}");
        assert!(!fx.state_dir().exists(), "{name:?}");
    }
}

#[test]
fn a_directory_at_the_secrets_path_holds_the_project() {
    let mut fx = Fixture::new("hold-directory");
    let dir = fx.root.join("a-directory");
    fs::create_dir(&dir).unwrap();
    fx.host.secrets_file = Some(dir.clone());
    fx.declare(&["TOKEN"]);

    let rx = fx.start_only(Duration::from_secs(30));

    assert_eq!(
        next_report(&rx),
        Report::Held {
            project: "demo".into(),
            missing: vec![vec!["TOKEN".into()]],
            files: vec![(dir, FileProblem::Unreadable)],
        }
    );
    assert!(!fx.record_path().exists());
    assert!(!fx.state_dir().exists());
}

#[test]
fn a_fifo_at_the_secrets_path_holds_the_project_without_blocking() {
    let mut fx = Fixture::new("hold-fifo");
    let fifo = fx.root.join("a-fifo");
    let c_path = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
    fx.host.secrets_file = Some(fifo.clone());
    fx.declare(&["TOKEN"]);

    // start() runs on its own thread so a hang fails this test instead of wedging it.
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let rx = fx.start_only(Duration::from_secs(30));
        let report = next_report(&rx);
        let started = fx.record_path().exists() || fx.state_dir().exists();
        let _ = done_tx.send((report, started));
    });
    let (report, started) = done_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("start() hung on a FIFO");

    assert_eq!(
        report,
        Report::Held {
            project: "demo".into(),
            missing: vec![vec!["TOKEN".into()]],
            files: vec![(fifo, FileProblem::Unreadable)],
        }
    );
    assert!(!started);
}

#[test]
fn a_rule_is_met_by_either_alternative_and_only_the_supplied_one_reaches_the_launcher() {
    let mut fx = Fixture::new("rule-one-alternative");
    fx.host.secrets_file = Some(fx.secrets("host.secrets", "ANTHROPIC_API_KEY=key\n"));
    fx.project.credentials = vec![vec![
        "CLAUDE_CODE_OAUTH_TOKEN".into(),
        "ANTHROPIC_API_KEY".into(),
    ]];

    let (record, _) = fx.run_once();

    assert_eq!(record["env"]["ANTHROPIC_API_KEY"], "key");
    assert!(record["env"].get("CLAUDE_CODE_OAUTH_TOKEN").is_none());
}

#[test]
fn an_unmet_rule_holds_the_project_as_one_need_naming_every_alternative() {
    let mut fx = Fixture::new("rule-unmet");
    fx.host.secrets_file = Some(fx.secrets("host.secrets", "OTHER=1\n"));
    fx.project.credentials = vec![vec![
        "CLAUDE_CODE_OAUTH_TOKEN".into(),
        "ANTHROPIC_API_KEY".into(),
    ]];

    let rx = fx.start_only(Duration::from_secs(30));

    assert_eq!(
        next_report(&rx),
        Report::Held {
            project: "demo".into(),
            missing: vec![vec![
                "CLAUDE_CODE_OAUTH_TOKEN".into(),
                "ANTHROPIC_API_KEY".into()
            ]],
            files: vec![],
        }
    );
    assert!(!fx.record_path().exists());
}

#[test]
fn supplying_both_alternatives_of_a_rule_passes_both() {
    let mut fx = Fixture::new("rule-both-alternatives");
    fx.host.secrets_file = Some(fx.secrets(
        "host.secrets",
        "CLAUDE_CODE_OAUTH_TOKEN=oauth\nANTHROPIC_API_KEY=key\n",
    ));
    fx.project.credentials = vec![vec![
        "CLAUDE_CODE_OAUTH_TOKEN".into(),
        "ANTHROPIC_API_KEY".into(),
    ]];

    let (record, _) = fx.run_once();

    assert_eq!(record["env"]["CLAUDE_CODE_OAUTH_TOKEN"], "oauth");
    assert_eq!(record["env"]["ANTHROPIC_API_KEY"], "key");
}
