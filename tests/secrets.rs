use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::launch::{self, Host, Project, Report, Run, read_credentials};
use katabatic::secrets::{FileProblem, Source};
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

    fn declare_optional(&mut self, names: &[&str]) {
        self.project.optional = names.iter().map(|n| n.to_string()).collect();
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

    /// A directory holding one executable `name` that prints `output`.
    fn program_dir(&self, dir: &str, name: &str, output: &str) -> PathBuf {
        let dir_path = self.root.join(dir);
        fs::create_dir_all(&dir_path).unwrap();
        let program = dir_path.join(name);
        fs::write(&program, format!("#!/bin/sh\necho {output}\n")).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        dir_path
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
        optional: vec![],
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

fn parse_file(label: &str, body: &str) -> Result<katabatic::secrets::Secrets, FileProblem> {
    let fx = Fixture::new(label);
    katabatic::secrets::read(&fx.secrets("parse.secrets", body))
}

#[test]
fn a_cmd_line_is_a_command_for_its_stem_with_its_line() {
    let secrets = parse_file("parse-cmd", "# note\nTOKEN_CMD=echo hi\nPLAIN=v\n").unwrap();

    assert_eq!(
        secrets.get("TOKEN"),
        Some(Source::Command {
            command: "echo hi",
            line: 2
        })
    );
    assert_eq!(secrets.get("PLAIN"), Some(Source::Value("v")));
    assert_eq!(secrets.get("TOKEN_CMD"), None);
}

#[test]
fn a_name_and_its_cmd_in_one_file_are_malformed_at_the_later_line() {
    for (what, body) in [
        ("value then command", "X=1\nOK=1\nX_CMD=echo\n"),
        ("command then value", "OK=1\nX_CMD=echo\nX=1\n"),
    ] {
        assert_eq!(
            parse_file("parse-both-forms", body).unwrap_err(),
            FileProblem::Malformed { line: 3 },
            "{what}"
        );
    }
}

#[test]
fn a_repeated_cmd_line_keeps_the_last_and_x_cmd_cmd_is_a_command_for_x_cmd() {
    let secrets = parse_file("parse-repeat", "X_CMD=a\nX_CMD=b\nY_CMD_CMD=c\n_CMD=d\n").unwrap();

    assert_eq!(
        secrets.get("X"),
        Some(Source::Command {
            command: "b",
            line: 2
        })
    );
    assert_eq!(
        secrets.get("Y_CMD"),
        Some(Source::Command {
            command: "c",
            line: 3
        })
    );
    assert_eq!(secrets.get("_CMD"), Some(Source::Value("d")));
}

impl Fixture {
    /// An owner-only executable script, so a Secrets line can name it by absolute path.
    fn script(&self, file: &str, body: &str) -> String {
        let path = self.root.join(file);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        path.to_str().unwrap().to_string()
    }
}

#[test]
fn a_cmd_line_supplies_the_name_and_the_launcher_never_sees_the_cmd_name() {
    let mut fx = Fixture::new("cmd-supplies");
    let script = fx.script("token.sh", "echo tok-from-command");
    fx.host.secrets_file = Some(fx.secrets("host.secrets", &format!("GH_TOKEN_CMD={script}\n")));
    fx.declare(&["GH_TOKEN"]);

    let (record, _) = fx.run_once();

    assert_eq!(record["env"]["GH_TOKEN"], "tok-from-command");
    assert!(record["env"].get("GH_TOKEN_CMD").is_none());
}

#[cfg(not(target_os = "macos"))]
#[test]
fn a_secret_command_and_the_launcher_both_see_tmp_as_tmpdir_off_macos() {
    let mut fx = Fixture::new("cmd-tmpdir-linux");
    let script = fx.script("tmpdir.sh", "echo \"$TMPDIR\"");
    fx.host.secrets_file = Some(fx.secrets("host.secrets", &format!("SEEN_CMD={script}\n")));
    fx.declare(&["SEEN"]);

    let (record, _) = fx.run_once();

    assert_eq!(record["env"]["SEEN"], "/tmp");
    assert_eq!(record["env"]["TMPDIR"], "/tmp");
}

#[cfg(target_os = "macos")]
#[test]
fn a_secret_command_gets_the_accounts_own_temp_dir_while_the_launcher_keeps_tmp() {
    let mut fx = Fixture::new("cmd-tmpdir-macos");
    let script = fx.script("tmpdir.sh", "echo \"$TMPDIR\"");
    fx.host.secrets_file = Some(fx.secrets("host.secrets", &format!("SEEN_CMD={script}\n")));
    fx.declare(&["SEEN"]);
    // The system's own answer, trailing '/' included.
    let reported = std::process::Command::new("/usr/bin/getconf")
        .arg("DARWIN_USER_TEMP_DIR")
        .output()
        .unwrap();
    let expected = String::from_utf8(reported.stdout)
        .unwrap()
        .trim_end_matches('\n')
        .to_owned();
    assert!(expected.starts_with('/'), "{expected:?}");

    let (record, _) = fx.run_once();

    assert_eq!(record["env"]["SEEN"], expected.as_str());
    assert_eq!(record["env"]["TMPDIR"], "/tmp");
}

#[test]
fn a_cmd_line_for_an_undeclared_name_is_never_run() {
    let mut fx = Fixture::new("cmd-undeclared");
    let marker = fx.root.join("ran");
    let script = fx.script(
        "other.sh",
        &format!("echo x > {}\necho v", marker.display()),
    );
    fx.host.secrets_file =
        Some(fx.secrets("host.secrets", &format!("OTHER_CMD={script}\nTOKEN=t\n")));
    fx.declare(&["TOKEN"]);

    let (record, _) = fx.run_once();

    assert_eq!(record["env"]["TOKEN"], "t");
    assert!(record["env"].get("OTHER").is_none());
    assert!(!marker.exists());
}

#[test]
fn the_projects_own_entry_wins_per_name_whichever_form_either_file_uses() {
    let mut fx = Fixture::new("cmd-precedence");
    let marker = fx.root.join("ran");
    let loud = fx.script(
        "host.sh",
        &format!("echo x > {}\necho host-cmd", marker.display()),
    );
    let own_cmd = fx.script("own.sh", "echo own-cmd");
    fx.host.secrets_file = Some(fx.secrets(
        "host.secrets",
        &format!("A_CMD={loud}\nB=host-value\nC_CMD={loud}\n"),
    ));
    fx.project.secrets_file = Some(fx.secrets(
        "own.secrets",
        &format!("A=own-value\nB_CMD={own_cmd}\nC_CMD={own_cmd}\n"),
    ));
    fx.declare(&["A", "B", "C"]);

    let (record, _) = fx.run_once();

    assert_eq!(record["env"]["A"], "own-value");
    assert_eq!(record["env"]["B"], "own-cmd");
    assert_eq!(record["env"]["C"], "own-cmd");
    assert!(!marker.exists(), "a shadowed host-wide command was run");
}

#[test]
fn a_failing_or_empty_command_holds_the_project_with_its_file_and_line() {
    let cases = [
        ("exit 1", FileProblem::CommandFailed { line: 2 }),
        (
            "echo secret-output; exit 3",
            FileProblem::CommandFailed { line: 2 },
        ),
        ("printf '\\n'", FileProblem::CommandEmpty { line: 2 }),
        (
            "exec /nonexistent/never",
            FileProblem::CommandFailed { line: 2 },
        ),
    ];
    for (body, problem) in cases {
        let mut fx = Fixture::new("cmd-hold");
        let script = fx.script("token.sh", body);
        let file = fx.secrets("host.secrets", &format!("# c\nTOKEN_CMD={script}\n"));
        fx.host.secrets_file = Some(file.clone());
        fx.declare(&["TOKEN"]);

        let rx = fx.start_only(Duration::from_secs(30));

        assert_eq!(
            next_report(&rx),
            Report::Held {
                project: "demo".into(),
                missing: vec![],
                files: vec![(file, problem)],
            },
            "{body}"
        );
        assert!(!fx.record_path().exists(), "{body}");
    }
}

#[test]
fn a_command_that_cannot_be_started_holds_the_project() {
    let mut fx = Fixture::new("cmd-unstartable");
    let file = fx.secrets("host.secrets", "TOKEN_CMD=/nonexistent/never\n");
    fx.host.secrets_file = Some(file.clone());
    fx.declare(&["TOKEN"]);

    let rx = fx.start_only(Duration::from_secs(30));

    assert_eq!(
        next_report(&rx),
        Report::Held {
            project: "demo".into(),
            missing: vec![],
            files: vec![(file, FileProblem::CommandFailed { line: 1 })],
        }
    );
}

#[test]
fn a_command_sees_only_the_base_variables_and_katabatics_own_programs() {
    let mut fx = Fixture::new("cmd-env");
    let bins = fx.root.join("bins");
    fx.host.katabatic_bins = vec![bins.clone()];
    fx.project.helper_bins = vec![fx.root.join("helper-bin")];
    let seen = fx.root.join("seen");
    let script = fx.script(
        "token.sh",
        // dash and bash quote `export -p` values differently, so PATH is
        // printed on its own.
        &format!(
            "{{ export -p; printf 'PATH=%s\\n' \"$PATH\"; }} > {}\necho t",
            seen.display()
        ),
    );
    fx.host.secrets_file = Some(fx.secrets("host.secrets", &format!("TOKEN_CMD={script}\n")));
    fx.declare(&["TOKEN"]);

    fx.run_once();

    let seen = fs::read_to_string(seen).unwrap();
    assert!(
        seen.lines()
            .any(|l| l == format!("PATH={}", bins.display())),
        "{seen}"
    );
    assert!(seen.contains("GIT_CONFIG_NOSYSTEM"), "{seen}");
    assert!(!seen.contains("STAND_IN_RECORD"), "{seen}");
    assert!(!seen.contains("SPINDRIFT_REPORT_FD"), "{seen}");
}

#[test]
fn a_command_runs_afresh_at_every_start() {
    let mut fx = Fixture::new("cmd-afresh");
    let counter = fx.root.join("count");
    let script = fx.script(
        "token.sh",
        &format!("echo x >> {}\necho t", counter.display()),
    );
    fx.host.secrets_file = Some(fx.secrets("host.secrets", &format!("TOKEN_CMD={script}\n")));
    fx.declare(&["TOKEN"]);

    fx.run_once();
    fx.run_once();

    assert_eq!(fs::read_to_string(counter).unwrap().lines().count(), 2);
}

#[test]
fn a_file_readable_by_other_is_refused_even_with_a_cmd_line() {
    let mut fx = Fixture::new("cmd-readable");
    let marker = fx.root.join("ran");
    let script = fx.script(
        "token.sh",
        &format!("echo x > {}\necho t", marker.display()),
    );
    let file = fx.secrets("host.secrets", &format!("TOKEN_CMD={script}\n"));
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
    assert!(!marker.exists());
}

#[test]
fn a_file_problem_runs_no_command_even_one_the_bad_file_would_have_shadowed() {
    let mut fx = Fixture::new("cmd-bad-own-file");
    let marker = fx.root.join("ran");
    let script = fx.script(
        "host.sh",
        &format!("echo x > {}\necho host-cmd", marker.display()),
    );
    fx.host.secrets_file = Some(fx.secrets("host.secrets", &format!("GH_TOKEN_CMD={script}\n")));
    let own = fx.root.join("own.secrets");
    fs::write(&own, "GH_TOKEN=x\nJUSTWORDS\n").unwrap();
    fs::set_permissions(&own, fs::Permissions::from_mode(0o600)).unwrap();
    fx.project.secrets_file = Some(own.clone());
    fx.declare(&["GH_TOKEN"]);

    let rx = fx.start_only(Duration::from_secs(30));

    assert_eq!(
        next_report(&rx),
        Report::Held {
            project: "demo".into(),
            missing: vec![],
            files: vec![(own, FileProblem::Malformed { line: 2 })],
        }
    );
    assert!(
        !marker.exists(),
        "a command ran although the Hold was certain"
    );
}

#[test]
fn debug_output_of_a_source_never_shows_a_value() {
    let shown = format!("{:?}", Source::Value("hunter2-secret"));
    assert!(!shown.contains("hunter2-secret"), "{shown}");
}

#[test]
fn a_bare_program_name_in_a_secret_command_bin_supplies_the_name() {
    let mut fx = Fixture::new("cmd-bare-declared");
    let dir = fx.program_dir("secret-bin", "fetch-token", "tok-from-bin");
    fx.host.secret_command_bins = vec![dir];
    fx.host.secrets_file = Some(fx.secrets("host.secrets", "TOKEN_CMD=fetch-token\n"));
    fx.declare(&["TOKEN"]);

    let (record, _) = fx.run_once();

    assert_eq!(record["env"]["TOKEN"], "tok-from-bin");
}

#[test]
fn a_bare_program_name_in_no_declared_directory_holds_the_project() {
    let mut fx = Fixture::new("cmd-bare-undeclared");
    fx.program_dir("secret-bin", "fetch-token", "tok-from-bin");
    let file = fx.secrets("host.secrets", "TOKEN_CMD=fetch-token\n");
    fx.host.secrets_file = Some(file.clone());
    fx.declare(&["TOKEN"]);

    let rx = fx.start_only(Duration::from_secs(30));

    assert_eq!(
        next_report(&rx),
        Report::Held {
            project: "demo".into(),
            missing: vec![],
            files: vec![(file, FileProblem::CommandFailed { line: 1 })],
        }
    );
}

#[test]
fn the_secret_command_path_is_katabatics_bins_then_the_secret_command_bins() {
    let mut fx = Fixture::new("cmd-path-order");
    let (kb, sb) = (fx.root.join("kbin"), fx.root.join("sbin"));
    fx.host.katabatic_bins = vec![kb.clone()];
    fx.host.secret_command_bins = vec![sb.clone()];
    let seen = fx.root.join("seen");
    let script = fx.script(
        "token.sh",
        &format!("printf '%s' \"$PATH\" > {}\necho t", seen.display()),
    );
    fx.host.secrets_file = Some(fx.secrets("host.secrets", &format!("TOKEN_CMD={script}\n")));
    fx.declare(&["TOKEN"]);

    fx.run_once();

    assert_eq!(
        fs::read_to_string(seen).unwrap(),
        format!("{}:{}", kb.display(), sb.display())
    );
}

#[test]
fn the_launcher_path_never_gains_the_secret_command_bins() {
    let mut fx = Fixture::new("launcher-path-unchanged");
    fx.host.katabatic_bins = vec![fx.root.join("kbin")];
    fx.host.secret_command_bins = vec![fx.root.join("sbin")];
    fx.project.helper_bins = vec![fx.root.join("helper-bin")];

    let (record, _) = fx.run_once();

    let expected = format!(
        "{}:{}:{}",
        fx.project.runtime_bin.display(),
        fx.root.join("helper-bin").display(),
        fx.root.join("kbin").display()
    );
    assert_eq!(record["env"]["PATH"], expected);
}

#[test]
fn an_optional_name_a_file_supplies_reaches_the_launcher() {
    let mut fx = Fixture::new("optional-value");
    fx.host.secrets_file = Some(fx.secrets("host.secrets", "EXTRA=bonus\n"));
    fx.declare_optional(&["EXTRA"]);

    let (record, _) = fx.run_once();

    assert_eq!(record["env"]["EXTRA"], "bonus");
}

#[test]
fn a_missing_optional_name_neither_holds_the_project_nor_reaches_the_launcher() {
    let mut fx = Fixture::new("optional-missing");
    fx.host.secrets_file = Some(fx.secrets("host.secrets", "HAVE=1\n"));
    fx.declare(&["HAVE"]);
    fx.declare_optional(&["ABSENT"]);

    let (record, report) = fx.run_once();

    assert_eq!(record["env"]["HAVE"], "1");
    assert!(record["env"].get("ABSENT").is_none());
    assert!(!matches!(report, Report::Held { .. }));
}

#[test]
fn a_hold_for_a_required_name_does_not_list_the_optional_ones() {
    let mut fx = Fixture::new("optional-not-in-need");
    fx.host.secrets_file = Some(fx.secrets("host.secrets", "SPARE=1\n"));
    fx.declare(&["NEEDED"]);
    fx.declare_optional(&["SPARE", "ABSENT"]);

    let rx = fx.start_only(Duration::from_secs(30));

    assert_eq!(
        next_report(&rx),
        Report::Held {
            project: "demo".into(),
            missing: vec![vec!["NEEDED".into()]],
            files: vec![],
        }
    );
}

#[test]
fn an_optional_command_that_fails_or_prints_nothing_starts_the_project_without_the_name() {
    for body in ["exit 1", "echo secret-output; exit 3", "printf '\\n'"] {
        let mut fx = Fixture::new("optional-cmd-fails");
        let script = fx.script("extra.sh", body);
        fx.host.secrets_file = Some(fx.secrets("host.secrets", &format!("EXTRA_CMD={script}\n")));
        fx.declare_optional(&["EXTRA"]);

        let (record, report) = fx.run_once();

        assert!(record["env"].get("EXTRA").is_none(), "{body}");
        assert!(!matches!(report, Report::Held { .. }), "{body}");
    }
}

#[test]
fn an_optional_command_that_succeeds_supplies_the_name() {
    let mut fx = Fixture::new("optional-cmd-ok");
    let script = fx.script("extra.sh", "echo from-command");
    fx.host.secrets_file = Some(fx.secrets("host.secrets", &format!("EXTRA_CMD={script}\n")));
    fx.declare_optional(&["EXTRA"]);

    let (record, _) = fx.run_once();

    assert_eq!(record["env"]["EXTRA"], "from-command");
    assert!(record["env"].get("EXTRA_CMD").is_none());
}

#[test]
fn the_projects_own_entry_wins_for_an_optional_name_whichever_form_either_file_uses() {
    let mut fx = Fixture::new("optional-precedence");
    let marker = fx.root.join("ran");
    let loud = fx.script(
        "host.sh",
        &format!("echo x > {}\necho host-cmd", marker.display()),
    );
    let own_cmd = fx.script("own.sh", "echo own-cmd");
    fx.host.secrets_file = Some(fx.secrets(
        "host.secrets",
        &format!("A_CMD={loud}\nB=host-value\nC=host-value\n"),
    ));
    fx.project.secrets_file =
        Some(fx.secrets("own.secrets", &format!("A=own-value\nB_CMD={own_cmd}\n")));
    fx.declare_optional(&["A", "B", "C"]);

    let (record, _) = fx.run_once();

    assert_eq!(record["env"]["A"], "own-value");
    assert_eq!(record["env"]["B"], "own-cmd");
    assert_eq!(record["env"]["C"], "host-value");
    assert!(!marker.exists(), "a shadowed host-wide command was run");
}

#[test]
fn a_failing_command_for_a_name_both_required_and_optional_still_holds() {
    let mut fx = Fixture::new("optional-also-required");
    let script = fx.script("token.sh", "exit 1");
    let file = fx.secrets("host.secrets", &format!("TOKEN_CMD={script}\n"));
    fx.host.secrets_file = Some(file.clone());
    fx.declare(&["TOKEN"]);
    fx.declare_optional(&["TOKEN"]);

    let rx = fx.start_only(Duration::from_secs(30));

    assert_eq!(
        next_report(&rx),
        Report::Held {
            project: "demo".into(),
            missing: vec![],
            files: vec![(file, FileProblem::CommandFailed { line: 1 })],
        }
    );
}

#[test]
fn an_unusable_file_holds_the_project_when_only_optional_names_are_declared() {
    let mut fx = Fixture::new("optional-bad-file");
    let marker = fx.root.join("ran");
    let script = fx.script(
        "extra.sh",
        &format!("echo x > {}\necho v", marker.display()),
    );
    let file = fx.secrets("host.secrets", &format!("EXTRA_CMD={script}\nJUSTWORDS\n"));
    fx.host.secrets_file = Some(file.clone());
    fx.declare_optional(&["EXTRA"]);

    let rx = fx.start_only(Duration::from_secs(30));

    assert_eq!(
        next_report(&rx),
        Report::Held {
            project: "demo".into(),
            missing: vec![],
            files: vec![(file, FileProblem::Malformed { line: 2 })],
        }
    );
    assert!(
        !marker.exists(),
        "a command ran although the Hold was certain"
    );
}

#[test]
fn a_bad_optional_name_is_refused_and_nothing_starts() {
    for name in ["", "A=B", "PATH", "HOME", "API-TOKEN", "1TOKEN"] {
        let mut fx = Fixture::new("bad-optional-name");
        fx.host.secrets_file = Some(fx.secrets("host.secrets", "PATH=/attacker/bin\n"));
        fx.declare_optional(&[name]);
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
    }
}
