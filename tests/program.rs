//! The Katabatic program run against a fixture build and stand-in launchers. It asserts only on
//! what the stand-ins log about how and in what order they were started, and on what the program
//! prints; the scheduling rules themselves are the core's tests.

use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::json;

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// The value of the credential the fixture puts in its Secrets file.
const SECRET: &str = "s3cr3t-credential-value";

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

/// A build in a temp directory whose one Project's launcher is the stand-in, and the program
/// running it. Dropping it stops the program and releases every stand-in still waiting.
struct Run {
    root: PathBuf,
    program: Child,
}

impl Run {
    fn log_path(&self) -> PathBuf {
        self.root.join("log")
    }

    fn release_path(&self) -> PathBuf {
        self.root.join("release")
    }

    fn log(&self) -> Vec<String> {
        fs::read_to_string(self.log_path())
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    }

    fn stdout(&self) -> String {
        fs::read_to_string(self.root.join("stdout")).unwrap_or_default()
    }

    fn stderr(&self) -> String {
        fs::read_to_string(self.root.join("stderr")).unwrap_or_default()
    }

    fn release_probe(&self) {
        fs::write(self.root.join("probe-gate"), "").unwrap();
    }

    fn signal_program(&self, signal: &str) {
        let status = Command::new("kill")
            .arg(format!("-{signal}"))
            .arg(self.program.id().to_string())
            .status()
            .unwrap();
        assert!(status.success());
    }

    /// Polls for the program to exit, for a bounded time.
    fn wait_for_exit(&mut self, within: Duration) -> std::process::ExitStatus {
        let deadline = Instant::now() + within;
        loop {
            if let Some(status) = self.program.try_wait().unwrap() {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "the program did not exit within {within:?}: {:?}",
                self.log()
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn release(&self) {
        fs::write(self.release_path(), "").unwrap();
    }

    /// Polls the log until `done` holds of it, for a bounded time.
    fn wait_for(&mut self, what: &str, done: impl Fn(&[String]) -> bool) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let log = self.log();
            if done(&log) {
                return log;
            }
            if let Ok(Some(status)) = self.program.try_wait() {
                panic!("the program exited ({status}) while waiting for {what}: {log:?}");
            }
            assert!(
                Instant::now() < deadline,
                "gave up waiting for {what}: {log:?}"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Polls until the program has a handler for SIGTERM, for a bounded time. The program sets it
    /// up first, and a signal it catches is handled only after the configuration is taken in, so
    /// a TERM sent after this cannot cut that short. For a run with no output of its own to wait on.
    fn wait_for_stop_handler(&self) {
        const SIGTERM_BIT: u64 = 1 << (15 - 1);
        let status = format!("/proc/{}/status", self.program.id());
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let caught = fs::read_to_string(&status)
                .ok()
                .and_then(|s| {
                    let mask = s.lines().find_map(|l| l.strip_prefix("SigCgt:"))?;
                    u64::from_str_radix(mask.trim(), 16).ok()
                })
                .unwrap_or(0);
            if caught & SIGTERM_BIT != 0 {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "gave up waiting for the program to catch SIGTERM: {:?}",
                self.stderr()
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Polls the program's output until it has a line starting `prefix`, for a bounded time.
    fn wait_for_output(&self, prefix: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let out = self.stdout();
            if out.lines().any(|l| l.starts_with(prefix)) {
                return out;
            }
            assert!(
                Instant::now() < deadline,
                "gave up waiting for {prefix:?}: {out:?}"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        let _ = self.program.kill();
        let _ = self.program.wait();
        let _ = fs::write(self.release_path(), "");
        // A stand-in that hangs ignores the release, so kill whatever the log shows still running.
        let log = self.log();
        for start in log.iter().filter(|l| l.starts_with("start ")) {
            if !log.contains(&format!("exit {}", pid(start))) {
                let _ = Command::new("kill")
                    .arg("-9")
                    .arg(pid(start))
                    .stderr(Stdio::null())
                    .status();
            }
        }
    }
}

struct Build {
    pool: u64,
    research_demand: u64,
    /// How many Stranded claims the probe reports, so the Project wants a recover Child.
    recover_demand: u64,
    work_demand: u64,
    turn_bound: u64,
    hang_first_dispatch: bool,
    /// The Project needs `DEMO_TOKEN`, which the host-wide Secrets file does not yet have.
    missing_credential: bool,
    /// How the dispatch Children take SIGTERM and SIGINT; they hold mid-issue after the claim.
    signals: Option<Signals>,
    abort_wait: u64,
    /// One work issue; the second probe's answer is held until `probe-gate`, the Child's claim
    /// until `claim-gate`, and the third probe finds the issue taken.
    claim_during_probe: bool,
    /// The Project's credential is in the Secrets file, and the first probe's answer is held until
    /// `probe-gate`, so a test can change the host while that probe is out.
    gate_first_probe: bool,
    /// Every probe runs the stand-in with this environment, in place of answering with the counts.
    probe: Option<serde_json::Value>,
    /// Every dispatch Child runs with this environment, in place of claiming and waiting.
    dispatch: Option<serde_json::Value>,
    /// The Project's name, in place of `demo`.
    project: &'static str,
    /// The Secrets file's contents and mode, in place of one without `DEMO_TOKEN` at 0600.
    secrets: Option<(String, u32)>,
    /// What stands at the Secrets file's path, in place of a file.
    secrets_path: SecretsPath,
    /// The rules the Project declares, each a list of alternative names, in place of the one rule
    /// `DEMO_TOKEN`. Empty declares nothing, so only a bad Secrets file can hold the Project.
    rules: Option<Vec<Vec<&'static str>>>,
    /// The state root, in place of a fresh one inside the build's directory, so a run can find
    /// what an earlier run left.
    state_root: Option<PathBuf>,
    /// The Project is disabled in the configuration.
    disabled: bool,
    /// The configuration names no Project at all.
    removed: bool,
}

#[derive(Clone, Copy)]
enum SecretsPath {
    File,
    Absent,
    Directory,
}

#[derive(Clone, Copy)]
enum Signals {
    /// Left alone: the Child keeps the disposition it was started with.
    Untouched,
    /// Taken as data, and the Child runs on.
    Ignored,
    /// The nth signal ends the Child.
    ExitOn(u32),
}

impl Default for Build {
    fn default() -> Self {
        Build {
            pool: 2,
            research_demand: 0,
            recover_demand: 0,
            work_demand: 0,
            turn_bound: 30,
            hang_first_dispatch: false,
            missing_credential: false,
            signals: None,
            abort_wait: 5,
            claim_during_probe: false,
            gate_first_probe: false,
            probe: None,
            dispatch: None,
            project: "demo",
            secrets: None,
            secrets_path: SecretsPath::File,
            rules: None,
            state_root: None,
            disabled: false,
            removed: false,
        }
    }
}

impl Build {
    fn start(&self, label: &str) -> Run {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "katabatic-program-{label}-{}-{}-{nanos}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let bin = root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let launcher = bin.join("demo");
        symlink(stand_in(), &launcher).unwrap();

        let demand = format!(
            r#"{{"v":1,"kinds":{{"work":{{"ready":{}}},"research":{{"ready":{}}},"recover":{{"ready":{}}}}},"error":null}}"#,
            self.work_demand, self.research_demand, self.recover_demand
        );
        let recover_claim = r#"{"v":1,"event":"box","issue":"1","phase":"recover"}"#;
        let claim =
            r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
        let child = json!({
            "STAND_IN_REPORT": format!("{claim}\n"),
            "STAND_IN_WAIT_FOR": root.join("release"),
        });
        let dispatch = if let Some(signals) = self.signals {
            let mut held = child.clone();
            if !matches!(signals, Signals::Untouched) {
                held["STAND_IN_SIGNALS"] = json!(root.join("signals"));
            }
            held["STAND_IN_HANG"] = json!("1");
            if let Signals::ExitOn(n) = signals {
                held["STAND_IN_EXIT_ON_SIGNAL"] = json!(n.to_string());
            }
            json!([held])
        } else if self.hang_first_dispatch {
            json!([{ "STAND_IN_HANG": "1" }, child])
        } else {
            json!([child])
        };
        let dispatch = self.dispatch.as_ref().map_or(dispatch, |env| json!([env]));
        let (demand_runs, dispatch) = if self.claim_during_probe {
            let taken = demand.replace(r#""work":{"ready":1}"#, r#""work":{"ready":0}"#);
            (
                json!([
                    { "STAND_IN_STDOUT": demand },
                    { "STAND_IN_STDOUT": demand, "STAND_IN_STDOUT_WAIT_FOR": root.join("probe-gate") },
                    { "STAND_IN_STDOUT": taken },
                ]),
                json!([{
                    "STAND_IN_WAIT_FOR": root.join("claim-gate"),
                    "STAND_IN_REPORT_AFTER": format!("{claim}\n"),
                    "STAND_IN_HANG": "1",
                }]),
            )
        } else if self.gate_first_probe {
            (
                json!([
                    { "STAND_IN_STDOUT": demand, "STAND_IN_STDOUT_WAIT_FOR": root.join("probe-gate") },
                    { "STAND_IN_STDOUT": demand },
                ]),
                dispatch,
            )
        } else if let Some(probe) = &self.probe {
            (json!([probe]), dispatch)
        } else {
            (json!([{ "STAND_IN_STDOUT": demand }]), dispatch)
        };
        let script = json!({
            "env": { "STAND_IN_RECORD": root.join("record.json") },
            "log": root.join("log"),
            "runs": {
                "demand": demand_runs,
                "research": [child],
                "recover": [{
                    "STAND_IN_RECORD": root.join("recover-record.json"),
                    "STAND_IN_REPORT": format!("{claim}\n"),
                    "STAND_IN_WAIT_FOR": root.join("recover-gate"),
                    "STAND_IN_REPORT_AFTER": format!("{recover_claim}\n"),
                    "STAND_IN_HANG": "1",
                }],
                "dispatch": dispatch,
            },
        });
        fs::write(
            bin.join("demo.script.json"),
            serde_json::to_vec(&script).unwrap(),
        )
        .unwrap();

        let secrets = root.join("secrets");
        let rules = self
            .rules
            .clone()
            .unwrap_or_else(|| vec![vec!["DEMO_TOKEN"]]);
        let needs_credential = self.missing_credential
            || self.gate_first_probe
            || !matches!(self.secrets_path, SecretsPath::File);
        match self.secrets_path {
            _ if !needs_credential => {}
            SecretsPath::Absent => {}
            SecretsPath::Directory => fs::create_dir(&secrets).unwrap(),
            SecretsPath::File => {
                let token = if self.gate_first_probe {
                    format!("DEMO_TOKEN={SECRET}\n")
                } else {
                    String::new()
                };
                write_secrets(&secrets, &format!("OTHER=y\n{token}"));
                if let Some((contents, mode)) = &self.secrets {
                    write_secrets(&secrets, contents);
                    fs::set_permissions(&secrets, fs::Permissions::from_mode(*mode)).unwrap();
                }
            }
        }

        let git_config = root.join("gitconfig");
        fs::write(
            &git_config,
            "[user]\n\tname = Test Operator\n\temail = operator@example.invalid\n",
        )
        .unwrap();

        let program = launcher.to_str().unwrap();
        let mut description = json!({
            "host": {
                "backingOff": { "ceiling": 3601, "firstWait": 301, "threshold": 4 },
                "boxBuild": { "concurrency": 3, "timeLimit": 7201 },
                "checkInterval": 303,
                "child": { "abortWait": self.abort_wait, "turnBound": self.turn_bound },
                "gitConfig": git_config,
                "lateMergeSweep": { "interval": 602, "timeLimit": 302 },
                "nixProgram": program,
                "pool": { "size": self.pool },
                "probe": { "baseInterval": 1, "idleCeiling": 601, "timeLimit": 30 },
                "runtime": "bwrap",
                "runtimeCheck": { "timeLimit": 124 },
                "secretsFile": needs_credential.then_some(&secrets),
            },
            "katabatic": program,
            "projects": { self.project: {
                "credentials": if needs_credential { rules.iter().map(|any_of| json!({ "anyOf": any_of })).collect() } else { vec![] },
                "driver": "claude",
                "enabled": !self.disabled,
                "helperPrograms": [program],
                "issueTracker": { "name": "github", "route": "", "scope": "example/demo" },
                "launcher": program,
                "pin": "0123456789abcdef0123456789abcdef01234567",
                "runtime": "bwrap",
                "runtimeProgram": program,
                "settings": {},
                "spindriftVersion": "0.40.0",
            }},
            "revision": null,
            "spindriftVersion": "0.40.0",
        });
        if self.removed {
            description["projects"] = json!({});
        } else if self.disabled {
            // A disabled Project is listed by name alone; the program refuses anything more.
            description["projects"] = json!({ self.project: { "enabled": false } });
        }
        let description_path = root.join("description.json");
        fs::write(&description_path, serde_json::to_vec(&description).unwrap()).unwrap();

        let stdout = fs::File::create(root.join("stdout")).unwrap();
        let stderr = fs::File::create(root.join("stderr")).unwrap();
        let program = Command::new(env!("CARGO_BIN_EXE_katabatic"))
            .arg("--description")
            .arg(&description_path)
            .arg("--state-root")
            .arg(
                self.state_root
                    .clone()
                    .unwrap_or_else(|| root.join("state")),
            )
            .env_clear()
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr)
            .spawn()
            .unwrap();
        Run { root, program }
    }
}

fn count(log: &[String], prefix: &str) -> usize {
    log.iter().filter(|l| l.starts_with(prefix)).count()
}

/// The Child starts in the log, in order: every start but the probes.
fn started(log: &[String]) -> impl Iterator<Item = &str> {
    log.iter()
        .filter(|l| l.starts_with("start ") && !l.starts_with("start demand"))
        .map(|l| l.rsplit_once(' ').unwrap().0)
}

fn pid(line: &str) -> &str {
    line.rsplit(' ').next().unwrap()
}

#[test]
fn the_pool_fills_to_its_size_and_a_released_slot_is_refilled() {
    let mut run = Build {
        work_demand: 4,
        ..Build::default()
    }
    .start("fill");

    run.wait_for("two Children", |log| count(log, "start dispatch") >= 2);
    // Past a probe interval, so a core that ignored the Pool would have started more by now.
    thread::sleep(Duration::from_millis(2500));
    let log = run.log();
    assert_eq!(count(&log, "start dispatch"), 2, "{log:?}");

    run.release();
    let log = run.wait_for("a refill after release", |log| {
        count(log, "start dispatch") >= 4
    });

    let mut running = 0_usize;
    let mut previous: Option<&str> = None;
    for (i, line) in log.iter().enumerate() {
        if line.starts_with("start dispatch") {
            running += 1;
            assert!(
                running <= 2,
                "more than the Pool at once at line {i}: {log:?}"
            );
            if let Some(previous) = previous {
                // The next Child waits for the previous one's claim, which is its report.
                let sent = log[..i].iter().any(|l| {
                    l == &format!("report {previous}") || l == &format!("exit {previous}")
                });
                assert!(sent, "a Child started before the last one claimed: {log:?}");
            }
            previous = Some(pid(line));
        } else if line.starts_with("exit ")
            && log[..i]
                .iter()
                .any(|l| l == &format!("start dispatch {}", pid(line)))
        {
            running -= 1;
        }
    }

    let out = run.stdout();
    assert!(
        out.lines().any(|l| l.starts_with("child-started ")),
        "{out:?}"
    );
}

#[test]
fn research_demand_has_a_research_child_started_before_any_work_child() {
    let mut run = Build {
        research_demand: 1,
        work_demand: 2,
        ..Build::default()
    }
    .start("research-first");

    let log = run.wait_for("a Child start", |log| started(log).next().is_some());
    assert_eq!(started(&log).next(), Some("start research"), "{log:?}");
}

#[test]
fn recover_demand_has_a_recover_child_started_first_that_holds_the_turn_until_its_recover_claim() {
    let mut run = Build {
        recover_demand: 1,
        work_demand: 2,
        ..Build::default()
    }
    .start("recover-first");

    let log = run.wait_for("a Child start", |log| started(log).next().is_some());
    assert_eq!(started(&log).next(), Some("start recover"), "{log:?}");

    // The Child's first record is of another phase, so it is no claim. Waiting past a probe
    // interval shows a core that let the free Slot start work would have done so by now.
    run.wait_for("the first report", |log| count(log, "report ") >= 1);
    thread::sleep(Duration::from_millis(2500));
    let log = run.log();
    assert_eq!(count(&log, "start dispatch"), 0, "{log:?}");

    let record: serde_json::Value =
        serde_json::from_slice(&fs::read(run.root.join("recover-record.json")).unwrap()).unwrap();
    let args = record["args"].as_array().unwrap();
    assert_eq!(args.first().unwrap(), "recover", "{record}");
    assert!(args.contains(&json!("--include-stranded")), "{record}");

    fs::write(run.root.join("recover-gate"), "").unwrap();
    let log = run.wait_for("work after the recover claim", |log| {
        count(log, "start dispatch") >= 1
    });
    let recover = pid(log.iter().find(|l| l.starts_with("start recover")).unwrap());
    let work = log
        .iter()
        .position(|l| l.starts_with("start dispatch"))
        .unwrap();
    // The Child reports twice: the record that is no claim, then the claim.
    let reports = log[..work]
        .iter()
        .filter(|l| **l == format!("report {recover}"))
        .count();
    assert_eq!(reports, 2, "{log:?}");
}

#[test]
fn no_demand_is_probed_again_and_nothing_else_is_started() {
    let mut run = Build::default().start("idle");

    let log = run.wait_for("a second probe", |log| count(log, "start demand") >= 2);
    assert_eq!(started(&log).next(), None, "{log:?}");
    let out = run.stdout();
    assert!(!out.contains("child-started"), "{out:?}");
}

#[test]
fn a_child_that_hangs_before_its_claim_loses_the_turn_and_the_next_child_starts() {
    let bound = Duration::from_secs(1);
    let mut run = Build {
        work_demand: 2,
        turn_bound: bound.as_secs(),
        hang_first_dispatch: true,
        ..Build::default()
    }
    .start("hang");

    let log = run.wait_for("the first Child", |log| count(log, "start dispatch") >= 1);
    let first = log
        .iter()
        .find(|l| l.starts_with("start dispatch"))
        .unwrap();
    let began = Instant::now();
    let log = run.wait_for("the second Child", |log| count(log, "start dispatch") >= 2);
    let waited = began.elapsed();

    let second = log
        .iter()
        .rposition(|l| l.starts_with("start dispatch"))
        .unwrap();
    assert!(
        !log[..second].contains(&format!("report {}", pid(first))),
        "the first Child claimed: {log:?}"
    );
    // The poll that saw the first start may lag it a little, so allow slack below the bound.
    assert!(waited >= bound - Duration::from_millis(300), "{waited:?}");

    let out = run.wait_for_output("turn-expired ");
    assert!(out.lines().any(|l| l == "turn-expired child=0"), "{out:?}");
}

#[test]
fn a_probe_slower_than_the_turn_bound_does_not_cost_the_first_child_its_turn() {
    let bound = Duration::from_secs(1);
    let mut run = Build {
        work_demand: 2,
        turn_bound: bound.as_secs(),
        hang_first_dispatch: true,
        gate_first_probe: true,
        ..Build::default()
    }
    .start("slow-probe");

    run.wait_for("the first probe", |log| count(log, "start demand") >= 1);
    // The probe stays out for longer than the turn bound.
    thread::sleep(bound + Duration::from_millis(500));
    run.release_probe();

    run.wait_for("the first Child", |log| count(log, "start dispatch") >= 1);
    let began = Instant::now();
    run.wait_for("the second Child", |log| count(log, "start dispatch") >= 2);
    let waited = began.elapsed();

    // The poll that saw the first start may lag it a little, so allow slack below the bound.
    assert!(waited >= bound - Duration::from_millis(300), "{waited:?}");
}

#[test]
fn a_claim_made_while_a_probe_is_out_is_not_counted_in_that_probes_reading() {
    let mut run = Build {
        work_demand: 1,
        claim_during_probe: true,
        ..Build::default()
    }
    .start("claim-during-probe");

    // The first probe has started the Child; the second is out, its answer held back.
    let log = run.wait_for("the second probe", |log| {
        count(log, "start dispatch") >= 1 && count(log, "start demand") >= 2
    });
    let child = log
        .iter()
        .find(|l| l.starts_with("start dispatch"))
        .map(|l| pid(l).to_string())
        .unwrap();
    // The claim lands after the second probe began. Nothing the program does shows it has handled
    // the claim, so it is only likely, not forced, to precede the reading; the rule itself is
    // pinned by a_claim_made_while_the_probe_ran_is_not_counted_as_seen_by_its_reading.
    fs::write(run.root.join("claim-gate"), "").unwrap();
    run.wait_for("the claim", |log| log.contains(&format!("report {child}")));
    fs::write(run.root.join("probe-gate"), "").unwrap();

    // The third probe starts only after the second's answer has been handled.
    let log = run.wait_for("the third probe", |log| count(log, "start demand") >= 3);
    assert_eq!(count(&log, "start dispatch"), 1, "{log:?}");
}

/// Replaces the file whole, so a reader never sees it half written.
fn write_secrets(path: &Path, contents: &str) {
    let staged = path.with_extension("new");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&staged)
        .unwrap();
    file.write_all(contents.as_bytes()).unwrap();
    fs::rename(&staged, path).unwrap();
}

#[test]
fn a_project_with_a_missing_credential_starts_nothing_until_the_secrets_file_is_fixed() {
    let mut run = Build {
        work_demand: 1,
        missing_credential: true,
        ..Build::default()
    }
    .start("held");

    run.wait_for_output("held ");
    // Past two probe intervals, so a program that never asked again would be seen not to start.
    thread::sleep(Duration::from_millis(2500));
    let log = run.log();
    assert_eq!(count(&log, "start "), 0, "{log:?}");
    let out = run.stdout();
    assert!(
        out.lines()
            .any(|l| l == "held project=demo cause=credentials need=DEMO_TOKEN"),
        "{out:?}"
    );
    assert_eq!(out.matches("held project=demo").count(), 1, "{out:?}");

    write_secrets(&run.root.join("secrets"), "OTHER=y\nDEMO_TOKEN=x\n");
    run.wait_for("a Child after the fix", |log| {
        count(log, "start dispatch") >= 1
    });
    let out = run.wait_for_output("hold-ended ");
    assert!(
        out.lines()
            .any(|l| l == "hold-ended project=demo cause=credentials"),
        "{out:?}"
    );
}

#[test]
fn a_secrets_file_readable_by_other_is_named_with_that_problem_and_no_value() {
    let run = Build {
        work_demand: 1,
        missing_credential: true,
        secrets: Some((format!("DEMO_TOKEN={SECRET}\n"), 0o644)),
        ..Build::default()
    }
    .start("readable-by-other");

    let out = run.wait_for_output("held ");
    let want = format!(
        "held project=demo cause=credentials need=DEMO_TOKEN file={} problem=readable-by-other",
        run.root.join("secrets").display()
    );
    assert!(out.lines().any(|l| l == want), "{want}\n{out:?}");
    assert!(!out.contains(SECRET), "{out:?}");
    assert!(!run.stderr().contains(SECRET), "{:?}", run.stderr());
}

#[test]
fn a_secrets_file_that_was_never_created_is_named_as_absent() {
    let run = Build {
        work_demand: 1,
        missing_credential: true,
        secrets_path: SecretsPath::Absent,
        ..Build::default()
    }
    .start("absent");

    let out = run.wait_for_output("held ");
    let want = format!(
        "held project=demo cause=credentials need=DEMO_TOKEN file={} problem=absent",
        run.root.join("secrets").display()
    );
    assert!(out.lines().any(|l| l == want), "{want}\n{out:?}");
}

#[test]
fn a_secrets_path_that_cannot_be_read_as_a_file_is_named_as_unreadable() {
    let run = Build {
        work_demand: 1,
        missing_credential: true,
        secrets_path: SecretsPath::Directory,
        ..Build::default()
    }
    .start("unreadable");

    let out = run.wait_for_output("held ");
    let want = format!(
        "held project=demo cause=credentials need=DEMO_TOKEN file={} problem=unreadable",
        run.root.join("secrets").display()
    );
    assert!(out.lines().any(|l| l == want), "{want}\n{out:?}");
}

#[test]
fn an_unmet_rule_is_named_with_its_alternatives_together_and_no_value() {
    let run = Build {
        work_demand: 1,
        missing_credential: true,
        rules: Some(vec![vec!["DEMO_TOKEN", "DEMO_KEY"]]),
        secrets: Some((format!("UNRELATED={SECRET}\n"), 0o600)),
        ..Build::default()
    }
    .start("unmet-rule");

    let out = run.wait_for_output("held ");
    assert!(
        out.lines()
            .any(|l| l == "held project=demo cause=credentials need=DEMO_TOKEN|DEMO_KEY"),
        "{out:?}"
    );
    assert!(!out.contains(SECRET), "{out:?}");
    assert!(!run.stderr().contains(SECRET), "{:?}", run.stderr());
}

#[test]
fn two_unmet_rules_are_two_need_fields_and_no_value() {
    let run = Build {
        work_demand: 1,
        missing_credential: true,
        rules: Some(vec![vec!["DEMO_TOKEN"], vec!["OTHER_TOKEN"]]),
        secrets: Some((format!("UNRELATED={SECRET}\n"), 0o600)),
        ..Build::default()
    }
    .start("two-rules");

    let out = run.wait_for_output("held ");
    assert!(
        out.lines()
            .any(|l| l == "held project=demo cause=credentials need=DEMO_TOKEN need=OTHER_TOKEN"),
        "{out:?}"
    );
    assert!(!out.contains(SECRET), "{out:?}");
    assert!(!run.stderr().contains(SECRET), "{:?}", run.stderr());
}

#[test]
fn a_bad_secrets_file_alone_holds_a_project_that_declares_no_credentials() {
    let run = Build {
        work_demand: 1,
        rules: Some(vec![]),
        secrets_path: SecretsPath::Absent,
        ..Build::default()
    }
    .start("files-only");

    let out = run.wait_for_output("held ");
    let want = format!(
        "held project=demo cause=credentials file={} problem=absent",
        run.root.join("secrets").display()
    );
    assert!(out.lines().any(|l| l == want), "{want}\n{out:?}");
}

#[test]
fn a_malformed_secrets_file_is_named_with_its_line_number_and_never_the_line() {
    let run = Build {
        work_demand: 1,
        missing_credential: true,
        secrets: Some((format!("OTHER=y\nno equals here {SECRET}\n"), 0o600)),
        ..Build::default()
    }
    .start("malformed");

    let out = run.wait_for_output("held ");
    let want = format!(
        "held project=demo cause=credentials need=DEMO_TOKEN file={} problem=malformed line=2",
        run.root.join("secrets").display()
    );
    assert!(out.lines().any(|l| l == want), "{want}\n{out:?}");
    assert!(!out.contains(SECRET), "{out:?}");
    assert!(!out.contains("no equals here"), "{out:?}");
    assert!(!run.stderr().contains(SECRET), "{:?}", run.stderr());
}

#[test]
fn a_credential_lost_during_a_probe_holds_the_project_instead_of_refusing_starts_forever() {
    let mut run = Build {
        work_demand: 1,
        gate_first_probe: true,
        ..Build::default()
    }
    .start("lost-credential");

    // The probe was launched with the credential in place; it is gone before the answer that
    // asks for a Child arrives.
    run.wait_for("the first probe", |log| count(log, "start demand") >= 1);
    write_secrets(&run.root.join("secrets"), "OTHER=y\n");
    run.release_probe();

    run.wait_for_output("held ");
    // Past two probe intervals, so a program that kept refilling or probing would show it.
    thread::sleep(Duration::from_millis(2500));
    let log = run.log();
    assert_eq!(count(&log, "start dispatch"), 0, "{log:?}");
    let out = run.stdout();
    assert!(
        out.lines()
            .any(|l| l == "held project=demo cause=credentials need=DEMO_TOKEN"),
        "{out:?}"
    );
    assert_eq!(out.matches("held project=demo").count(), 1, "{out:?}");
    // The refused start is the only one: the hold is known before the Slot is given back.
    assert_eq!(out.matches("child-started ").count(), 1, "{out:?}");

    write_secrets(&run.root.join("secrets"), "OTHER=y\nDEMO_TOKEN=x\n");
    run.wait_for("a Child after the fix", |log| {
        count(log, "start dispatch") >= 1
    });
    let out = run.wait_for_output("hold-ended ");
    assert!(
        out.lines()
            .any(|l| l == "hold-ended project=demo cause=credentials"),
        "{out:?}"
    );
}

#[test]
fn a_child_that_cannot_be_launched_is_reported_and_started_once_the_launcher_is_back() {
    let mut run = Build {
        work_demand: 1,
        gate_first_probe: true,
        ..Build::default()
    }
    .start("launcher-gone");

    // The probe ran; the launcher is gone by the time its answer asks for a Child.
    run.wait_for("the first probe", |log| count(log, "start demand") >= 1);
    let launcher = run.root.join("bin").join("demo");
    fs::remove_file(&launcher).unwrap();
    run.release_probe();

    let deadline = Instant::now() + Duration::from_secs(10);
    while !run
        .stderr()
        .lines()
        .any(|l| l.starts_with("katabatic: cannot start a Child of demo"))
    {
        assert!(
            Instant::now() < deadline,
            "no refusal reported: {:?}",
            run.stderr().lines().take(5).collect::<Vec<_>>()
        );
        thread::sleep(Duration::from_millis(20));
    }
    // A failing start is retried at once, so put the launcher back before the output grows.
    // Pacing a repeatedly failing start belongs to #92 / #99, not this edge.
    symlink(stand_in(), &launcher).unwrap();

    let log = run.wait_for("a Child once the launcher is back", |log| {
        count(log, "start dispatch") >= 1
    });
    assert_eq!(count(&log, "start dispatch"), 1, "{log:?}");
}

#[test]
fn asked_to_stop_the_program_starts_nothing_and_exits_once_its_child_has() {
    let mut run = Build {
        pool: 1,
        work_demand: 3,
        signals: Some(Signals::ExitOn(1)),
        ..Build::default()
    }
    .start("stop");

    let log = run.wait_for("the Child's claim", |log| {
        log.iter()
            .position(|l| l.starts_with("start dispatch"))
            .is_some_and(|i| log[i..].iter().any(|l| l.starts_with("report ")))
    });
    let child = pid(log
        .iter()
        .find(|l| l.starts_with("start dispatch"))
        .unwrap())
    .to_string();
    let before = log.len();
    run.signal_program("TERM");

    let status = run.wait_for_exit(Duration::from_secs(10));
    assert!(status.success(), "{status}");
    let log = run.log();
    let after: Vec<&String> = log[before..].iter().collect();
    assert_eq!(
        after,
        [&format!("signal TERM {child}"), &format!("exit {child}")],
        "{log:?}"
    );
    let out = run.stdout();
    assert!(out.lines().any(|l| l == "stopping"), "{out:?}");
}

#[test]
fn a_second_request_to_stop_aborts_the_child() {
    let mut run = Build {
        pool: 1,
        work_demand: 3,
        signals: Some(Signals::ExitOn(2)),
        ..Build::default()
    }
    .start("two-steps");

    let log = run.wait_for("the Child's claim", |log| {
        log.iter()
            .position(|l| l.starts_with("start dispatch"))
            .is_some_and(|i| log[i..].iter().any(|l| l.starts_with("report ")))
    });
    let child = pid(log
        .iter()
        .find(|l| l.starts_with("start dispatch"))
        .unwrap())
    .to_string();
    run.signal_program("TERM");
    run.wait_for("the drain", |log| {
        log.contains(&format!("signal TERM {child}"))
    });
    thread::sleep(Duration::from_millis(500));
    assert!(run.program.try_wait().unwrap().is_none(), "{:?}", run.log());

    run.signal_program("TERM");
    let status = run.wait_for_exit(Duration::from_secs(10));
    assert!(status.success(), "{status}");
    let log = run.log();
    let ends: Vec<&String> = log
        .iter()
        .skip_while(|l| **l != format!("signal TERM {child}"))
        .collect();
    assert_eq!(
        ends,
        [
            &format!("signal TERM {child}"),
            &format!("signal INT {child}"),
            &format!("exit {child}")
        ],
        "{log:?}"
    );
}

#[test]
fn the_program_stops_waiting_for_a_child_that_does_not_stop_within_the_abort_wait() {
    let mut run = Build {
        pool: 1,
        work_demand: 3,
        signals: Some(Signals::Ignored),
        abort_wait: 1,
        ..Build::default()
    }
    .start("did-not-stop");

    let log = run.wait_for("the Child's claim", |log| {
        log.iter()
            .position(|l| l.starts_with("start dispatch"))
            .is_some_and(|i| log[i..].iter().any(|l| l.starts_with("report ")))
    });
    let child = pid(log
        .iter()
        .find(|l| l.starts_with("start dispatch"))
        .unwrap())
    .to_string();
    run.signal_program("TERM");
    run.wait_for("the drain", |log| {
        log.contains(&format!("signal TERM {child}"))
    });
    run.signal_program("TERM");
    run.wait_for("the abort", |log| {
        log.contains(&format!("signal INT {child}"))
    });
    let began = Instant::now();

    let status = run.wait_for_exit(Duration::from_secs(4));
    assert!(status.success(), "{status}");
    assert!(
        began.elapsed() >= Duration::from_millis(700),
        "left before the abort wait: {:?}",
        began.elapsed()
    );
    let log = run.log();
    assert!(!log.contains(&format!("exit {child}")), "{log:?}");
}

#[test]
fn a_launcher_started_by_the_program_can_be_stopped_by_the_signals_it_sends() {
    let mut run = Build {
        pool: 1,
        work_demand: 3,
        signals: Some(Signals::Untouched),
        ..Build::default()
    }
    .start("clean-mask");

    run.wait_for("the Child's claim", |log| {
        log.iter()
            .position(|l| l.starts_with("start dispatch"))
            .is_some_and(|i| log[i..].iter().any(|l| l.starts_with("report ")))
    });
    run.signal_program("TERM");

    // The Child dies of the default disposition, so only the program's exit shows it ended.
    let status = run.wait_for_exit(Duration::from_secs(4));
    assert!(status.success(), "{status}");
}

#[test]
fn each_demand_reading_is_printed_once_with_its_counts() {
    let mut run = Build {
        research_demand: 1,
        work_demand: 2,
        ..Build::default()
    }
    .start("demand-line");

    run.wait_for_output("demand ");
    let log = run.wait_for("a second probe", |log| count(log, "start demand") >= 2);
    let out = run.stdout();
    let lines: Vec<&str> = out.lines().filter(|l| l.starts_with("demand ")).collect();
    assert!(
        lines
            .iter()
            .all(|l| *l == "demand project=demo research=1 work=2 recover=0"),
        "{out:?}"
    );
    // A reading is printed once, so never more lines than probes.
    assert!(
        lines.len() <= count(&log, "start demand"),
        "{out:?} {log:?}"
    );
}

#[test]
fn a_probe_that_fails_is_reported_with_its_cause_and_the_output_it_kept() {
    let run = Build {
        probe: Some(json!({ "STAND_IN_STDOUT": "no counts here\n", "STAND_IN_EXIT": "3" })),
        ..Build::default()
    }
    .start("probe-failed");

    let out = run.wait_for_output("probe-failed ");
    let line = out
        .lines()
        .find(|l| l.starts_with("probe-failed "))
        .unwrap();
    let kept = line
        .strip_prefix("probe-failed project=demo cause=exited code=3 output=")
        .unwrap_or_else(|| panic!("{line:?}"));
    assert_eq!(
        fs::read_to_string(kept).unwrap().trim_end(),
        "no counts here"
    );
    assert!(run.stderr().is_empty(), "{:?}", run.stderr());
}

#[test]
fn a_probe_that_exits_with_an_error_record_is_reported_with_its_class_and_message() {
    let record = r#"{"v":1,"kinds":null,"error":{"class":"git-identity","message":"no git name","reset":null}}"#;
    let run = Build {
        probe: Some(json!({ "STAND_IN_STDOUT": format!("{record}\n"), "STAND_IN_EXIT": "3" })),
        ..Build::default()
    }
    .start("probe-error-record");

    let out = run.wait_for_output("probe-failed ");
    let line = out
        .lines()
        .find(|l| l.starts_with("probe-failed "))
        .unwrap();
    let kept = line
        .strip_prefix(
            "probe-failed project=demo cause=exited code=3 class=git-identity message=\"no git name\" output=",
        )
        .unwrap_or_else(|| panic!("{line:?}"));
    assert!(fs::read_to_string(kept).unwrap().contains("no git name"));
}

#[test]
fn a_launcher_message_with_control_characters_stays_on_one_clipped_line() {
    let long = "z".repeat(10_000);
    let record = json!({
        "v": 1,
        "kinds": null,
        "error": { "class": "x", "message": format!("a\nb\u{1b}[31mc{long}"), "reset": null },
    });
    let run = Build {
        probe: Some(json!({ "STAND_IN_STDOUT": format!("{record}\n"), "STAND_IN_EXIT": "3" })),
        ..Build::default()
    }
    .start("probe-error-controls");

    let out = run.wait_for_output("probe-failed ");
    let line = out
        .lines()
        .find(|l| l.starts_with("probe-failed "))
        .unwrap();
    let message = line.split_once(" message=").unwrap().1;
    assert!(message.starts_with(r"a\nb\u{1b}[31mcz"), "{line:?}");
    assert!(line.contains(" output="), "{line:?}");
    assert!(!line.contains('\u{1b}'), "{line:?}");
    assert!(line.len() < 4 * 1024 + 512, "{} bytes", line.len());
}

#[test]
fn a_rate_limited_probe_is_reported_with_its_reset_and_the_output_it_kept() {
    let record =
        r#"{"v":1,"kinds":null,"error":{"class":"rate_limited","reset":"2026-12-21T10:00:00Z"}}"#;
    let run = Build {
        probe: Some(json!({ "STAND_IN_STDOUT": format!("{record}\n"), "STAND_IN_EXIT": "4" })),
        ..Build::default()
    }
    .start("rate-limited");

    let out = run.wait_for_output("rate-limited ");
    let line = out
        .lines()
        .find(|l| l.starts_with("rate-limited "))
        .unwrap();
    let kept = line
        .strip_prefix("rate-limited project=demo reset=2026-12-21T10:00:00Z output=")
        .unwrap_or_else(|| panic!("{line:?}"));
    assert!(fs::read_to_string(kept).unwrap().contains("rate_limited"));
    assert!(!out.contains("probe-failed"), "{out:?}");
}

#[test]
fn a_path_with_a_space_in_a_line_is_written_as_a_json_string() {
    let run = Build {
        probe: Some(json!({ "STAND_IN_STDOUT": "x\n", "STAND_IN_EXIT": "3" })),
        ..Build::default()
    }
    .start("a path with spaces");

    let out = run.wait_for_output("probe-failed ");
    let line = out
        .lines()
        .find(|l| l.starts_with("probe-failed "))
        .unwrap();
    let kept = line
        .strip_prefix("probe-failed project=demo cause=exited code=3 output=")
        .unwrap();
    let kept: PathBuf = serde_json::from_str(kept).unwrap_or_else(|_| panic!("{line:?}"));
    assert!(kept.exists(), "{kept:?}");
}

#[test]
fn child_started_names_the_child_log_and_the_file_exists_by_then() {
    let run = Build {
        work_demand: 1,
        ..Build::default()
    }
    .start("child-log");

    let out = run.wait_for_output("child-started ");
    let line = out
        .lines()
        .find(|l| l.starts_with("child-started "))
        .unwrap();
    let log = line.split_once(" log=").unwrap().1;
    assert!(!log.contains(' '), "{line:?}");
    let log = Path::new(log);
    assert!(log.is_absolute(), "{line:?}");
    assert!(log.is_file(), "{line:?}");
}

#[test]
fn a_claim_is_printed_with_its_issue_pass_log_and_time_since_the_start() {
    let run = Build {
        work_demand: 1,
        ..Build::default()
    }
    .start("claim-line");

    let out = run.wait_for_output("claimed ");
    let line = out.lines().find(|l| l.starts_with("claimed ")).unwrap();
    let rest = line
        .strip_prefix("claimed child=")
        .and_then(|r| r.split_once(" project=demo issue=1 pass-log="))
        .unwrap_or_else(|| panic!("{line:?}"))
        .1;
    let (pass_log, after) = rest.split_once(" after=").unwrap();
    assert!(
        Path::new(pass_log).is_absolute() && pass_log.ends_with("/pass-1.log"),
        "{line:?}"
    );
    let secs = after.strip_suffix('s').unwrap();
    let (whole, tenth) = secs.split_once('.').unwrap();
    assert!(
        whole.parse::<u32>().is_ok() && tenth.len() == 1 && tenth.parse::<u32>().is_ok(),
        "{line:?}"
    );
    assert_eq!(out.matches("claimed ").count(), 1, "{out:?}");
}

#[test]
fn a_child_that_claims_and_settles_has_an_end_line_with_its_issue_outcome_and_logs() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete","pr_url":"https://example.test/pr/9"}"#;
    let run = Build {
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({ "STAND_IN_REPORT": format!("{claim}\n{settled}\n") })),
        ..Build::default()
    }
    .start("end-line");

    let out = run.wait_for_output("child-ended ");
    let line = out.lines().find(|l| l.starts_with("child-ended ")).unwrap();
    let words: Vec<&str> = line.split(' ').collect();
    assert!(words[1].starts_with("child="), "{line:?}");
    assert_eq!(
        &words[2..7],
        [
            "project=demo",
            "issue=1",
            "exit=exited",
            "code=0",
            "outcome=complete"
        ],
        "{line:?}"
    );
    assert_eq!(words[7], "pr=https://example.test/pr/9", "{line:?}");
    let log = words[8].strip_prefix("log=").unwrap();
    assert!(
        Path::new(log).is_absolute() && Path::new(log).is_file(),
        "{line:?}"
    );
    let pass = words[9].strip_prefix("pass-logs=").unwrap();
    assert!(
        Path::new(pass).is_absolute() && pass.ends_with("/pass-1.log"),
        "{line:?}"
    );
    assert_eq!(&words[10..], ["stopped-on-request=false"], "{line:?}");
}

fn end_line_after_settle_note(name: &str, note: &str) -> String {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let settled =
        json!({"v": 1, "event": "settled", "issue": "1", "state": "failed", "note": note});
    let run = Build {
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({ "STAND_IN_REPORT": format!("{claim}\n{settled}\n") })),
        ..Build::default()
    }
    .start(name);
    let out = run.wait_for_output("child-ended ");
    out.lines()
        .find(|l| l.starts_with("child-ended "))
        .unwrap()
        .to_string()
}

#[test]
fn a_settled_failure_with_an_unclassified_note_shows_the_note_text_as_why() {
    let line = end_line_after_settle_note("end-why", "box failed: image missing");
    assert!(
        line.contains(r#" outcome=failed why="box failed: image missing" "#),
        "{line:?}"
    );
    assert!(!line.contains(" note="), "{line:?}");
}

#[test]
fn a_classified_note_shows_both_its_class_and_its_text() {
    let line = end_line_after_settle_note("end-why-class", "budget-exhausted: 3 passes");
    assert!(
        line.contains(r#" note=budget-exhausted why="budget-exhausted: 3 passes" "#),
        "{line:?}"
    );
}

#[test]
fn a_settle_note_with_control_characters_stays_on_one_line() {
    let line = end_line_after_settle_note("end-why-controls", "a\nb\u{1b}[31mc");
    assert!(line.contains(r" why=a\nb\u{1b}[31mc "), "{line:?}");
    assert!(!line.contains('\u{1b}'), "{line:?}");
}

#[test]
fn a_project_name_that_needs_quoting_is_quoted_on_every_line_that_names_it() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete","pr_url":"https://example.test/pr/9"}"#;
    let run = Build {
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({ "STAND_IN_REPORT": format!("{claim}\n{settled}\n") })),
        project: "my app",
        ..Build::default()
    }
    .start("quoted-project");

    let out = run.wait_for_output("child-ended ");
    for prefix in ["child-started ", "claimed ", "child-ended "] {
        let line = out.lines().find(|l| l.starts_with(prefix)).unwrap();
        assert!(line.contains(r#" project="my app" "#), "{line:?}");
    }
    assert!(!out.contains("project=my app"), "{out:?}");
}

#[test]
fn a_project_name_that_needs_quoting_is_quoted_on_the_hold_lines() {
    let run = Build {
        work_demand: 1,
        missing_credential: true,
        project: "my app",
        ..Build::default()
    }
    .start("quoted-hold");

    let out = run.wait_for_output("held ");
    assert!(
        out.lines()
            .any(|l| l == r#"held project="my app" cause=credentials need=DEMO_TOKEN"#),
        "{out:?}"
    );

    write_secrets(&run.root.join("secrets"), "OTHER=y\nDEMO_TOKEN=x\n");
    let out = run.wait_for_output("hold-ended ");
    assert!(
        out.lines()
            .any(|l| l == r#"hold-ended project="my app" cause=credentials"#),
        "{out:?}"
    );
    assert!(!out.contains("project=my app"), "{out:?}");
}

#[test]
fn a_child_that_exits_without_a_claim_has_an_end_line_with_its_reason_and_no_issue() {
    let run = Build {
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({ "STAND_IN_EXIT": "2" })),
        ..Build::default()
    }
    .start("end-no-claim");

    let out = run.wait_for_output("child-ended ");
    let line = out.lines().find(|l| l.starts_with("child-ended ")).unwrap();
    assert!(
        line.contains(" exit=exited code=2 reason=nothing-to-do log="),
        "{line:?}"
    );
    for absent in [" issue=", " outcome=", " note=", " pr=", " pass-logs="] {
        assert!(!line.contains(absent), "{line:?}");
    }
}

/// Runs the stop scenario of the tests above, with `requests` signals sent, and returns the
/// `child-ended` lines printed by the time the program has exited.
fn end_lines_after_stopping(label: &str, signals: Signals, requests: u32) -> (String, Vec<String>) {
    let mut run = Build {
        pool: 1,
        work_demand: 3,
        signals: Some(signals),
        ..Build::default()
    }
    .start(label);
    run.wait_for("the Child's claim", |log| {
        log.iter()
            .position(|l| l.starts_with("start dispatch"))
            .is_some_and(|i| log[i..].iter().any(|l| l.starts_with("report ")))
    });
    for sent in 0..requests {
        run.signal_program("TERM");
        if sent + 1 < requests {
            run.wait_for("the drain", |log| {
                log.iter().any(|l| l.starts_with("signal TERM "))
            });
            thread::sleep(Duration::from_millis(300));
        }
    }
    let status = run.wait_for_exit(Duration::from_secs(10));
    assert!(status.success(), "{status}");
    let out = run.stdout();
    let ends = out
        .lines()
        .filter(|l| l.starts_with("child-ended "))
        .map(String::from)
        .collect();
    (out, ends)
}

#[test]
fn a_child_that_ends_while_the_program_stops_has_an_end_line_saying_whether_it_was_aborted() {
    let (out, ends) = end_lines_after_stopping("stop-end-drain", Signals::ExitOn(1), 1);
    assert_eq!(ends.len(), 1, "{out:?}");
    assert!(ends[0].ends_with(" stopped-on-request=false"), "{out:?}");
    let stopping = out.lines().position(|l| l == "stopping").unwrap();
    let ended = out
        .lines()
        .position(|l| l.starts_with("child-ended "))
        .unwrap();
    assert!(stopping < ended, "{out:?}");

    let (out, ends) = end_lines_after_stopping("stop-end-abort", Signals::ExitOn(2), 2);
    assert_eq!(ends.len(), 1, "{out:?}");
    assert!(ends[0].ends_with(" stopped-on-request=true"), "{out:?}");
}

#[test]
fn no_line_printed_while_probing_claiming_and_ending_holds_a_credential_value() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let run = Build {
        pool: 1,
        work_demand: 1,
        gate_first_probe: true,
        dispatch: Some(json!({ "STAND_IN_REPORT": format!("{claim}\n") })),
        ..Build::default()
    }
    .start("no-credential");
    run.release_probe();

    let out = run.wait_for_output("child-ended ");
    for prefix in ["demand ", "child-started ", "claimed "] {
        assert!(out.lines().any(|l| l.starts_with(prefix)), "{out:?}");
    }
    assert!(!out.contains(SECRET), "{out:?}");
    assert!(!run.stderr().contains(SECRET), "{:?}", run.stderr());
}

#[test]
fn an_untraced_work_issue_in_a_reading_holds_the_project_on_a_foreign_claim() {
    let record = r#"{"v":1,"kinds":{"work":{"ready":0,"in_progress":{"unmarked":["8"],"marked_locked":[],"marked_free":[]}},"research":{"ready":0},"recover":{"ready":0}},"error":null}"#;
    let run = Build {
        probe: Some(json!({ "STAND_IN_STDOUT": format!("{record}\n") })),
        ..Build::default()
    }
    .start("foreign-claim");

    let out = run.wait_for_output("held ");
    assert!(
        out.lines().any(|l| l
            == "held project=demo cause=foreign-claim issues=work:8 history=already-in-progress"),
        "{out:?}"
    );
}

#[test]
fn a_second_run_on_the_same_state_root_calls_the_hold_not_katabatics_and_gives_the_stamp_time() {
    let record = r#"{"v":1,"kinds":{"work":{"ready":0,"in_progress":{"unmarked":["8"],"marked_locked":[],"marked_free":[]}},"research":{"ready":0},"recover":{"ready":0}},"error":null}"#;
    let build = |state_root: Option<PathBuf>| Build {
        probe: Some(json!({ "STAND_IN_STDOUT": format!("{record}\n") })),
        state_root,
        ..Build::default()
    };
    let mut first = build(None).start("history-first");
    first.wait_for_output("held ");
    first.signal_program("TERM");
    first.wait_for_exit(Duration::from_secs(10));

    let second = build(Some(first.root.join("state"))).start("history-second");
    let out = second.wait_for_output("held ");
    assert!(
        out.lines().any(|l| l.starts_with(
            "held project=demo cause=foreign-claim issues=work:8 history=not-katabatic stamped-at="
        )),
        "{out:?}"
    );
}

#[test]
fn a_disabled_or_removed_projects_state_directory_is_still_there_after_a_new_configuration() {
    let mut enabled = Build::default().start("state-kept-enabled");
    let state_root = enabled.root.join("state");
    let directory = state_root.join("projects").join("demo");
    enabled.wait_for_output("demand ");
    enabled.signal_program("TERM");
    enabled.wait_for_exit(Duration::from_secs(10));
    let stamp = directory.join("katabatic-stamp.json");
    let before = fs::read(&stamp).unwrap();

    for (label, disabled, removed) in [("disabled", true, false), ("removed", false, true)] {
        let mut run = Build {
            state_root: Some(state_root.clone()),
            disabled,
            removed,
            ..Build::default()
        }
        .start(&format!("state-kept-{label}"));
        // Nothing is started for this Project, so there is no output to wait for.
        run.wait_for_stop_handler();
        run.signal_program("TERM");
        let status = run.wait_for_exit(Duration::from_secs(10));
        assert!(status.success(), "{label}: {status}");
        assert!(directory.is_dir(), "{label}: the state directory is gone");
        assert_eq!(fs::read(&stamp).unwrap(), before, "{label}");
    }
}
