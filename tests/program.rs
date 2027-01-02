//! The Katabatic program run against a fixture build and stand-in launchers. It asserts only on
//! what the stand-ins log about how and in what order they were started, and on what the program
//! prints; the scheduling rules themselves are the core's tests.

use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// The fixture build's `probe.baseInterval`; the tests that wait out probes derive their sleeps from it.
const PROBE_BASE_INTERVAL_SECS: u64 = 1;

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
    state_root: PathBuf,
    program: Child,
}

impl Run {
    fn release_path(&self) -> PathBuf {
        self.root.join("release")
    }

    fn log(&self) -> Vec<String> {
        self.log_of("log")
    }

    /// The log of the launcher script whose `log` file is called `name`.
    fn log_of(&self, name: &str) -> Vec<String> {
        fs::read_to_string(self.root.join(name))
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

    /// Every `event` line in the Events database, in write order (`id` is a UUIDv7). Empty while
    /// the database or its schema does not exist yet.
    fn event_lines(&self) -> Vec<String> {
        let Ok(db) = rusqlite::Connection::open_with_flags(
            self.state_root.join("katabatic.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) else {
            return Vec::new();
        };
        let Ok(mut statement) = db.prepare("SELECT event FROM events_v1 ORDER BY id") else {
            return Vec::new();
        };
        let Ok(rows) = statement.query_map([], |row| row.get(0)) else {
            return Vec::new();
        };
        rows.collect::<rusqlite::Result<_>>().unwrap_or_default()
    }

    /// The `event` column of `events_v1`, read as a reader would: read-only, the view alone. The
    /// view promises no order (ids within a millisecond are random), so the strings come sorted.
    fn event_column(&self) -> Vec<String> {
        self.try_event_column().unwrap()
    }

    /// [`Self::event_column`], or the error a reader meets: the writer creates the file before
    /// its schema, so a poll that starts once the file exists can find no `events_v1` yet.
    fn try_event_column(&self) -> rusqlite::Result<Vec<String>> {
        let db = rusqlite::Connection::open_with_flags(
            self.state_root.join("katabatic.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        let mut statement = db.prepare("SELECT event FROM events_v1 ORDER BY event")?;
        let rows = statement.query_map([], |row| row.get(0))?;
        rows.collect()
    }

    /// The Events database's `event` lines, parsed.
    fn events(&self) -> Vec<Value> {
        self.event_lines()
            .iter()
            .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{l:?}: {e}")))
            .collect()
    }

    /// The events called `name`, in order.
    fn events_named(&self, name: &str) -> Vec<Value> {
        let mut events = self.events();
        events.retain(|e| e["event"] == name);
        events
    }

    /// The holds `name` (`held` or `hold-ended`) events report, those for the Box left out: every
    /// Project is Held for its Box at start, which the tests of other holds are not about.
    fn holds(&self, name: &str) -> Vec<Value> {
        let mut holds = self.events_named(name);
        holds.retain(|e| e["cause"] != "box");
        holds
    }

    fn wait_for_hold(&self, name: &str) -> Vec<Value> {
        self.wait_for_event_where(name, |e| e["cause"] != "box")
    }

    /// Polls the Events database until an event called `name` is there, for a bounded time, and
    /// returns every event of that name.
    fn wait_for_event(&self, name: &str) -> Vec<Value> {
        self.wait_for_event_where(name, |_| true)
    }

    /// Like `wait_for_event`, but only events `wanted` accepts count: a state root a second run
    /// shares still holds the first run's events.
    fn wait_for_event_where(&self, name: &str, wanted: impl Fn(&Value) -> bool) -> Vec<Value> {
        self.poll_for_event(name, wanted, || self.events_named(name))
    }

    /// The events on stdout, parsed. The Writer sends every event there whether or not the
    /// database took it, so this is the reader for runs whose database is made to fail. A line
    /// still being written is skipped.
    fn stdout_events(&self) -> Vec<Value> {
        self.stdout()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    /// [`Self::wait_for_event_where`] reading stdout, for a run whose database cannot be written.
    /// Stdout is written before the Writer's failure is reported on stderr, so a test that
    /// reads stderr next waits for it.
    fn wait_for_stdout_event_where(
        &self,
        name: &str,
        wanted: impl Fn(&Value) -> bool,
    ) -> Vec<Value> {
        self.poll_for_event(name, wanted, || {
            let mut events = self.stdout_events();
            events.retain(|e| e["event"] == name);
            events
        })
    }

    fn poll_for_event(
        &self,
        name: &str,
        wanted: impl Fn(&Value) -> bool,
        read: impl Fn() -> Vec<Value>,
    ) -> Vec<Value> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let found: Vec<Value> = read().into_iter().filter(|e| wanted(e)).collect();
            if !found.is_empty() {
                return found;
            }
            assert!(
                Instant::now() < deadline,
                "gave up waiting for the {name:?} event: {:?}",
                self.event_lines()
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Polls stderr until it names a failed write of the Events database `at_least` times.
    fn wait_for_database_reports(&self, at_least: usize) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self
            .stderr()
            .lines()
            .filter(|l| l.contains("cannot write the Events database"))
            .count()
            < at_least
        {
            assert!(Instant::now() < deadline, "{:?}", self.stderr());
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// The status file, parsed; `None` while it is not there.
    fn status(&self) -> Option<Value> {
        let text = fs::read_to_string(self.state_root.join("status.json")).ok()?;
        Some(serde_json::from_str(&text).unwrap_or_else(|e| panic!("{text:?}: {e}")))
    }

    /// Polls the status file until `wanted` accepts it, for a bounded time.
    fn wait_for_status(&self, what: &str, wanted: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let status = self.status();
            if let Some(status) = status.as_ref().filter(|s| wanted(s)) {
                return status.clone();
            }
            assert!(
                Instant::now() < deadline,
                "gave up waiting for the status to show {what}: {status:?}"
            );
            thread::sleep(Duration::from_millis(20));
        }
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
        self.wait_for_within(what, Duration::from_secs(10), done)
    }

    /// As `wait_for`, for a wait that spans enough one-second probe intervals to crowd ten seconds.
    fn wait_for_within(
        &mut self,
        what: &str,
        within: Duration,
        done: impl Fn(&[String]) -> bool,
    ) -> Vec<String> {
        let deadline = Instant::now() + within;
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

    /// Polls until the program has written its first status, which it does only once its SIGTERM
    /// handler is in place and its configuration is taken in, so a TERM sent after this cannot cut
    /// that short. For a run with no output of its own to wait on, in a state root that holds no
    /// status file from an earlier run.
    fn wait_for_stop_handler(&self) {
        self.wait_for_status("a first status", |_| true);
    }

    /// Asserts `secret` is in neither output stream nor any event in the Events database.
    fn assert_no_secret(&self, secret: &str) {
        let filed = self.event_lines().join("\n");
        assert!(!filed.contains(secret), "{filed:?}");
        assert!(!self.stdout().contains(secret), "{:?}", self.stdout());
        assert!(!self.stderr().contains(secret), "{:?}", self.stderr());
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        let _ = self.program.kill();
        let _ = self.program.wait();
        let _ = fs::write(self.release_path(), "");
        // A stand-in that hangs ignores the release, so kill whatever the log shows still running.
        for name in ["log", "other-log"] {
            kill_unexited(&self.log_of(name));
        }
    }
}

fn kill_unexited(log: &[String]) {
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

/// A build laid down as the Applied one, which the program under test runs from, so `Run::drop`
/// does not reach its stand-ins. Declare it before the `Run` so the program is killed first.
struct AppliedBuild(PathBuf);

impl Drop for AppliedBuild {
    fn drop(&mut self) {
        stop_stand_ins(&self.0);
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Releases `build`'s stand-ins and kills any still running. A program that replaced itself into
/// `build` started them, so `Run::drop` does not reach them, and one still running while `build`
/// is removed writes its log back into it.
fn stop_stand_ins(build: &Path) {
    let _ = fs::write(build.join("release"), "");
    for name in ["log", "other-log"] {
        let log = fs::read_to_string(build.join(name)).unwrap_or_default();
        kill_unexited(&log.lines().map(String::from).collect::<Vec<_>>());
    }
    kill_launched_from(build);
}

/// Kills every live process whose argv[0] is inside `build` and waits for each to go. A stand-in
/// spawned just before its program was killed has not yet logged `start`, so the logs miss it, and
/// it would then write into `build` while it is removed.
fn kill_launched_from(build: &Path) {
    let found = launched_from(build);
    for pid in &found {
        let _ = Command::new("kill")
            .arg("-9")
            .arg(pid)
            .stderr(Stdio::null())
            .status();
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    for pid in &found {
        while process_running(pid) {
            assert!(
                Instant::now() < deadline,
                "process {pid} launched from {} outlived kill -9",
                build.display()
            );
            thread::yield_now();
        }
    }
}

/// The ids of the live processes whose argv[0] is inside `build`.
#[cfg(target_os = "linux")]
fn launched_from(build: &Path) -> Vec<String> {
    use std::os::unix::ffi::OsStrExt;
    let roots = [Some(build.to_path_buf()), build.canonicalize().ok()];
    let mut found = Vec::new();
    for entry in fs::read_dir("/proc").unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(cmdline) = fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        let argv0 = cmdline.split(|&b| b == 0).next().unwrap_or_default();
        let argv0 = Path::new(std::ffi::OsStr::from_bytes(argv0));
        if roots.iter().flatten().any(|root| argv0.starts_with(root)) {
            found.push(name);
        }
    }
    found
}

/// The ids of the live processes whose command line starts inside `build`. `ps` gives the whole
/// command line as one string, so the match is on its leading path components.
#[cfg(target_os = "macos")]
fn launched_from(build: &Path) -> Vec<String> {
    let roots = [Some(build.to_path_buf()), build.canonicalize().ok()];
    let out = Command::new("ps")
        .args(["-axww", "-o", "pid=,args="])
        .stderr(Stdio::null())
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| line.trim_start().split_once(' '))
        .filter(|(_, args)| {
            let args = Path::new(args.trim_start());
            roots.iter().flatten().any(|root| args.starts_with(root))
        })
        .map(|(pid, _)| pid.to_string())
        .collect()
}

/// Whether the process is alive: a zombie has already stopped writing, and may stay until reaped.
fn process_running(pid: &str) -> bool {
    katabatic::child_record::start_token(pid.parse().unwrap()).is_some()
}

/// Removes a laid-down build once none of its stand-ins runs.
fn remove_build(build: &Path) {
    stop_stand_ins(build);
    fs::remove_dir_all(build).unwrap();
}

struct Build {
    pool: u64,
    research_demand: u64,
    /// The recover Demand the probe reports, so the Project wants a recover Child.
    recover_demand: u64,
    work_demand: u64,
    turn_bound: u64,
    hang_first_dispatch: bool,
    /// The Project needs `DEMO_TOKEN`, which the host-wide Secrets file does not yet have.
    missing_credential: bool,
    /// How the dispatch Children take SIGTERM and SIGINT; they hold mid-issue after the claim.
    signals: Option<Signals>,
    abort_wait: u64,
    leftover_check_interval: u64,
    /// One work issue; the second probe's answer is held until `probe-gate`, the Child's claim
    /// until `claim-gate`, and the third probe finds the issue taken.
    claim_during_probe: bool,
    /// The dispatch Child claims only once `claim-gate` exists, then holds, taking the first stop
    /// signal as data and exiting on the second.
    claim_gated: bool,
    /// The Project's credential is in the Secrets file, and the first probe's answer is held until
    /// `probe-gate`, so a test can change the host while that probe is out.
    gate_first_probe: bool,
    /// Every probe runs the stand-in with this environment, in place of answering with the counts.
    probe: Option<serde_json::Value>,
    /// The probes run the stand-in with these environments in turn, the last for every probe after.
    probe_runs: Option<serde_json::Value>,
    /// The `build` verb's runs, in place of one that passes.
    build_runs: Option<serde_json::Value>,
    /// The `doctor` verb's runs (the Runtime check), in place of one that passes.
    doctor_runs: Option<serde_json::Value>,
    /// The Project has no launcher at all, so its Box build cannot be started.
    launcher_missing: bool,
    /// The check interval in seconds, in place of 303: the wait after a failed Box build.
    host_check_interval: Option<u64>,
    /// Every dispatch Child runs with this environment, in place of claiming and waiting.
    dispatch: Option<serde_json::Value>,
    /// The dispatch Children run with these environments in turn, the last for every Child after.
    /// Takes precedence over `dispatch`.
    dispatch_runs: Option<serde_json::Value>,
    /// The recover Child runs with this environment, in place of claiming and holding.
    recover: Option<serde_json::Value>,
    /// The Security sources the probe reports due. Empty leaves the section out of the answer, as
    /// a launcher that reports none does.
    security_sources: Vec<&'static str>,
    /// The security Child runs with this environment, in place of claiming the first source,
    /// holding until `release`, and settling it.
    security: Option<serde_json::Value>,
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
    /// The Configuration's revision, in place of none (a dirty build).
    revision: Option<&'static str>,
    /// The program's stdout is a pipe whose reader has already gone.
    stdout_closed: bool,
    /// A second Project of this name, on its own Issue Tracker scope with its own launcher, script
    /// and log (`Run::log_of`). By default its probes report one ready work issue and nothing
    /// untraced and its dispatch Children claim and wait, whatever the first Project is built to
    /// do; `second_work_demand` and `second_dispatch` override that.
    second_project: Option<&'static str>,
    /// The first Project's description says it requires cgroup delegation.
    requires_delegation: bool,
    /// The second Project's Runtime check run, in place of one that passes.
    second_doctor: Option<serde_json::Value>,
    /// How many ready work issues the second Project's probes report, in place of one.
    second_work_demand: u64,
    /// The second Project's Children run with this environment, in place of claiming and waiting
    /// for `release`.
    second_dispatch: Option<serde_json::Value>,
    /// The second Project is on the first's Issue Tracker scope, in place of its own, so the two
    /// are siblings.
    second_shares_scope: bool,
    /// The description says the Project is on a Code Forge without pull requests.
    no_pull_requests: bool,
    /// The Model account the first Project names, in place of the host's.
    model_acct: Option<&'static str>,
    /// The second Project's Model account, in place of the host's.
    second_acct: Option<&'static str>,
    /// The second Project's Issue Tracker as `(name, scope)`, in place of GitHub on its own scope.
    second_tracker: Option<(&'static str, &'static str)>,
    /// The second Project's probes answer only once `<root>/other-gate` exists, so a test can
    /// make its Demand arrive after something else has happened.
    second_probe_gated: bool,
    /// A third Project, built like the second with its own launcher, script and log, and on
    /// `third_acct`.
    third_project: Option<&'static str>,
    third_acct: Option<&'static str>,
    /// The probe's `STAND_IN_STDOUT_SWITCH` is `<root>/issue-gone`, so a test flips it to the
    /// probe's `STAND_IN_STDOUT_THEN` by creating that file.
    switchable_probe: bool,
    /// The host's `backingOff.ceiling` in seconds, in place of 3601. The base interval is 1, so a
    /// ceiling of 1 means a failing probe is never backed off.
    backing_off_ceiling: Option<u64>,
    /// The host's `backingOff.threshold`, in place of 4.
    backing_off_threshold: Option<u64>,
    /// The host's `backingOff.firstWait` in seconds, in place of 301. A Trial Child starts that
    /// long after the failure, lengthened by up to a quarter.
    backing_off_first_wait: Option<u64>,
    /// No build is Applied: the State root's link is left out.
    nothing_applied: bool,
    /// The link names this build (laid down by `lay_down`) in place of the one being started.
    applied: Option<PathBuf>,
    /// Environment variables the program starts with; it otherwise has none.
    env: Vec<(&'static str, PathBuf)>,
    /// The host's `lateMergeSweep.interval` in seconds, in place of 602, so no sweep falls due in
    /// a test that does not ask for one.
    sweep_interval: Option<u64>,
    /// The host's `appliedBuild.checkInterval` in seconds, in place of 3.
    check_interval: Option<u64>,
    /// The host's `requests.maxAge` in seconds, in place of 30.
    requests_max_age: Option<u64>,
    /// The host's `appliedBuild.applyWait` in seconds, in place of 305.
    apply_wait: Option<u64>,
    /// Enables the host's `logRemoval` with this many days, in place of leaving it disabled.
    log_removal_days: Option<u64>,
    /// The late-merges run's environment, in place of recording to `late-merges-record.json`.
    sweep: Option<serde_json::Value>,
    /// The late-merges runs in turn, the last for every sweep after; in place of `sweep`.
    sweep_runs: Option<serde_json::Value>,
    /// The host's `probe.timeLimit` in seconds, in place of 30.
    probe_time_limit: Option<u64>,
    /// The program is started without `--state-root`; `state_root` then names where the rule is
    /// expected to put the root, so the link is made there.
    no_setting: bool,
    /// The build's `bin/katabatic` refuses `takes-up-children` with the usage error, as a build
    /// older than the command does, and otherwise runs the program under test.
    takes_up_no_children: bool,
    /// The build's `bin/katabatic` answers `takes-up-children` with yes and then makes itself
    /// unexecutable, so that starting it fails only after the program has released its Children.
    breaks_after_takes_up: bool,
    /// A build from before `appliedBuild.applyWait`: its description lacks the key, and its
    /// `bin/katabatic` vouches for itself (`check` exits 0) as that older program did.
    before_apply_wait: bool,
    /// The first Project's own awake window is one minute of a weekday three days from now, in a UTC
    /// zone read from a TZif file the build carries: closed at any time the test can run.
    first_asleep: bool,
    /// Declared per-Project values (`weight`, `cap`, `probeIdleCeiling`) that replace the defaults
    /// (1, null, null), as `(project, key, value)`. Set after the second and third Projects clone
    /// the first, so each can differ.
    declared: Vec<(&'static str, &'static str, serde_json::Value)>,
    /// The host's `probe.idleCeiling` in seconds, in place of 601.
    host_idle_ceiling: Option<u64>,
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
            leftover_check_interval: 1,
            claim_during_probe: false,
            claim_gated: false,
            gate_first_probe: false,
            probe: None,
            probe_runs: None,
            build_runs: None,
            doctor_runs: None,
            launcher_missing: false,
            host_check_interval: None,
            dispatch: None,
            dispatch_runs: None,
            recover: None,
            security_sources: Vec::new(),
            security: None,
            project: "demo",
            secrets: None,
            secrets_path: SecretsPath::File,
            rules: None,
            state_root: None,
            disabled: false,
            removed: false,
            revision: None,
            stdout_closed: false,
            second_project: None,
            requires_delegation: false,
            second_doctor: None,
            second_work_demand: 1,
            second_dispatch: None,
            second_shares_scope: false,
            no_pull_requests: false,
            model_acct: None,
            second_acct: None,
            second_tracker: None,
            second_probe_gated: false,
            third_project: None,
            third_acct: None,
            switchable_probe: false,
            backing_off_ceiling: None,
            backing_off_threshold: None,
            backing_off_first_wait: None,
            nothing_applied: false,
            applied: None,
            env: Vec::new(),
            no_setting: false,
            sweep_interval: None,
            check_interval: None,
            requests_max_age: None,
            apply_wait: None,
            log_removal_days: None,
            sweep: None,
            sweep_runs: None,
            probe_time_limit: None,
            takes_up_no_children: false,
            breaks_after_takes_up: false,
            before_apply_wait: false,
            first_asleep: false,
            declared: Vec::new(),
            host_idle_ceiling: None,
        }
    }
}

/// Writes the build's `bin/katabatic`, which like the Nix build's runs the program on the build's
/// own description. Returns its path.
fn write_wrapper(
    build: &Path,
    takes_up_no_children: bool,
    breaks_after_takes_up: bool,
    vouches_for_itself: bool,
) -> PathBuf {
    let wrapper = build.join("bin").join("katabatic");
    let refusal = if vouches_for_itself {
        "case \"$1\" in check) exit 0;; esac\n"
    } else if takes_up_no_children {
        "case \"$*\" in *takes-up-children*) echo 'usage: katabatic --description <path>' >&2; exit 2;; esac\n"
    } else if breaks_after_takes_up {
        // The program runs the wrapper with an empty environment, so `chmod` is named by its path.
        let chmod = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|dir| dir.join("chmod"))
            .find(|chmod| chmod.is_file())
            .unwrap();
        &format!(
            "case \"$*\" in *takes-up-children*) '{}' 0644 \"$0\"; exit 0;; esac\n",
            chmod.display()
        )
    } else {
        ""
    };
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\n{refusal}exec '{}' --description '{}' \"$@\"\n",
            env!("CARGO_BIN_EXE_katabatic"),
            build.join("description.json").display()
        ),
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    wrapper
}

/// Points the State root's link at `build`, replacing what it pointed at.
fn apply(state_root: &Path, build: &Path) {
    fs::create_dir_all(state_root).unwrap();
    let link = state_root.join(katabatic::state_root::APPLIED);
    let _ = fs::remove_file(&link);
    symlink(build, &link).unwrap();
}

/// A path in the temp directory no other test uses; nothing is created there yet.
fn scratch_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "katabatic-program-{label}-{}-{}-{nanos}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ))
}

impl Build {
    /// Lays the build down in a fresh directory, wrapper included, without starting it.
    fn lay_down(&self, label: &str) -> PathBuf {
        let root = scratch_dir(label);
        let bin = root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let launcher = bin.join("demo");
        if !self.launcher_missing {
            symlink(stand_in(), &launcher).unwrap();
        }

        let demand = format!(
            r#"{{"v":1,"kinds":{{"work":{{"ready":{}}},"research":{{"ready":{}}},"recover":{{"ready":{}}}{}}},"error":null}}"#,
            self.work_demand,
            self.research_demand,
            self.recover_demand,
            if self.security_sources.is_empty() {
                String::new()
            } else {
                let sources: Vec<_> = self
                    .security_sources
                    .iter()
                    .map(|name| json!({ "name": name, "due": true }))
                    .collect();
                format!(r#","security":{}"#, json!(sources))
            }
        );
        let recover_claim = r#"{"v":1,"event":"box","issue":"1","phase":"recover"}"#;
        let claim =
            r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
        let child = if self.claim_gated {
            json!({
                "STAND_IN_WAIT_FOR": root.join("claim-gate"),
                "STAND_IN_SIGNALS": root.join("signals"),
                "STAND_IN_EXIT_ON_SIGNAL": "2",
                "STAND_IN_REPORT_AFTER": format!("{claim}\n"),
                "STAND_IN_HANG": "1",
            })
        } else {
            json!({
                "STAND_IN_REPORT": format!("{claim}\n"),
                "STAND_IN_WAIT_FOR": root.join("release"),
            })
        };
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
        let at_root = |env: &serde_json::Value| -> serde_json::Value {
            let text = env.to_string().replace("@ROOT@", root.to_str().unwrap());
            serde_json::from_str(&text).unwrap()
        };
        let dispatch = self
            .dispatch
            .as_ref()
            .map_or(dispatch, |env| json!([at_root(env)]));
        let dispatch = self.dispatch_runs.as_ref().map_or(dispatch, at_root);
        let recover = self.recover.as_ref().map(at_root).unwrap_or_else(|| {
            json!({
                "STAND_IN_RECORD": root.join("recover-record.json"),
                "STAND_IN_REPORT": format!("{claim}\n"),
                "STAND_IN_WAIT_FOR": root.join("recover-gate"),
                "STAND_IN_REPORT_AFTER": format!("{recover_claim}\n"),
                "STAND_IN_HANG": "1",
            })
        });
        let security_claim = format!(
            r#"{{"v":1,"event":"box","chore":"{}","key_kind":"security","phase":"initial"}}"#,
            self.security_sources.first().copied().unwrap_or("osv")
        );
        let security_settled = security_claim.replace(r#""event":"box""#, r#""event":"settled""#);
        let security = self.security.as_ref().map(at_root).unwrap_or_else(|| {
            json!({
                "STAND_IN_REPORT": format!("{security_claim}\n"),
                "STAND_IN_WAIT_FOR": root.join("release"),
                "STAND_IN_REPORT_AFTER": format!("{}\n", security_settled.replace(r#""phase":"initial""#, r#""state":"complete""#)),
            })
        });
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
            let mut probe = probe.clone();
            if self.switchable_probe {
                probe["STAND_IN_STDOUT_SWITCH"] = json!(root.join("issue-gone"));
            }
            (json!([probe]), dispatch)
        } else if let Some(runs) = &self.probe_runs {
            let root_text = root.to_str().unwrap();
            (
                serde_json::from_str(&runs.to_string().replace("@ROOT@", root_text)).unwrap(),
                dispatch,
            )
        } else {
            (json!([{ "STAND_IN_STDOUT": demand }]), dispatch)
        };
        let script = json!({
            "env": { "STAND_IN_RECORD": root.join("record.json") },
            "log": root.join("log"),
            "runs": {
                "demand": demand_runs,
                "build": self.build_runs.as_ref().map_or_else(|| json!([{}]), at_root),
                "doctor": self.doctor_runs.as_ref().map_or_else(|| json!([passing_check()]), at_root),
                "research": [child],
                "recover": [recover],
                "security": [security],
                "dispatch": dispatch,
                "late-merges": self.sweep_runs.as_ref().map_or_else(
                    || json!([self.sweep.as_ref().map_or_else(
                        || json!({ "STAND_IN_RECORD": root.join("late-merges-record.json") }),
                        at_root,
                    )]),
                    at_root,
                ),
            },
        });
        fs::write(
            bin.join("demo.script.json"),
            serde_json::to_vec(&script).unwrap(),
        )
        .unwrap();

        let extras = [
            (
                self.second_project,
                self.second_work_demand,
                self.second_dispatch.as_ref(),
                self.second_probe_gated,
            ),
            (self.third_project, 1, None, false),
        ];
        for (name, work_demand, dispatch, gated) in extras
            .into_iter()
            .filter_map(|(name, work, dispatch, gated)| Some((name?, work, dispatch, gated)))
        {
            symlink(stand_in(), bin.join(name)).unwrap();
            let second_demand = format!(
                r#"{{"v":1,"kinds":{{"work":{{"ready":{}}},"research":{{"ready":0}},"recover":{{"ready":0}}}},"error":null}}"#,
                work_demand
            );
            let mut second_probe = json!({ "STAND_IN_STDOUT": second_demand });
            if gated {
                second_probe["STAND_IN_STDOUT_WAIT_FOR"] = json!(root.join("other-gate"));
            }
            let second_dispatch = dispatch.map(at_root).unwrap_or_else(|| {
                json!({
                    "STAND_IN_REPORT": format!("{claim}\n"),
                    "STAND_IN_WAIT_FOR": root.join("release"),
                })
            });
            let second = json!({
                "env": { "STAND_IN_RECORD": root.join(format!("{name}-record.json")) },
                "log": root.join(format!("{name}-log")),
                "runs": {
                    "demand": [second_probe],
                    "dispatch": [second_dispatch],
                    "doctor": [if self.second_project == Some(name) {
                        self.second_doctor.as_ref().map_or_else(passing_check, at_root)
                    } else {
                        passing_check()
                    }],
                },
            });
            fs::write(
                bin.join(format!("{name}.script.json")),
                serde_json::to_vec(&second).unwrap(),
            )
            .unwrap();
        }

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
                "awakeWindow": [],
                "backingOff": { "ceiling": self.backing_off_ceiling.unwrap_or(3601), "firstWait": self.backing_off_first_wait.unwrap_or(301), "threshold": self.backing_off_threshold.unwrap_or(4) },
                "boxBuild": { "concurrency": 3, "timeLimit": 7201 },
                "checkInterval": self.host_check_interval.unwrap_or(303),
                "appliedBuild": { "applyWait": self.apply_wait.unwrap_or(305), "checkInterval": self.check_interval.unwrap_or(3) },
                "extraVars": {},
                "secretCommandPrograms": [],
                "eventsRemoval": { "enable": false, "days": 120 },
                "childrenRemoval": { "enable": false, "days": 120 },
                "logRemoval": { "enable": self.log_removal_days.is_some(), "days": self.log_removal_days.unwrap_or(60) },
                "dashboard": { "actions": { "behindAuthenticatingProxy": false, "enable": false }, "listenAddress": "127.0.0.1:8098" },
                "child": { "abortWait": self.abort_wait, "leftoverCheckInterval": self.leftover_check_interval, "turnBound": self.turn_bound },
                "gitConfig": git_config,
                "lateMergeSweep": { "interval": self.sweep_interval.unwrap_or(602), "timeLimit": 302 },
                "nixProgram": program,
                "pause": { "longest": 86400 },
                "pool": { "size": self.pool },
                "programLocations": {},
                "probe": { "baseInterval": PROBE_BASE_INTERVAL_SECS, "idleCeiling": self.host_idle_ceiling.unwrap_or(601), "timeLimit": self.probe_time_limit.unwrap_or(30) },
                "requests": { "maxAge": self.requests_max_age.unwrap_or(30) },
                "runtime": "bwrap",
                "runtimeCheck": { "timeLimit": 124 },
                "secretsFile": needs_credential.then_some(&secrets),
                "timeZone": null,
            },
            "katabatic": program,
            "projects": { self.project: {
                "awakeWindow": [],
                "consumerSpindriftVersion": "0.40.2",
                "cap": null,
                "credentials": if needs_credential { rules.iter().map(|any_of| json!({ "anyOf": any_of })).collect() } else { vec![] },
                "driver": "claude",
                "enabled": !self.disabled,
                "hasPullRequests": !self.no_pull_requests,
                "helperPrograms": [program],
                "ignoredSettings": [],
                "modelAccount": self.model_acct,
                "issueTracker": { "name": "github", "route": "", "scope": "example/demo" },
                "launcher": program,
                "optionalCredentials": [],
                "pin": "0123456789abcdef0123456789abcdef01234567",
                "probeIdleCeiling": null,
                "programLocations": {},
                "requiresCgroupDelegation": self.requires_delegation,
                "runtime": "bwrap",
                "runtimeProgram": program,
                "settings": {},
                "spindriftVersion": "0.40.2",
                "weight": 1,
            }},
            "revision": self.revision,
            "spindriftVersion": "0.40.2",
        });
        for (name, shares_scope, acct, tracker) in [
            (
                self.second_project,
                self.second_shares_scope,
                self.second_acct,
                self.second_tracker,
            ),
            (self.third_project, false, self.third_acct, None),
        ] {
            let Some(name) = name else { continue };
            let mut second = description["projects"][self.project].clone();
            if !shares_scope {
                second["issueTracker"]["scope"] = json!(format!("example/{name}"));
            }
            if let Some((tracker_name, scope)) = tracker {
                second["issueTracker"]["name"] = json!(tracker_name);
                second["issueTracker"]["scope"] = json!(scope);
            }
            let launcher = bin.join(name);
            let launcher = launcher.to_str().unwrap();
            second["launcher"] = json!(launcher);
            second["helperPrograms"] = json!([launcher]);
            second["runtimeProgram"] = json!(launcher);
            second["modelAccount"] = json!(acct);
            second["requiresCgroupDelegation"] = json!(false);
            description["projects"][name] = second;
        }
        for (name, key, value) in &self.declared {
            description["projects"][name][key] = value.clone();
        }
        if self.first_asleep {
            let zone = root.join("UTC.tzif");
            fs::write(&zone, utc_tzif()).unwrap();
            description["host"]["timeZone"] = json!("UTC");
            description["host"]["timeZoneFile"] = json!(zone);
            let days = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs()
                / 86_400;
            // The epoch fell on a Thursday.
            let day = ["thu", "fri", "sat", "sun", "mon", "tue", "wed"][((days + 3) % 7) as usize];
            description["projects"][self.project]["awakeWindow"] =
                json!([{ "start": "00:00", "end": "00:01", "days": [day] }]);
        }
        if self.removed {
            description["projects"] = json!({});
        } else if self.disabled {
            // A disabled Project is listed by name alone; the program refuses anything more.
            description["projects"] = json!({ self.project: { "enabled": false } });
        }
        if self.before_apply_wait {
            description["host"]["appliedBuild"]
                .as_object_mut()
                .unwrap()
                .remove("applyWait");
        }
        let description_path = root.join("description.json");
        fs::write(&description_path, serde_json::to_vec(&description).unwrap()).unwrap();
        write_wrapper(
            &root,
            self.takes_up_no_children,
            self.breaks_after_takes_up,
            self.before_apply_wait,
        );
        root
    }

    fn start(&self, label: &str) -> Run {
        let root = self.lay_down(label);

        let state_root = self
            .state_root
            .clone()
            .unwrap_or_else(|| root.join("state"));
        let stdout = if self.stdout_closed {
            Stdio::piped()
        } else {
            Stdio::from(fs::File::create(root.join("stdout")).unwrap())
        };
        let stderr = fs::File::create(root.join("stderr")).unwrap();
        let wrapper = root.join("bin").join("katabatic");
        // An empty State root is a setting the program must refuse; there is nowhere to link.
        if !self.nothing_applied && !state_root.as_os_str().is_empty() {
            apply(&state_root, self.applied.as_ref().unwrap_or(&root));
        }
        let mut command = Command::new(wrapper);
        command.arg("run");
        if !self.no_setting {
            command.arg("--state-root").arg(&state_root);
        }
        command
            .env_clear()
            .envs(self.env.iter().map(|(name, value)| (name, value)))
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr);
        // Another test's fork can hold the wrapper's write descriptor for an instant, and Linux
        // refuses to exec a file open for writing.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut program = loop {
            match command.spawn() {
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    assert!(Instant::now() < deadline, "the wrapper stayed busy: {e}");
                    thread::sleep(Duration::from_millis(5));
                }
                spawned => break spawned.unwrap(),
            }
        };
        drop(program.stdout.take());
        Run {
            root,
            state_root,
            program,
        }
    }
}

/// A TZif file for UTC: version 2, no transitions, one type, and the footer rule `UTC0`.
fn utc_tzif() -> Vec<u8> {
    fn header(out: &mut Vec<u8>) {
        out.extend(b"TZif2");
        out.extend([0; 15]);
        for count in [0u32, 0, 0, 0, 1, 4] {
            out.extend(count.to_be_bytes());
        }
    }
    let mut out = Vec::new();
    // The version 1 block, which readers skip, then the version 2 block with the same one type.
    for _ in 0..2 {
        header(&mut out);
        out.extend([0; 6]);
        out.extend(b"UTC\0");
    }
    out.extend(b"\nUTC0\n");
    out
}

/// What the stand-in's `doctor` run does for a Runtime check that passes.
fn passing_check() -> serde_json::Value {
    json!({ "STAND_IN_STDOUT": format!("{PASSING_CHECK}\n") })
}

/// What it does for one that fails on a single row.
fn failing_check() -> serde_json::Value {
    json!({ "STAND_IN_STDOUT": format!("{FAILING_CHECK}\n"), "STAND_IN_EXIT": "1" })
}

const PASSING_CHECK: &str = r#"{"v":1,"pass":true,"rows":[{"name":"runtime","outcome":"pass","output":"bwrap found","remedy":""}]}"#;
const FAILING_CHECK: &str = r#"{"v":1,"pass":false,"rows":[{"name":"runtime","outcome":"fail","output":"bwrap not found on PATH","remedy":"install bubblewrap"}]}"#;

fn count(log: &[String], prefix: &str) -> usize {
    log.iter().filter(|l| l.starts_with(prefix)).count()
}

/// The Child starts in the log, in order: every start but the probes and the Box builds.
fn started(log: &[String]) -> impl Iterator<Item = &str> {
    log.iter()
        .filter(|l| {
            l.starts_with("start ")
                && !l.starts_with("start demand")
                && !l.starts_with("start build")
                && !l.starts_with("start doctor")
        })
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

    assert!(
        !run.events_named("child-started").is_empty(),
        "{:?}",
        run.event_lines()
    );
}

#[test]
fn a_projects_cap_holds_its_running_children_below_it_while_the_other_project_fills_the_pool() {
    let run = Build {
        pool: 3,
        work_demand: 6,
        second_project: Some("other"),
        second_work_demand: 6,
        // The other Project's Demand arrives once demo has a Child, so demo alone would fill the
        // Pool were it not capped.
        second_probe_gated: true,
        declared: vec![("demo", "cap", json!(1))],
        ..Build::default()
    }
    .start("cap");

    let deadline = Instant::now() + Duration::from_secs(10);
    while count(&run.log(), "start dispatch") == 0 {
        assert!(
            Instant::now() < deadline,
            "demo started no Child: {:?}",
            run.log()
        );
        thread::sleep(Duration::from_millis(20));
    }
    fs::write(run.root.join("other-gate"), "").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while count(&run.log(), "start dispatch") + count(&run.log_of("other-log"), "start dispatch")
        < 3
    {
        assert!(
            Instant::now() < deadline,
            "the Pool did not fill: {:?} {:?}",
            run.log(),
            run.log_of("other-log")
        );
        thread::sleep(Duration::from_millis(20));
    }
    // Past a probe interval, so a Cap that only held until the next probe would have given way.
    thread::sleep(Duration::from_millis(2500));
    let demo = run.log();
    let other = run.log_of("other-log");
    assert_eq!(count(&demo, "start dispatch"), 1, "{demo:?}");
    assert_eq!(count(&other, "start dispatch"), 2, "{other:?}");
}

#[test]
fn a_project_of_weight_two_gets_twice_the_starts_of_a_project_of_weight_one_as_slots_come_free() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete"}"#;
    // A Child that ends without settling is a failure, which would back its Project off.
    let held = |until: &str| {
        json!({
            "STAND_IN_REPORT": format!("{claim}\n"),
            "STAND_IN_WAIT_FOR": format!("@ROOT@/{until}"),
            "STAND_IN_REPORT_AFTER": format!("{settled}\n"),
        })
    };
    let run = Build {
        pool: 6,
        work_demand: 8,
        // The first six Children end together on `release`; the ones after them are held for good,
        // so the Slots that come free are filled once and the split stays readable.
        dispatch_runs: Some(json!([
            held("release"),
            held("release"),
            held("release"),
            held("release"),
            held("release"),
            held("release"),
            held("never"),
        ])),
        second_project: Some("other"),
        second_work_demand: 8,
        // Demo fills the Pool before the other Project has any Demand, so the Slots that come
        // free are the first it can take.
        second_probe_gated: true,
        second_dispatch: Some(held("never")),
        declared: vec![("demo", "weight", json!(2)), ("other", "weight", json!(1))],
        // The ceiling at the base keeps probes coming while the Pool is full.
        host_idle_ceiling: Some(PROBE_BASE_INTERVAL_SECS),
        ..Build::default()
    }
    .start("weight");

    let deadline = Instant::now() + Duration::from_secs(10);
    while count(&run.log(), "start dispatch") < 6 {
        assert!(
            Instant::now() < deadline,
            "demo did not fill the Pool: {:?}",
            run.log()
        );
        thread::sleep(Duration::from_millis(20));
    }
    fs::write(run.root.join("other-gate"), "").unwrap();
    // Probes run one at a time, so a second `start demand` means the gated first one was answered.
    let deadline = Instant::now() + Duration::from_secs(20);
    while count(&run.log_of("other-log"), "start demand") < 2 {
        assert!(
            Instant::now() < deadline,
            "the other Project's Demand was not read: {:?}",
            run.log_of("other-log")
        );
        thread::sleep(Duration::from_millis(20));
    }
    // A reading counts only the Children claimed before its probe began, and demo's first reading
    // predates its six claims. The stand-in logs `start demand` after the core records the probe's
    // start, so the first line after the claims may be a probe begun before them. A probe starts
    // only once the last was answered, so the second began after them; the core times the next
    // probe by applying a reading, so the third shows that reading applied.
    let deadline = Instant::now() + Duration::from_secs(20);
    while run
        .events_named("child-claimed")
        .iter()
        .filter(|e| e["project"] == "demo")
        .count()
        < 6
    {
        assert!(
            Instant::now() < deadline,
            "demo's Children were not claimed: {:?}",
            run.events_named("child-claimed")
        );
        thread::sleep(Duration::from_millis(20));
    }
    let probes = count(&run.log(), "start demand");
    while count(&run.log(), "start demand") < probes + 3 {
        assert!(
            Instant::now() < deadline,
            "demo's Demand was not read again after its claims: {:?}",
            run.log()
        );
        thread::sleep(Duration::from_millis(20));
    }
    run.release();

    let deadline = Instant::now() + Duration::from_secs(20);
    while count(&run.log(), "start dispatch") + count(&run.log_of("other-log"), "start dispatch")
        < 12
    {
        assert!(
            Instant::now() < deadline,
            "the freed Slots were not refilled: {:?} {:?}",
            run.log(),
            run.log_of("other-log")
        );
        thread::sleep(Duration::from_millis(20));
    }
    thread::sleep(Duration::from_millis(2500));
    let demo = run.log();
    let other = run.log_of("other-log");
    // Six held Slots freed at once: Weights 2 and 1 give demo four of them and the other two,
    // where equal Weights would give three each.
    assert_eq!(count(&demo, "start dispatch"), 10, "{demo:?}");
    assert_eq!(count(&other, "start dispatch"), 2, "{other:?}");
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
fn a_second_recover_child_starts_after_the_work_children_while_the_first_still_runs() {
    let recover_claim = r#"{"v":1,"event":"box","issue":"1","phase":"recover"}"#;
    let mut run = Build {
        // Recover, both work Children, then recover again fill the Pool.
        pool: 4,
        recover_demand: 3,
        work_demand: 2,
        recover: Some(json!({
            "STAND_IN_REPORT": format!("{recover_claim}\n"),
            "STAND_IN_WAIT_FOR": "@ROOT@/recover-release",
        })),
        ..Build::default()
    }
    .start("recover-again");

    let log = run.wait_for("a second recover Child", |log| {
        count(log, "start recover") >= 2 && count(log, "start dispatch") >= 2
    });
    let first = pid(log.iter().find(|l| l.starts_with("start recover")).unwrap()).to_string();
    assert!(!log.contains(&format!("exit {first}")), "{log:?}");

    // The event follows the spawn, so the log alone does not yet guarantee all four.
    let deadline = Instant::now() + Duration::from_secs(10);
    let started = loop {
        let started = run.events_named("child-started");
        if started.len() >= 4 {
            break started;
        }
        assert!(
            Instant::now() < deadline,
            "gave up waiting for four child-started events: {:?}",
            run.event_lines()
        );
        thread::sleep(Duration::from_millis(20));
    };
    let kinds: Vec<_> = started
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(kinds, ["recover", "work", "work", "recover"], "{kinds:?}");
}

#[test]
fn no_demand_is_probed_again_and_nothing_else_is_started() {
    let mut run = Build::default().start("idle");

    let log = run.wait_for("a second probe", |log| count(log, "start demand") >= 2);
    assert_eq!(started(&log).next(), None, "{log:?}");
    let started = run.events_named("child-started");
    assert!(started.is_empty(), "{started:?}");
}

#[test]
fn an_idle_projects_probe_interval_in_the_status_grows_from_the_base() {
    let run = Build::default().start("idle-interval");

    let base = run.wait_for_status("demo at the base probe interval", |s| {
        s["projects"][0]["probeIntervalSeconds"] == 1
    });
    assert_eq!(base["projects"][0]["name"], "demo", "{base}");
    let grown = run.wait_for_status("demo's probe interval grown past the base", |s| {
        s["projects"][0]["probeIntervalSeconds"]
            .as_u64()
            .is_some_and(|seconds| seconds > 1)
    });
    assert_eq!(grown["projects"][0]["name"], "demo", "{grown}");
}

/// Runs the `check-now` command against `state_root`, as a user would.
fn check_now(state_root: &Path, project: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_katabatic"))
        .args(["check-now", project, "--state-root"])
        .arg(state_root)
        .env_clear()
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

#[cfg(debug_assertions)]
#[test]
fn a_blocked_credential_read_holds_up_only_its_own_project_and_not_the_programs_stop() {
    let gate = scratch_dir("credential-gate");
    fs::create_dir_all(&gate).unwrap();
    fs::write(gate.join("slow"), "").unwrap();
    let mut run = Build {
        project: "slow",
        second_project: Some("fast"),
        // Fast's Demand arrives only once slow's read is blocked, so its Child can start only then.
        second_probe_gated: true,
        env: vec![("KATABATIC_TEST_CREDENTIAL_GATE", gate.clone())],
        ..Build::default()
    }
    .start("credential-gate");

    let deadline = Instant::now() + Duration::from_secs(10);
    while !gate.join("slow.reading").exists() {
        assert!(Instant::now() < deadline, "slow's read never began");
        thread::sleep(Duration::from_millis(20));
    }
    fs::write(run.root.join("other-gate"), "").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while count(&run.log_of("fast-log"), "start dispatch") == 0 {
        assert!(
            Instant::now() < deadline,
            "no Child of fast while slow's read is blocked: {:?}",
            run.log_of("fast-log")
        );
        thread::sleep(Duration::from_millis(20));
    }
    // Only a core free of slow's read can take this up and run fast's probe for it.
    let probes = count(&run.log_of("fast-log"), "start demand");
    let output = check_now(&run.state_root, "fast");

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let deadline = Instant::now() + Duration::from_secs(5);
    while count(&run.log_of("fast-log"), "start demand") <= probes {
        assert!(
            Instant::now() < deadline,
            "no probe of fast while slow's read is blocked: {:?}",
            run.log_of("fast-log")
        );
        thread::sleep(Duration::from_millis(20));
    }
    assert!(gate.join("slow").exists());
    assert_eq!(count(&run.log(), "start demand"), 0, "{:?}", run.log());

    // Stopping does not wait on the read still blocked.
    run.signal_program("TERM");
    let status = run.wait_for_exit(Duration::from_secs(10));
    assert!(status.success(), "{status}");
}

#[cfg(debug_assertions)]
#[test]
fn a_turn_that_expires_while_the_childs_credentials_are_read_is_recorded_once_it_is_live() {
    let gate = scratch_dir("credential-gate-turn");
    fs::create_dir_all(&gate).unwrap();
    let bound = Duration::from_secs(1);
    let mut run = Build {
        work_demand: 2,
        turn_bound: bound.as_secs(),
        hang_first_dispatch: true,
        // The first probe is out while the gate is raised, so only the Child's read is blocked.
        gate_first_probe: true,
        env: vec![("KATABATIC_TEST_CREDENTIAL_GATE", gate.clone())],
        ..Build::default()
    }
    .start("credential-gate-turn");

    run.wait_for("the first probe", |log| count(log, "start demand") >= 1);
    fs::write(gate.join("demo"), "").unwrap();
    run.release_probe();
    thread::sleep(bound + Duration::from_millis(1500));
    assert_eq!(count(&run.log(), "start dispatch"), 0, "{:?}", run.log());
    fs::remove_file(gate.join("demo")).unwrap();

    // Child 1 starts once child 0's turn expires and its read waits at the same gate, so the
    // two reads may end in either order.
    run.wait_for_event_where("turn-expired", |e| e["child"] == 0);
    run.wait_for_event_where("child-started", |e| e["child"] == 0);
}

#[cfg(debug_assertions)]
#[test]
fn a_replacement_does_not_wait_on_a_child_whose_credential_read_finishes_after_it_began() {
    let gate = scratch_dir("credential-gate-replace");
    fs::create_dir_all(&gate).unwrap();
    let mut run = Build {
        work_demand: 2,
        // Long enough that only the give-back, not the bound's expiry, can free the starting turn.
        turn_bound: 60,
        gate_first_probe: true,
        env: vec![("KATABATIC_TEST_CREDENTIAL_GATE", gate.clone())],
        ..Build::default()
    }
    .start("credential-gate-replace");

    run.wait_for("the first probe", |log| count(log, "start demand") >= 1);
    // The probe's own read already marked the gate; only the Child's read may mark it again.
    fs::remove_file(gate.join("demo.reading")).unwrap();
    fs::write(gate.join("demo"), "").unwrap();
    run.release_probe();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !gate.join("demo.reading").exists() {
        assert!(Instant::now() < deadline, "the Child's read never began");
        thread::sleep(Duration::from_millis(20));
    }
    let next = Build::default().lay_down("credential-gate-replace-next");
    apply(&run.state_root, &next);
    run.wait_for_event("began-waiting-to-replace-itself");

    fs::remove_file(gate.join("demo")).unwrap();
    wait_for_replacements(&run, 1);

    assert_eq!(count(&run.log(), "start dispatch"), 0, "{:?}", run.log());
    assert!(run.events_named("child-started").is_empty());
    assert!(run.events_named("turn-expired").is_empty());
    drop(run);
    remove_build(&next);
}

// Whether the refusal is reported hangs on when the read began, not when it returned.
#[cfg(debug_assertions)]
#[test]
fn a_child_whose_credential_read_began_before_the_replacement_is_refused_without_a_report() {
    let gate = scratch_dir("credential-gate-began-before");
    fs::create_dir_all(&gate).unwrap();
    let mut run = Build {
        work_demand: 2,
        turn_bound: 60,
        gate_first_probe: true,
        env: vec![("KATABATIC_TEST_CREDENTIAL_GATE", gate.clone())],
        ..Build::default()
    }
    .start("credential-gate-began-before");

    run.wait_for("the first probe", |log| count(log, "start demand") >= 1);
    fs::remove_file(gate.join("demo.reading")).unwrap();
    fs::write(gate.join("demo"), "").unwrap();
    run.release_probe();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !gate.join("demo.reading").exists() {
        assert!(Instant::now() < deadline, "the Child's read never began");
        thread::sleep(Duration::from_millis(20));
    }
    let next = Build::default().lay_down("credential-gate-began-before-next");
    apply(&run.state_root, &next);
    run.wait_for_event("began-waiting-to-replace-itself");

    fs::remove_file(gate.join("demo")).unwrap();
    wait_for_replacements(&run, 1);

    assert!(run.events_named("child-started").is_empty());
    assert!(
        !run.stderr().contains("asked for after starting stopped"),
        "{}",
        run.stderr()
    );
    drop(run);
    remove_build(&next);
}

#[test]
fn check_now_with_katabatic_not_running_refuses_at_once_and_leaves_no_request() {
    let state_root = scratch_dir("check-now-not-running").join("state");
    fs::create_dir_all(&state_root).unwrap();

    let output = check_now(&state_root, "demo");

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("not running"), "{stderr:?}");
    assert!(!katabatic::requests::path(&state_root).exists());
}

/// Runs `check-now` against a State root whose lock is held, so the command believes Katabatic is
/// running, but where nothing answers: `prepare` lays out the Events database, if any. The bound is
/// the shortest the description allows. Returns the State root and the command's output.
fn check_now_unanswered(
    label: &str,
    prepare: impl FnOnce(&Path),
) -> (PathBuf, std::process::Output) {
    let build = Build {
        requests_max_age: Some(1),
        ..Build::default()
    }
    .lay_down(label);
    let state_root = scratch_dir(label).join("state");
    apply(&state_root, &build);
    prepare(&state_root);
    let _lock = katabatic::lock::acquire(&state_root).unwrap();

    let output = check_now(&state_root, "demo");

    remove_build(&build);
    (state_root, output)
}

#[test]
fn check_now_with_no_events_database_times_out_saying_it_could_not_be_read() {
    let (state_root, output) = check_now_unanswered("check-now-no-database", |_| {});

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let database = state_root.join(katabatic::events_database::FILE_NAME);
    assert!(!database.exists());
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!(
            "katabatic: no answer from Katabatic within 1 seconds (the Events database could \
             not be read: unable to open database file: {})\n",
            database.display()
        )
    );
}

/// Runs `check-now` against a mode 000 Events database that `prepare` has set up beside, and
/// expects the timeout to name its plain path. Skips, saying so, when the process reads past mode
/// 000.
fn check_now_with_a_mode_000_database(label: &str, prepare: fn(&Path)) {
    use std::os::unix::fs::PermissionsExt;

    let (state_root, output) = check_now_unanswered(label, |state_root| {
        let path = state_root.join(katabatic::events_database::FILE_NAME);
        drop(katabatic::events_database::open(&path).unwrap());
        prepare(&path);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    });
    let database = state_root.join(katabatic::events_database::FILE_NAME);
    // Root reads past mode 000, so the database opens and there is nothing to pin.
    let readable = fs::File::open(&database).is_ok();
    fs::set_permissions(&database, fs::Permissions::from_mode(0o600)).unwrap();
    if readable {
        eprintln!("skipped {label}: the process reads past mode 000 (root)");
        return;
    }

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!(
            "katabatic: no answer from Katabatic within 1 seconds (the Events database could \
             not be read: unable to open database file: {})\n",
            database.display()
        )
    );
}

#[test]
fn check_now_with_an_unopenable_events_database_times_out_naming_its_path() {
    check_now_with_a_mode_000_database("check-now-unopenable", |_| {});
}

#[test]
fn check_now_with_an_unopenable_events_database_beside_a_wal_names_its_path() {
    check_now_with_a_mode_000_database("check-now-unopenable-wal", |database| {
        let mut wal = database.as_os_str().to_owned();
        wal.push("-wal");
        fs::write(wal, b"").unwrap();
    });
}

#[test]
fn check_now_with_an_events_database_lacking_the_view_times_out_saying_it_could_not_be_read() {
    let (_, output) = check_now_unanswered("check-now-no-view", |state_root| {
        rusqlite::Connection::open(state_root.join(katabatic::events_database::FILE_NAME))
            .unwrap()
            .execute_batch("CREATE TABLE unrelated (x)")
            .unwrap();
    });

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "katabatic: no answer from Katabatic within 1 seconds \
         (the Events database could not be read: no such table: events_v1)\n"
    );
}

#[test]
fn check_now_with_a_readable_events_database_holding_no_answer_times_out_without_a_reason() {
    let (_, output) = check_now_unanswered("check-now-no-answer", |state_root| {
        let path = state_root.join(katabatic::events_database::FILE_NAME);
        drop(katabatic::events_database::open(&path).unwrap());
    });

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "katabatic: no answer from Katabatic within 1 seconds\n"
    );
}

#[test]
fn check_now_for_a_disabled_project_prints_the_reason_and_exits_non_zero() {
    let run = Build {
        disabled: true,
        ..Build::default()
    }
    .start("check-now-disabled");
    // Nothing is started for a disabled Project, so there is no output to wait for.
    run.wait_for_stop_handler();

    let output = check_now(&run.state_root, "demo");

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("refused: demo is disabled"), "{stderr:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let refused = run.wait_for_stdout_event_where("request-refused", |_| true);
    assert_eq!(refused[0]["reason"], "disabled", "{refused:?}");
}

#[test]
fn check_now_makes_an_idle_project_probe_before_its_interval_is_out_and_says_it_was_accepted() {
    let mut run = Build {
        check_interval: Some(1),
        ..Build::default()
    }
    .start("request-check-now");

    // The command can take over a second to return, so the next probe must be due further
    // off than that and the 3 second window together: an interval of 8 seconds. Growing to it
    // takes most of one wait's bound, so it is waited for in two steps.
    run.wait_for_status("demo's probe interval grown to 4 seconds", |s| {
        s["projects"][0]["probeIntervalSeconds"]
            .as_u64()
            .is_some_and(|seconds| seconds >= 4)
    });
    run.wait_for_status("demo's probe interval grown to 8 seconds", |s| {
        s["projects"][0]["probeIntervalSeconds"]
            .as_u64()
            .is_some_and(|seconds| seconds >= 8)
    });
    let probes = count(&run.log(), "start demand");

    let output = check_now(&run.state_root, "demo");

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.starts_with("Accepted: demo"), "{stdout:?}");
    run.wait_for_within(
        "a probe before the interval is out",
        Duration::from_secs(3),
        |log| count(log, "start demand") > probes,
    );
    assert!(
        katabatic::requests::path(&run.state_root)
            .read_dir()
            .unwrap()
            .next()
            .is_none(),
        "the Request file was left"
    );
}

#[test]
fn a_projects_probe_interval_in_the_status_slows_to_the_ceiling_while_the_pool_is_full_and_returns_to_the_base_once_it_frees()
 {
    let mut run = Build {
        // Two Children fill the Pool of 2. The ceiling is far past the test, so no probe
        // is due while the interval is slowed.
        work_demand: 2,
        host_idle_ceiling: Some(47),
        ..Build::default()
    }
    .start("full-pool-interval");

    run.wait_for("two Children", |log| count(log, "start dispatch") >= 2);
    // The probe after the Pool filled reads Demand, so it is timed one ceiling on.
    let slowed = run.wait_for_status("demo's probe interval at the ceiling", |s| {
        s["projects"][0]["probeIntervalSeconds"] == 47
    });
    assert_eq!(slowed["projects"][0]["name"], "demo", "{slowed}");

    run.release();
    let freed = run.wait_for_status("demo's probe interval back at the base", |s| {
        s["projects"][0]["probeIntervalSeconds"] == 1
    });
    assert_eq!(freed["projects"][0]["name"], "demo", "{freed}");
}

#[test]
fn an_idle_projects_probe_interval_grows_past_the_hosts_ceiling_up_to_its_own_and_no_further() {
    let mut run = Build {
        host_idle_ceiling: Some(2),
        declared: vec![("demo", "probeIdleCeiling", json!(3))],
        ..Build::default()
    }
    .start("idle-own-ceiling");

    let at_own = run.wait_for_status("demo's interval at its own ceiling", |s| {
        s["projects"][0]["probeIntervalSeconds"] == 3
    });
    assert_eq!(at_own["projects"][0]["name"], "demo", "{at_own}");
    // Doubling 2 would give 4: a probe read at the ceiling must not grow it past 3.
    // The core sets no next probe until a reading lands, so a second start from
    // here proves the first one's reading was taken.
    let log = run.wait_for("a probe", |log| count(log, "start demand") >= 1);
    let probes = count(&log, "start demand");
    run.wait_for("a probe read at the ceiling", |log| {
        count(log, "start demand") > probes + 1
    });
    let after = run.status().unwrap();
    assert_eq!(after["projects"][0]["probeIntervalSeconds"], 3, "{after}");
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

    let expired = run.wait_for_event("turn-expired");
    assert_eq!(expired.len(), 1, "{expired:?}");
    assert_eq!(expired[0]["project"], "demo", "{expired:?}");
    assert_eq!(expired[0]["slot"], 0, "{expired:?}");
    assert_eq!(expired[0]["child"], 0, "{expired:?}");
}

#[test]
fn a_child_started_at_the_claim_before_it_takes_the_next_issue() {
    // The pinned launcher passes over an issue a live run holds, so a tracker listing that still
    // shows a claimed issue no longer costs the next Child its one job.
    let src = std::env::var("KATABATIC_SPINDRIFT_SRC").expect(
        "KATABATIC_SPINDRIFT_SRC must name the pinned spindrift source; \
         run the tests inside `nix develop .#ci`",
    );
    let engine =
        fs::read_to_string(Path::new(&src).join("cmd/launcher/internal/waves/engine.go")).unwrap();
    assert!(
        engine.contains("held by a live run in this checkout; passing over"),
        "the pinned spindrift predates jordansmall/spindrift#8707"
    );

    let claim = |issue: &str| {
        format!(
            r#"{{"v":1,"event":"box","issue":"{issue}","phase":"initial","pass_log":"pass-{issue}.log"}}"#
        )
    };
    let bound = Duration::from_secs(20);
    let mut run = Build {
        pool: 2,
        work_demand: 2,
        turn_bound: bound.as_secs(),
        dispatch_runs: Some(json!([
            {
                "STAND_IN_REPORT": format!("{}\n", claim("1")),
                "STAND_IN_WAIT_FOR": "@ROOT@/release",
            },
            {
                // The listing still shows #1, which the launcher passes over before it claims #2.
                "STAND_IN_STDOUT": "    ~~ #1 held by a live run in this checkout; passing over\n",
                "STAND_IN_REPORT": format!("{}\n", claim("2")),
                "STAND_IN_WAIT_FOR": "@ROOT@/release",
            },
        ])),
        ..Build::default()
    }
    .start("start-at-claim");

    let began = Instant::now();
    let log = run.wait_for("the second Child", |log| count(log, "start dispatch") >= 2);
    let waited = began.elapsed();

    let first = log
        .iter()
        .find(|l| l.starts_with("start dispatch"))
        .unwrap();
    let second = log
        .iter()
        .rposition(|l| l.starts_with("start dispatch"))
        .unwrap();
    assert!(
        log[..second].contains(&format!("report {}", pid(first))),
        "the second Child started before the first claimed: {log:?}"
    );
    // Far below the turn bound: the second start follows the claim and waits for nothing.
    assert!(waited < bound / 2, "{waited:?}");

    run.wait_for_event_where("child-claimed", |e| e["issue"] == "1");
    run.wait_for_event_where("child-claimed", |e| e["issue"] == "2");

    fs::write(run.release_path(), "").unwrap();
    for (child, issue) in [(0, "1"), (1, "2")] {
        let ended = &run.wait_for_event_where("child-ended", |e| e["child"] == child)[0];
        assert_eq!(ended["issue"], issue, "{ended:?}");
        assert_ne!(ended["reason"], "nothing-claimed", "{ended:?}");
    }
}

#[test]
fn a_child_that_claims_a_security_source_passes_the_starting_turn_and_publishes_the_source() {
    let claim = r#"{"v":1,"event":"box","chore":"audit","key_kind":"security","phase":"initial"}"#;
    let bound = Duration::from_secs(20);
    let mut run = Build {
        pool: 2,
        work_demand: 2,
        turn_bound: bound.as_secs(),
        dispatch_runs: Some(json!([
            {
                "STAND_IN_REPORT": format!("{claim}\n"),
                "STAND_IN_WAIT_FOR": "@ROOT@/release",
            },
            { "STAND_IN_WAIT_FOR": "@ROOT@/release" },
        ])),
        ..Build::default()
    }
    .start("source-claim-passes-turn");

    let began = Instant::now();
    run.wait_for("the second Child", |log| count(log, "start dispatch") >= 2);
    // Far below the turn bound: only the claim, not the bound's expiry, freed the turn.
    assert!(began.elapsed() < bound / 2, "{:?}", began.elapsed());

    for name in ["child-claimed", "box-started"] {
        let events = run.events_named(name);
        assert_eq!(events.len(), 1, "{name}: {events:?}");
        assert_eq!(events[0]["source"], "audit", "{name}");
        assert!(events[0].get("issue").is_none(), "{name}");
    }
    fs::write(run.release_path(), "").unwrap();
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
fn a_project_held_for_a_missing_credential_is_released_once_the_secrets_file_is_fixed() {
    let mut run = Build {
        work_demand: 1,
        missing_credential: true,
        ..Build::default()
    }
    .start("held");

    let held = run.wait_for_hold("held");
    assert_eq!(held[0]["project"], "demo", "{held:?}");
    assert_eq!(held[0]["cause"], "credentials", "{held:?}");
    assert_eq!(held[0]["need"], json!([["DEMO_TOKEN"]]), "{held:?}");
    assert_eq!(held[0]["files"], json!([]), "{held:?}");

    write_secrets(&run.root.join("secrets"), "OTHER=y\nDEMO_TOKEN=x\n");
    run.wait_for("a Child after the fix", |log| {
        count(log, "start dispatch") >= 1
    });
    let ended = run.wait_for_hold("hold-ended");
    assert_eq!(ended[0]["project"], "demo", "{ended:?}");
    assert_eq!(ended[0]["cause"], "credentials", "{ended:?}");
    assert!(ended[0].get("issues").is_none(), "{ended:?}");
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

    let held = run.wait_for_hold("held");
    assert_eq!(held[0]["cause"], "credentials", "{held:?}");
    assert_eq!(held[0]["need"], json!([["DEMO_TOKEN"]]), "{held:?}");
    assert_eq!(
        held[0]["files"],
        json!([{ "path": run.root.join("secrets"), "problem": "readable-by-other" }]),
        "{held:?}"
    );
    run.assert_no_secret(SECRET);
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

    let held = run.wait_for_hold("held");
    assert_eq!(held[0]["need"], json!([["DEMO_TOKEN"]]), "{held:?}");
    assert_eq!(
        held[0]["files"],
        json!([{ "path": run.root.join("secrets"), "problem": "absent" }]),
        "{held:?}"
    );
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

    let held = run.wait_for_hold("held");
    assert_eq!(held[0]["need"], json!([["DEMO_TOKEN"]]), "{held:?}");
    assert_eq!(
        held[0]["files"],
        json!([{ "path": run.root.join("secrets"), "problem": "unreadable" }]),
        "{held:?}"
    );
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

    let held = run.wait_for_hold("held");
    assert_eq!(
        held[0]["need"],
        json!([["DEMO_TOKEN", "DEMO_KEY"]]),
        "{held:?}"
    );
    assert_eq!(held[0]["files"], json!([]), "{held:?}");
    run.assert_no_secret(SECRET);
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

    let held = run.wait_for_hold("held");
    assert_eq!(
        held[0]["need"],
        json!([["DEMO_TOKEN"], ["OTHER_TOKEN"]]),
        "{held:?}"
    );
    run.assert_no_secret(SECRET);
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

    let held = run.wait_for_hold("held");
    assert_eq!(held[0]["need"], json!([]), "{held:?}");
    assert_eq!(
        held[0]["files"],
        json!([{ "path": run.root.join("secrets"), "problem": "absent" }]),
        "{held:?}"
    );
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

    let held = run.wait_for_hold("held");
    assert_eq!(held[0]["need"], json!([["DEMO_TOKEN"]]), "{held:?}");
    assert_eq!(
        held[0]["files"],
        json!([{ "path": run.root.join("secrets"), "problem": "malformed", "line": 2 }]),
        "{held:?}"
    );
    run.assert_no_secret(SECRET);
    run.assert_no_secret("no equals here");
}

#[test]
fn a_failing_secret_command_holds_with_its_line_and_never_its_output() {
    let run = Build {
        work_demand: 1,
        missing_credential: true,
        secrets: Some((
            format!("OTHER=y\nDEMO_TOKEN_CMD=echo {SECRET}; echo out-{SECRET} >&2; exit 1\n"),
            0o600,
        )),
        ..Build::default()
    }
    .start("command-failed");

    let held = run.wait_for_hold("held");
    assert_eq!(held[0]["need"], json!([]), "{held:?}");
    assert_eq!(
        held[0]["files"],
        json!([{ "path": run.root.join("secrets"), "problem": "command-failed", "line": 2 }]),
        "{held:?}"
    );
    run.assert_no_secret(SECRET);
}

#[test]
fn a_command_that_runs_to_its_time_limit_holds_up_no_other_project() {
    let dir = scratch_dir("command-limit");
    fs::create_dir_all(&dir).unwrap();
    let script = dir.join("slow-command");
    let started = dir.join("started");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\n/bin/echo > {}\nexec /bin/sleep 60\n",
            started.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let mut run = Build {
        project: "slow",
        second_project: Some("fast"),
        // Fast's Demand arrives only once slow's command is running, so its Child starts only then.
        second_probe_gated: true,
        work_demand: 1,
        missing_credential: true,
        secrets: Some((
            format!("OTHER=y\nDEMO_TOKEN_CMD={}\n", script.display()),
            0o600,
        )),
        // Fast declares nothing, so no command runs for it.
        declared: vec![("fast", "credentials", json!([]))],
        ..Build::default()
    }
    .start("command-limit");

    let deadline = Instant::now() + Duration::from_secs(10);
    while !started.exists() {
        assert!(Instant::now() < deadline, "slow's command never began");
        thread::sleep(Duration::from_millis(20));
    }
    let began = Instant::now();
    fs::write(run.root.join("other-gate"), "").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while count(&run.log_of("fast-log"), "start dispatch") == 0 {
        assert!(
            Instant::now() < deadline,
            "no Child of fast while slow's command runs: {:?}",
            run.log_of("fast-log")
        );
        thread::sleep(Duration::from_millis(20));
    }
    let probes = count(&run.log_of("fast-log"), "start demand");
    let output = check_now(&run.state_root, "fast");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let deadline = Instant::now() + Duration::from_secs(5);
    while count(&run.log_of("fast-log"), "start demand") <= probes {
        assert!(
            Instant::now() < deadline,
            "no probe of fast while slow's command runs: {:?}",
            run.log_of("fast-log")
        );
        thread::sleep(Duration::from_millis(20));
    }
    // Both happened before the command's limit, so it was still running.
    assert!(
        began.elapsed() < Duration::from_secs(9),
        "{:?}",
        began.elapsed()
    );
    assert!(run.holds("held").is_empty(), "{:?}", run.holds("held"));

    let deadline = Instant::now() + Duration::from_secs(20);
    let held = loop {
        let held = run.holds("held");
        if !held.is_empty() {
            break held;
        }
        assert!(Instant::now() < deadline, "slow was never held");
        thread::sleep(Duration::from_millis(50));
    };
    let files =
        json!([{ "path": run.root.join("secrets"), "problem": "command-timed-out", "line": 2 }]);
    assert_eq!(held[0]["need"], json!([]), "{held:?}");
    assert_eq!(held[0]["files"], files, "{held:?}");
    let status = loop {
        let status = run.status().unwrap_or_default();
        if !status["projects"].is_null()
            && !status_project(&status, "slow")["held"]
                .as_array()
                .is_some_and(|held| held.iter().all(|c| c["cause"] == "box"))
        {
            break status;
        }
        assert!(Instant::now() < deadline, "no hold in the status file");
        thread::sleep(Duration::from_millis(50));
    };
    let slow = status_project(&status, "slow");
    let in_status: Vec<&Value> = slow["held"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["cause"] != "box")
        .collect();
    assert_eq!(in_status[0]["files"], files, "{status}");
    assert_eq!(count(&run.log(), "start demand"), 0, "{:?}", run.log());

    run.signal_program("TERM");
    let status = run.wait_for_exit(Duration::from_secs(10));
    assert!(status.success(), "{status}");
}

#[test]
fn a_command_failed_hold_ends_by_itself_once_the_command_succeeds() {
    let dir = scratch_dir("command-unlocked");
    fs::create_dir_all(&dir).unwrap();
    let script = dir.join("vault-command");
    let unlocked = dir.join("unlocked");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\n[ -e {} ] || exit 1\necho vault-value\n",
            unlocked.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let mut run = Build {
        pool: 1,
        work_demand: 1,
        missing_credential: true,
        secrets: Some((format!("DEMO_TOKEN_CMD={}\n", script.display()), 0o600)),
        dispatch: Some(json!({ "STAND_IN_RECORD": "@ROOT@/dispatch-record.json" })),
        ..Build::default()
    }
    .start("command-unlocked");

    let held = run.wait_for_hold("held");
    assert_eq!(
        held[0]["files"],
        json!([{ "path": run.root.join("secrets"), "problem": "command-failed", "line": 1 }]),
        "{held:?}"
    );
    assert_eq!(started(&run.log()).count(), 0, "{:?}", run.log());

    fs::write(&unlocked, "").unwrap();
    run.wait_for("a Child once the command succeeds", |log| {
        count(log, "start dispatch") >= 1
    });
    let ended = run.wait_for_hold("hold-ended");
    assert_eq!(ended[0]["project"], "demo", "{ended:?}");
    let record = run.root.join("dispatch-record.json");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !record.exists() {
        assert!(Instant::now() < deadline, "the Child left no record");
        thread::sleep(Duration::from_millis(20));
    }
    let record: Value = serde_json::from_slice(&fs::read(record).unwrap()).unwrap();
    assert_eq!(record["env"]["DEMO_TOKEN"], "vault-value", "{record}");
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

    let held = run.wait_for_hold("held");
    assert_eq!(held[0]["cause"], "credentials", "{held:?}");
    assert_eq!(held[0]["need"], json!([["DEMO_TOKEN"]]), "{held:?}");
    // The refused start is the only one: the hold is known before the Slot is given back. A
    // Child held before it starts has no log to name, so it is never reported as started.
    let started = run.events_named("child-started");
    assert!(started.is_empty(), "{started:?}");
    let not_started = run.events_named("child-not-started");
    assert_eq!(not_started.len(), 1, "{not_started:?}");
    assert_eq!(not_started[0]["why"], "held", "{not_started:?}");
    assert_eq!(not_started[0]["kind"], "work", "{not_started:?}");

    write_secrets(&run.root.join("secrets"), "OTHER=y\nDEMO_TOKEN=x\n");
    run.wait_for("a Child after the fix", |log| {
        count(log, "start dispatch") >= 1
    });
    let ended = run.wait_for_hold("hold-ended");
    assert_eq!(ended[0]["cause"], "credentials", "{ended:?}");
}

#[test]
fn a_child_that_cannot_be_launched_is_reported_and_started_once_the_launcher_is_back() {
    let mut run = Build {
        // One slot: with two, a probe after the first Child's claim may start a second before the
        // count below is read.
        pool: 1,
        work_demand: 1,
        gate_first_probe: true,
        // Failed starts are retried at once and each counts, so keep the Project from backing off
        // before the launcher is put back.
        backing_off_threshold: Some(1_000),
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

    // The Child that could not be launched was never started, so only the later one has a start.
    let failed = run.wait_for_event("child-not-started");
    let failed = &failed[0];
    assert_eq!(failed["why"], "launch-failed", "{failed:?}");
    assert_eq!(failed["project"], "demo", "{failed:?}");
    assert_eq!(failed["kind"], "work", "{failed:?}");
    assert!(
        failed["error"].as_str().is_some_and(|e| !e.is_empty()),
        "{failed:?}"
    );
    let started = run.wait_for_event("child-started");
    assert!(
        started.iter().all(|s| s["child"] != failed["child"]),
        "{failed:?} {started:?}"
    );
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
    assert_eq!(
        run.events_named("stopping").len(),
        1,
        "{:?}",
        run.event_lines()
    );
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

/// Runs the `abort` command against `state_root`, as a user would.
fn abort(state_root: &Path, child: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_katabatic"))
        .args(["abort", child, "--state-root"])
        .arg(state_root)
        .env_clear()
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// A run with a Child of `demo` and one of `other`, both holding their Slots, `demo`'s taking
/// two stop signals to exit; returns the run and `demo`'s Child's durable id.
fn start_two_children(label: &str) -> (Run, String) {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let run = Build {
        pool: 2,
        work_demand: 1,
        signals: Some(Signals::ExitOn(2)),
        second_project: Some("other"),
        second_dispatch: Some(json!({
            "STAND_IN_REPORT": format!("{claim}\n"),
            "STAND_IN_WAIT_FOR": "@ROOT@/release",
            "STAND_IN_SIGNALS": "@ROOT@/other-signals",
            "STAND_IN_HANG": "1",
        })),
        ..Build::default()
    }
    .start(label);
    let started = run.wait_for_event_where("child-started", |e| e["project"] == "demo");
    run.wait_for_event_where("child-started", |e| e["project"] == "other");
    let child_id = started[0]["childId"].as_str().unwrap().to_string();
    (run, child_id)
}

#[test]
fn abort_makes_the_named_child_stop_in_two_steps_and_says_it_was_accepted() {
    let (run, child_id) = start_two_children("abort-command");

    let output = abort(&run.state_root, &child_id);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.starts_with(&format!("Accepted: Child {child_id}")),
        "{stdout:?}"
    );
    let ends = run.wait_for_event_where("child-ended", |e| e["project"] == "demo");
    assert_eq!(ends[0]["stoppedOnRequest"], true, "{ends:?}");
    let log = run.log();
    // Sent back to back, so either may reach the stand-in first: the log can show that each
    // arrived once, not their order.
    let mut signals: Vec<&str> = log
        .iter()
        .filter_map(|l| l.strip_prefix("signal "))
        .map(|l| l.split(' ').next().unwrap())
        .collect();
    signals.sort();
    assert_eq!(signals, ["INT", "TERM"], "{log:?}");
    let other = run.log_of("other-log");
    assert!(!other.iter().any(|l| l.starts_with("signal ")), "{other:?}");
}

/// A `katabatic-dashboard` serving `state_root` on a loopback port of its own, killed on drop.
struct DashboardProcess {
    child: Child,
    serving: String,
}

impl DashboardProcess {
    fn start(state_root: &Path, description: &Path) -> Self {
        use std::io::BufRead;
        let mut child = Command::new(env!("CARGO_BIN_EXE_katabatic-dashboard"))
            .arg("--state-root")
            .arg(state_root)
            .arg("--description")
            .arg(description)
            .args(["--listen", "127.0.0.1:0"])
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let serving = line
            .trim_end()
            .strip_prefix("katabatic-dashboard: serving ")
            .unwrap_or_else(|| panic!("no serving line, got {line:?}"))
            .to_string();
        DashboardProcess { child, serving }
    }

    fn request(&self, raw: &str) -> String {
        use std::io::Read;
        let mut stream = std::net::TcpStream::connect(&self.serving).unwrap();
        stream.write_all(raw.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }
}

impl Drop for DashboardProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The form token the app's page carries for its own requests.
fn page_token(page: &str) -> &str {
    page.split_once("<meta name=\"katabatic-token\" content=\"")
        .unwrap_or_else(|| panic!("no token in {page}"))
        .1
        .split_once('"')
        .unwrap()
        .0
}

#[test]
fn an_abort_posted_to_the_dashboard_makes_the_named_child_stop_as_the_command_does() {
    let (run, child_id) = start_two_children("abort-dashboard");
    let mut description: Value =
        serde_json::from_slice(&fs::read(run.root.join("description.json")).unwrap()).unwrap();
    description["host"]["dashboard"]["actions"]["enable"] = json!(true);
    let description_path = run.root.join("dashboard-description.json");
    fs::write(&description_path, serde_json::to_vec(&description).unwrap()).unwrap();
    let dashboard = DashboardProcess::start(&run.state_root, &description_path);
    // The abort finds the Child only once it is recorded as running, after its child-started
    // event; Live names it from then on.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let live = dashboard.request(&format!(
            "GET /api/v0/live HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
            dashboard.serving
        ));
        if live.contains(&format!("\"{child_id}\"")) {
            break;
        }
        assert!(Instant::now() < deadline, "no running {child_id} in {live}");
        thread::sleep(Duration::from_millis(20));
    }
    let page = dashboard.request(&format!(
        "GET / HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        dashboard.serving
    ));
    let token = page_token(&page);
    let body = format!("{{\"child\":\"{child_id}\"}}");

    let response = dashboard.request(&format!(
        "POST /api/v0/abort HTTP/1.1\r\nHost: {0}\r\nOrigin: http://{0}\r\nX-Katabatic-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {1}\r\nConnection: close\r\n\r\n{body}",
        dashboard.serving,
        body.len()
    ));

    assert!(response.starts_with("HTTP/1.1 202"), "{response}");
    let ends = run.wait_for_event_where("child-ended", |e| e["project"] == "demo");
    assert_eq!(ends[0]["stoppedOnRequest"], true, "{ends:?}");
    let log = run.log();
    let mut signals: Vec<&str> = log
        .iter()
        .filter_map(|l| l.strip_prefix("signal "))
        .map(|l| l.split(' ').next().unwrap())
        .collect();
    signals.sort();
    assert_eq!(signals, ["INT", "TERM"], "{log:?}");
    let other = run.log_of("other-log");
    assert!(!other.iter().any(|l| l.starts_with("signal ")), "{other:?}");
    let accepted = run.wait_for_event_where("request-accepted", |e| e["kind"] == "abort");
    assert_eq!(accepted[0]["target"], child_id, "{accepted:?}");
    assert_eq!(
        accepted[0]["origin"],
        json!({ "via": "dashboard" }),
        "{accepted:?}"
    );
}

#[test]
fn a_pause_posted_to_the_dashboard_holds_the_project_as_the_command_does_with_origin_dashboard() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete"}"#;
    let held = |until: &str| {
        json!({
            "STAND_IN_REPORT": format!("{claim}\n"),
            "STAND_IN_WAIT_FOR": format!("@ROOT@/{until}"),
            "STAND_IN_REPORT_AFTER": format!("{settled}\n"),
        })
    };
    let run = Build {
        pool: 2,
        work_demand: 6,
        dispatch_runs: Some(json!([held("release"), held("release"), held("never")])),
        second_project: Some("other"),
        second_work_demand: 6,
        // Demo fills the Pool before the other Project has any Demand.
        second_probe_gated: true,
        second_dispatch: Some(held("other-release")),
        host_idle_ceiling: Some(PROBE_BASE_INTERVAL_SECS),
        ..Build::default()
    }
    .start("pause-dashboard");
    let mut description: Value =
        serde_json::from_slice(&fs::read(run.root.join("description.json")).unwrap()).unwrap();
    description["host"]["dashboard"]["actions"]["enable"] = json!(true);
    let description_path = run.root.join("dashboard-description.json");
    fs::write(&description_path, serde_json::to_vec(&description).unwrap()).unwrap();
    let dashboard = DashboardProcess::start(&run.state_root, &description_path);
    let starts = |log: Vec<String>| {
        log.iter()
            .filter(|l| l.starts_with("start dispatch"))
            .count()
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while starts(run.log()) < 2 {
        assert!(Instant::now() < deadline, "{:?}", run.log());
        thread::sleep(Duration::from_millis(20));
    }
    let page = dashboard.request(&format!(
        "GET / HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        dashboard.serving
    ));
    let token = page_token(&page);
    let body = "{\"project\":\"demo\"}";

    let response = dashboard.request(&format!(
        "POST /api/v0/pause HTTP/1.1\r\nHost: {0}\r\nOrigin: http://{0}\r\nX-Katabatic-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {1}\r\nConnection: close\r\n\r\n{body}",
        dashboard.serving,
        body.len()
    ));

    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let paused = run.wait_for_event("paused");
    assert_eq!(paused[0]["project"], "demo", "{paused:?}");
    assert_eq!(
        paused[0]["origin"],
        json!({ "via": "dashboard" }),
        "{paused:?}"
    );
    assert!(katabatic::pauses::path(&run.state_root, "demo").exists());
    // The freed Slots go to the other Project, not back to the paused one.
    fs::write(run.root.join("other-gate"), "").unwrap();
    run.release();
    let deadline = Instant::now() + Duration::from_secs(20);
    while starts(run.log_of("other-log")) < 1 {
        assert!(Instant::now() < deadline, "{:?}", run.log_of("other-log"));
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(starts(run.log()), 2, "{:?}", run.log());
}

#[test]
fn abort_for_a_child_that_has_ended_is_refused_and_exits_non_zero() {
    let (run, child_id) = start_two_children("abort-ended");
    assert_eq!(abort(&run.state_root, &child_id).status.code(), Some(0));
    run.wait_for_event_where("child-ended", |e| e["project"] == "demo");

    let output = abort(&run.state_root, &child_id);

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("refused: no running Child"), "{stderr:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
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

/// Starts a program that gets a Child claimed, then kills the program with SIGKILL and returns
/// it with the Child's pid, so its State root holds a Child an earlier Katabatic left running.
fn leave_a_child_behind(label: &str, signals: Signals, abort_wait: u64) -> (Run, String) {
    let mut first = Build {
        pool: 1,
        work_demand: 3,
        signals: Some(signals),
        abort_wait,
        ..Build::default()
    }
    .start(label);
    let log = first.wait_for("the Child's claim", |log| {
        log.iter()
            .position(|l| l.starts_with("start dispatch"))
            .is_some_and(|i| log[i..].iter().any(|l| l.starts_with("report ")))
    });
    let child = pid(log
        .iter()
        .find(|l| l.starts_with("start dispatch"))
        .unwrap())
    .to_string();
    // The record is written, and then given its issue, before this event: a kill sooner leaves
    // no record or one without the issue.
    first.wait_for_event("child-claimed");
    first.program.kill().unwrap();
    first.program.wait().unwrap();
    (first, child)
}

#[test]
fn a_restart_drains_then_aborts_a_child_left_running_and_starts_nothing_until_it_exits() {
    let (first, child) = leave_a_child_behind("left-running", Signals::ExitOn(2), 5);
    let mut second = Build {
        pool: 1,
        work_demand: 3,
        state_root: Some(first.state_root.clone()),
        ..Build::default()
    }
    .start("left-running-restart");
    let began = Instant::now();

    second.wait_for("a probe", |log| count(log, "start demand") > 0);
    let status = second.wait_for_status("the first status", |_| true);
    assert_eq!(status["leftovers"], json!([]), "{status}");
    // No probe is started before the wait ends, so the Child had exited by the first one.
    let left = first.log();
    let ends: Vec<&String> = left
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
        "{left:?}"
    );
    let asked = second.events_named("leftover-child-asked-to-stop");
    assert_eq!(asked.len(), 1, "{:?}", second.event_lines());
    assert_eq!(asked[0]["project"], "demo");
    assert_eq!(asked[0]["issue"], "1");
    let ended = second.events_named("leftover-child-ended");
    assert_eq!(ended.len(), 1, "{:?}", second.event_lines());
    assert_eq!(ended[0]["project"], "demo");
    assert_eq!(ended[0]["issue"], "1");
    let started = first.events_named("child-started");
    assert_eq!(asked[0]["childLog"], started[0]["childLog"]);
    assert_eq!(ended[0]["childLog"], started[0]["childLog"]);
    // Asked to stop closes the row; the later ended finds it closed and leaves it.
    // `leftover-child-ended` alone closing a row needs the Child to end between the liveness check
    // and the signal, which a stand-in cannot stage; tests/events_database.rs covers it.
    let child_id = started[0]["childId"].as_str().unwrap();
    assert_eq!(second.child_column(child_id, "state").unwrap(), "ended");
    assert_eq!(
        second.child_column(child_id, "ended_by").unwrap(),
        "leftover"
    );
    assert_eq!(
        second.child_column(child_id, "ended_at").unwrap(),
        asked[0]["at"].as_str().unwrap()
    );
    // The abort wait is 5s: starting follows the Child's exit, not the end of the wait.
    assert!(
        began.elapsed() < Duration::from_secs(4),
        "{:?}",
        began.elapsed()
    );
    // A status written after the Children started never shows the exited Child as a leftover.
    let later = second.wait_for_status("a running Child", |s| {
        s["projects"][0]["running"].as_u64().unwrap_or(0) > 0
    });
    assert_eq!(later["leftovers"], json!([]), "{later}");
}

#[test]
fn a_child_that_outlasts_the_abort_wait_keeps_its_slot_untouched_until_it_is_gone() {
    let (first, child) = leave_a_child_behind("left-stubborn", Signals::Ignored, 1);
    let left_by = first.root.canonicalize().unwrap();
    let mut second = Build {
        pool: 1,
        work_demand: 3,
        abort_wait: 1,
        state_root: Some(first.state_root.clone()),
        ..Build::default()
    }
    .start("left-stubborn-restart");
    let began = Instant::now();

    second.wait_for("a probe", |log| count(log, "start demand") > 0);
    assert!(
        began.elapsed() >= Duration::from_millis(700),
        "went on before the abort wait: {:?}",
        began.elapsed()
    );
    thread::sleep(Duration::from_millis(500));
    assert_eq!(
        count(&second.log(), "start dispatch"),
        0,
        "{:?}",
        second.log()
    );
    assert!(second.events_named("leftover-child-ended").is_empty());
    let status = second.wait_for_status("the leftover", |s| s["leftovers"] != json!([]));
    let leftovers = status["leftovers"].as_array().unwrap();
    assert_eq!(leftovers.len(), 1, "{status}");
    let leftover = &leftovers[0];
    assert_eq!(leftover["project"], "demo", "{status}");
    assert_eq!(leftover["issue"], "1", "{status}");
    assert_eq!(leftover["state"], "asked-to-stop", "{status}");
    let asked = second.events_named("leftover-child-asked-to-stop");
    assert_eq!(leftover["child"], asked[0]["child"], "{status}");
    let held = &status["pool"]["slots"][leftover["slot"].as_u64().unwrap() as usize];
    assert_eq!(held["state"], "busy", "{status}");
    assert_eq!(held["project"], "demo", "{status}");
    assert_eq!(held["child"], leftover["child"], "{status}");
    assert_eq!(
        status["projects"][0]["olderBuildChildren"],
        json!([{
            "child": leftover["child"],
            "slot": leftover["slot"],
            "build": left_by.to_str().unwrap(),
        }]),
        "{status}"
    );
    assert_ne!(
        status["katabatic"]["build"],
        json!(left_by.to_str().unwrap()),
        "{status}"
    );

    // One check interval (1s) plus the time to start a Child.
    let bound = Duration::from_secs(1) + Duration::from_secs(1);
    assert_eq!(
        unsafe { libc::kill(child.parse().unwrap(), libc::SIGKILL) },
        0
    );
    second.wait_for_within("the next Child", bound, |log| {
        count(log, "start dispatch") > 0
    });
    let ended = second.events_named("leftover-child-ended");
    assert_eq!(ended.len(), 1, "{:?}", second.event_lines());
    assert_eq!(ended[0]["project"], "demo");
    assert_eq!(ended[0]["issue"], "1");
    let gone = second.wait_for_status("the leftover gone", |s| s["leftovers"] == json!([]));
    assert_eq!(
        gone["projects"][0]["olderBuildChildren"],
        json!([]),
        "{gone}"
    );

    let signals: Vec<String> = first
        .log()
        .into_iter()
        .filter(|l| l.starts_with("signal ") && l.ends_with(&format!(" {child}")))
        .collect();
    assert_eq!(
        signals,
        [
            format!("signal TERM {child}"),
            format!("signal INT {child}")
        ]
    );
}

#[test]
fn a_leftover_security_child_names_its_source_in_the_status() {
    let held = || {
        Some(json!({
            "STAND_IN_REPORT": r#"{"v":1,"event":"box","chore":"osv","key_kind":"security","phase":"initial"}"#.to_string() + "\n",
            "STAND_IN_SIGNALS": "@ROOT@/signals",
            "STAND_IN_HANG": "1",
        }))
    };
    let mut first = Build {
        pool: 1,
        security_sources: vec!["osv"],
        security: held(),
        ..Build::default()
    }
    .start("left-security");
    first.wait_for_event("child-claimed");
    first.program.kill().unwrap();
    first.program.wait().unwrap();
    let second = Build {
        pool: 1,
        abort_wait: 1,
        security_sources: vec!["osv"],
        security: held(),
        state_root: Some(first.state_root.clone()),
        ..Build::default()
    }
    .start("left-security-restart");

    let status = second.wait_for_status("the leftover", |s| s["leftovers"] != json!([]));
    let leftover = &status["leftovers"][0];
    assert_eq!(leftover["source"], "osv", "{status}");
    assert_eq!(leftover["issue"], Value::Null, "{status}");
    let log = first.log();
    let child = pid(log
        .iter()
        .find(|l| l.starts_with("start security"))
        .unwrap());
    assert_eq!(
        unsafe { libc::kill(child.parse().unwrap(), libc::SIGKILL) },
        0
    );
}

#[test]
fn the_build_of_a_leftover_child_stays_rooted_until_the_leftover_is_gone() {
    let (first, child) = leave_a_child_behind("left-rooted", Signals::Ignored, 1);
    let left_by = first.root.canonicalize().unwrap();
    let second = Build {
        pool: 1,
        work_demand: 3,
        abort_wait: 1,
        state_root: Some(first.state_root.clone()),
        ..Build::default()
    }
    .start("left-rooted-restart");

    wait_for_rooted_builds(&second, &[left_by]);
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(rooted_builds(&second.state_root).len(), 1);
    assert_eq!(
        unsafe { libc::kill(child.parse().unwrap(), libc::SIGKILL) },
        0
    );
    wait_for_rooted_builds(&second, &[]);
}

#[test]
fn a_leftover_with_no_identity_gets_one_written_back_and_its_events_carry_it() {
    let (first, child) = leave_a_child_behind("left-no-id", Signals::Ignored, 1);
    let children = first.state_root.join("children");
    let files: Vec<PathBuf> = fs::read_dir(&children)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(files.len(), 1, "{files:?}");
    let mut record: Value = serde_json::from_slice(&fs::read(&files[0]).unwrap()).unwrap();
    assert!(record.as_object_mut().unwrap().remove("child_id").is_some());
    fs::write(&files[0], serde_json::to_vec(&record).unwrap()).unwrap();

    let second = Build {
        pool: 1,
        work_demand: 3,
        abort_wait: 1,
        state_root: Some(first.state_root.clone()),
        ..Build::default()
    }
    .start("left-no-id-restart");
    let asked = second.wait_for_event("leftover-child-asked-to-stop")[0].clone();
    let minted = asked["childId"].as_str().expect("an identity on the event");
    assert_eq!(&minted[14..15], "7", "{minted}");

    let kept: Value = serde_json::from_slice(&fs::read(&files[0]).unwrap()).unwrap();
    assert_eq!(kept["child_id"], minted, "{kept}");
    assert_eq!(
        unsafe { libc::kill(child.parse().unwrap(), libc::SIGKILL) },
        0
    );
    let ended = &second.wait_for_event("leftover-child-ended")[0];
    assert_eq!(ended["childId"], minted, "{ended:?}");
}

#[test]
fn a_child_that_outlasts_the_abort_wait_takes_one_of_two_slots() {
    let (first, child) = leave_a_child_behind("left-one-of-two", Signals::Ignored, 1);
    let mut second = Build {
        pool: 2,
        work_demand: 3,
        abort_wait: 1,
        state_root: Some(first.state_root.clone()),
        ..Build::default()
    }
    .start("left-one-of-two-restart");

    second.wait_for("the one new Child", |log| count(log, "start dispatch") > 0);
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(
        count(&second.log(), "start dispatch"),
        1,
        "{:?}",
        second.log()
    );
    assert!(second.events_named("leftover-child-ended").is_empty());
    assert_eq!(
        unsafe { libc::kill(child.parse().unwrap(), libc::SIGKILL) },
        0
    );
}

#[test]
fn a_leftover_child_that_ends_while_the_program_stops_still_loses_its_record() {
    let (first, leftover) = leave_a_child_behind("left-ends-in-stop", Signals::Ignored, 1);
    let mut second = Build {
        pool: 2,
        work_demand: 3,
        // The new Child ends on the abort, which only the program's second stop signal sends:
        // the program stays in its stop for as long as the test wants.
        signals: Some(Signals::ExitOn(2)),
        abort_wait: 1,
        state_root: Some(first.state_root.clone()),
        ..Build::default()
    }
    .start("left-ends-in-stop-restart");
    let log = second.wait_for("the new Child's claim", |log| {
        log.iter()
            .position(|l| l.starts_with("start dispatch"))
            .is_some_and(|i| log[i..].iter().any(|l| l.starts_with("report ")))
    });
    let own = pid(log
        .iter()
        .find(|l| l.starts_with("start dispatch"))
        .unwrap())
    .to_string();
    second.signal_program("TERM");
    second.wait_for("the drain", |log| {
        log.contains(&format!("signal TERM {own}"))
    });

    assert_eq!(
        unsafe { libc::kill(leftover.parse().unwrap(), libc::SIGKILL) },
        0
    );
    let ended = second.wait_for_event("leftover-child-ended");
    assert!(second.program.try_wait().unwrap().is_none());
    second.signal_program("TERM");
    let status = second.wait_for_exit(Duration::from_secs(10));
    assert!(status.success(), "{status}");

    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0]["project"], "demo");
    assert_eq!(ended[0]["issue"], "1");
    let child_id = first.events_named("child-started")[0]["childId"]
        .as_str()
        .unwrap()
        .to_string();
    // Closed by the ask; the ended that follows leaves the row alone.
    let asked = second.events_named("leftover-child-asked-to-stop");
    assert_eq!(second.child_column(&child_id, "state").unwrap(), "ended");
    assert_eq!(
        second.child_column(&child_id, "ended_by").unwrap(),
        "leftover"
    );
    assert_eq!(
        second.child_column(&child_id, "ended_at").unwrap(),
        asked[0]["at"].as_str().unwrap()
    );
    assert_eq!(
        second.events_named("leftover-child-ended").len(),
        1,
        "{:?}",
        second.event_lines()
    );
    assert!(second.log().contains(&format!("exit {own}")));

    let asked_before = second.events_named("leftover-child-asked-to-stop").len();
    let mut third = Build {
        pool: 1,
        state_root: Some(first.state_root.clone()),
        ..Build::default()
    }
    .start("left-ends-in-stop-third");
    third.wait_for("a probe", |log| count(log, "start demand") > 0);
    assert_eq!(
        third.events_named("leftover-child-asked-to-stop").len(),
        asked_before,
        "{:?}",
        third.event_lines()
    );
    // A record left behind would be found by the third's start with its Child already gone.
    assert!(
        third.events_named("leftover-child-gone").is_empty(),
        "{:?}",
        third.event_lines()
    );
    assert_eq!(third.events_named("leftover-child-ended").len(), 1);
}

#[test]
fn a_leftover_child_that_ends_never_puts_its_project_into_backing_off() {
    let (first, child) = leave_a_child_behind("left-not-failed", Signals::Ignored, 1);
    let mut second = Build {
        pool: 1,
        work_demand: 3,
        abort_wait: 1,
        backing_off_threshold: Some(1),
        state_root: Some(first.state_root.clone()),
        ..Build::default()
    }
    .start("left-not-failed-restart");
    second.wait_for("a probe", |log| count(log, "start demand") > 0);
    assert_eq!(
        unsafe { libc::kill(child.parse().unwrap(), libc::SIGKILL) },
        0
    );

    second.wait_for_within("the next Child", Duration::from_secs(4), |log| {
        count(log, "start dispatch") > 0
    });

    assert_eq!(second.events_named("leftover-child-ended").len(), 1);
    assert!(
        second.events_named("backing-off").is_empty(),
        "{:?}",
        second.event_lines()
    );
}

#[test]
fn a_program_holding_a_leftover_child_replaces_itself_only_once_it_is_gone() {
    let (first, child) = leave_a_child_behind("left-then-replaced", Signals::Ignored, 1);
    let mut second = Build {
        pool: 1,
        work_demand: 3,
        abort_wait: 1,
        check_interval: Some(1),
        state_root: Some(first.state_root.clone()),
        ..Build::default()
    }
    .start("left-then-replaced-restart");
    second.wait_for("a probe", |log| count(log, "start demand") > 0);
    let next = Build::default().lay_down("left-then-replaced-next");
    apply(&second.state_root, &next);
    second.wait_for_event("began-waiting-to-replace-itself");

    // Several check intervals (one second each) with the leftover still alive.
    thread::sleep(Duration::from_millis(3500));

    assert!(second.events_named("replaced").is_empty());
    assert!(second.program.try_wait().unwrap().is_none());
    assert_eq!(
        unsafe { libc::kill(child.parse().unwrap(), libc::SIGKILL) },
        0
    );
    let replaced = second.wait_for_event("replaced");

    assert_eq!(replaced.len(), 1, "{replaced:?}");
    assert_eq!(second.events_named("leftover-child-ended").len(), 1);
    drop(second);
    remove_build(&next);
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
fn the_status_file_shows_the_external_blockers_as_they_stand_and_the_count_held_on_the_route() {
    let one = json!([{"issue":"7","blocker":"other/repo#5","state":"open"}]);
    let two = json!([
        {"issue":"7","blocker":"other/repo#5","state":"open"},
        {"issue":"8","blocker":"other/repo#6","state":"unreadable","error":"tracker said no"}
    ]);
    let steps = [
        (json!([]), 0),
        (one.clone(), 2),
        (one, 3),
        (two, 3),
        (json!([]), 0),
    ];
    // Each answer waits for its own gate, so the test sees every status in turn.
    let runs: Vec<serde_json::Value> = steps
        .iter()
        .enumerate()
        .map(|(n, (held, on_route))| {
            let answer = format!(
                r#"{{"v":1,"kinds":{{"work":{{"ready":1,"held_on_route":{on_route},"held":{held}}},"research":{{"ready":0}},"recover":{{"ready":0}}}},"error":null}}"#
            );
            json!({
                "STAND_IN_STDOUT": format!("{answer}\n"),
                "STAND_IN_STDOUT_WAIT_FOR": format!("@ROOT@/gate-{n}"),
            })
        })
        .collect();
    let run = Build {
        probe_runs: Some(json!(runs)),
        // The ceiling at the base keeps probes coming once the Pool is full.
        host_idle_ceiling: Some(PROBE_BASE_INTERVAL_SECS),
        ..Build::default()
    }
    .start("status-blockers");

    for (n, (held, on_route)) in steps.iter().enumerate() {
        fs::write(run.root.join(format!("gate-{n}")), "").unwrap();
        let status = run.wait_for_status("the scripted blockers", |s| {
            s["projects"][0]["externalBlockers"] == *held
                && s["projects"][0]["heldOnRoute"] == *on_route
        });
        assert_eq!(status["schema"], 1, "{status}");
    }
}

#[test]
fn an_external_blocker_names_the_configured_project_that_owns_it_when_one_does() {
    let held = json!([
        {"issue":"7","blocker":"example/other#7","state":"open"},
        {"issue":"8","blocker":"example/nobody#3","state":"open"},
        {"issue":"9","blocker":"example/nobody#4","state":"unreadable","error":"tracker said no"}
    ]);
    let answer = format!(
        r#"{{"v":1,"kinds":{{"work":{{"ready":0,"held":{held}}},"research":{{"ready":0}},"recover":{{"ready":0}}}},"error":null}}"#
    );
    let run = Build {
        probe: Some(json!({ "STAND_IN_STDOUT": format!("{answer}\n") })),
        second_project: Some("other"),
        ..Build::default()
    }
    .start("blocker-owner");

    let expected = json!([
        {"issue":"7","blocker":"example/other#7","state":"open","project":"other"},
        {"issue":"8","blocker":"example/nobody#3","state":"open"},
        {"issue":"9","blocker":"example/nobody#4","state":"unreadable","error":"tracker said no"}
    ]);
    let status = run.wait_for_status("the owned blocker", |s| {
        s["projects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "demo" && p["externalBlockers"] == expected)
    });
    let demo = run.wait_for_event_where("external-blockers-changed", |e| e["project"] == "demo");
    assert_eq!(demo.len(), 1, "{demo:?}");
    assert_eq!(demo[0]["issues"], expected, "{status}");
}

#[test]
fn a_probe_that_fails_is_reported_with_its_cause_and_the_output_it_kept() {
    let run = Build {
        probe: Some(json!({ "STAND_IN_STDOUT": "no counts here\n", "STAND_IN_EXIT": "3" })),
        ..Build::default()
    }
    .start("probe-failed");

    let failed = run.wait_for_event("probe-failed");
    assert_eq!(failed[0]["project"], "demo", "{failed:?}");
    assert_eq!(failed[0]["cause"], "exited", "{failed:?}");
    assert_eq!(failed[0]["code"], 3, "{failed:?}");
    assert!(failed[0].get("class").is_none(), "{failed:?}");
    let kept = failed[0]["output"].as_str().unwrap();
    assert_eq!(
        fs::read_to_string(kept).unwrap().trim_end(),
        "no counts here"
    );
    assert!(run.stderr().is_empty(), "{:?}", run.stderr());
}

#[test]
fn a_failed_probe_keeps_its_output_and_an_answer_reports_the_recovery() {
    let failing = json!({ "STAND_IN_STDOUT": "no counts here\n", "STAND_IN_EXIT": "3" });
    let answer = r#"{"v":1,"kinds":{"work":{"ready":0},"research":{"ready":0},"recover":{"ready":0}},"error":null}"#;
    let mut run = Build {
        probe_runs: Some(json!([
            failing,
            failing,
            failing,
            { "STAND_IN_STDOUT": format!("{answer}\n") },
        ])),
        ..Build::default()
    }
    .start("probe-recovers");

    let recovered = run.wait_for_event("probe-recovered");
    assert_eq!(recovered[0]["project"], "demo", "{recovered:?}");
    // The answer is the first reading, so it changes the Demand: the Program must tell the core
    // the probe answered before the reading, or the core writes these the other way round.
    run.wait_for_event("demand-changed");
    let order: Vec<String> = run
        .events()
        .iter()
        .filter_map(|e| e["event"].as_str())
        .filter(|name| ["probe-recovered", "demand-changed"].contains(name))
        .take(2)
        .map(str::to_owned)
        .collect();
    assert_eq!(order, ["probe-recovered", "demand-changed"]);
    // A fifth start means the fourth probe, which answered, has finished, so it is not mid-run
    // with a file.
    run.wait_for("a fifth probe", |log| count(log, "start demand") >= 5);
    let failed = run.events_named("probe-failed");
    let kept = failed[0]["output"].as_str().unwrap();
    assert!(Path::new(kept).exists(), "{kept}");
    // The Runtime check and the Box build draw from the probes' sequence and keep their logs. The
    // Box build waits for the check to pass, so a probe can fall due between them: the probes'
    // sequences are those from the first probe's on that no other kept log holds. The first three
    // failed and keep a file each; the fourth answered and has finished (the fifth has started),
    // so it must leave none. The fifth may still be mid-run, so it is skipped.
    let kept_logs: Vec<(bool, u64)> = fs::read_dir(Path::new(kept).parent().unwrap())
        .unwrap()
        .filter_map(|entry| {
            let name = entry.unwrap().file_name().into_string().unwrap();
            let rest = name.strip_prefix("katabatic-")?.strip_suffix(".log")?;
            let sequence = rest.rsplit('-').next()?.parse().ok()?;
            Some((rest.starts_with("demand-"), sequence))
        })
        .collect();
    let first = kept_logs
        .iter()
        .filter(|(demand, _)| *demand)
        .map(|(_, sequence)| *sequence)
        .min()
        .expect("no probe kept a file");
    let probes: Vec<u64> = (first..)
        .filter(|sequence| !kept_logs.contains(&(false, *sequence)))
        .take(4)
        .collect();
    let mut sequences: Vec<u64> = kept_logs
        .iter()
        .filter(|(demand, sequence)| *demand && probes.contains(sequence))
        .map(|(_, sequence)| *sequence)
        .collect();
    sequences.sort_unstable();
    assert_eq!(
        sequences,
        probes[..3],
        "an answering probe left output behind"
    );
}

/// When each of the first `n` probes began, as seen by polling the stand-in's log.
fn probe_times(run: &mut Run, n: usize) -> Vec<Instant> {
    let mut times = Vec::new();
    for wanted in 1..=n {
        run.wait_for("the next probe", |log| count(log, "start demand") >= wanted);
        times.push(Instant::now());
    }
    times
}

#[test]
fn a_failing_probe_is_retried_after_longer_waits() {
    // The base interval is one second, so the core waits one second, then two.
    let mut run = Build {
        probe: Some(json!({ "STAND_IN_STDOUT": "no counts here\n", "STAND_IN_EXIT": "3" })),
        ..Build::default()
    }
    .start("probe-backoff");

    let times = probe_times(&mut run, 3);
    let (first, second) = (times[1] - times[0], times[2] - times[1]);
    assert!(
        second > first + Duration::from_millis(500),
        "{first:?} then {second:?}"
    );
}

#[test]
fn a_rate_limited_probe_is_asked_again_when_its_limit_resets() {
    let reset_at = SystemTime::now() + Duration::from_secs(5);
    let reset = katabatic::events::rfc3339(reset_at).unwrap();
    let record =
        format!(r#"{{"v":1,"kinds":null,"error":{{"class":"rate_limited","reset":"{reset}"}}}}"#);
    let mut run = Build {
        probe: Some(json!({ "STAND_IN_STDOUT": format!("{record}\n"), "STAND_IN_EXIT": "4" })),
        ..Build::default()
    }
    .start("probe-reset");

    // Timed against the reset rather than the first probe, so a slow start cannot shorten it.
    // The reset drops its fraction, hence the second of slack; the failure interval alone
    // would ask again about one second after the first probe.
    let times = probe_times(&mut run, 2);
    let asked = SystemTime::now() - times[1].elapsed();
    assert!(
        asked + Duration::from_secs(1) >= reset_at,
        "asked {:?} before the reset",
        reset_at.duration_since(asked).unwrap_or_default()
    );
}

#[test]
fn a_probe_that_exits_with_an_error_record_is_reported_with_its_class_and_message() {
    let record = r#"{"v":1,"kinds":null,"error":{"class":"git-identity","message":"no git name","reset":null}}"#;
    let run = Build {
        probe: Some(json!({ "STAND_IN_STDOUT": format!("{record}\n"), "STAND_IN_EXIT": "3" })),
        ..Build::default()
    }
    .start("probe-error-record");

    let failed = run.wait_for_event("probe-failed");
    assert_eq!(failed[0]["cause"], "exited", "{failed:?}");
    assert_eq!(failed[0]["code"], 3, "{failed:?}");
    assert_eq!(failed[0]["class"], "git-identity", "{failed:?}");
    assert_eq!(failed[0]["message"], "no git name", "{failed:?}");
    let kept = failed[0]["output"].as_str().unwrap();
    assert!(fs::read_to_string(kept).unwrap().contains("no git name"));
}

#[test]
fn a_launcher_message_with_control_characters_stays_on_one_clipped_event() {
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

    let failed = run.wait_for_event("probe-failed");
    let message = failed[0]["message"].as_str().unwrap();
    assert!(message.starts_with(r"a\nb\u{1b}[31mcz"), "{message:?}");
    assert!(failed[0]["output"].is_string(), "{failed:?}");
    let line = run
        .event_lines()
        .into_iter()
        .find(|l| l.contains(r#""event":"probe-failed""#))
        .unwrap();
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

    let limited = run.wait_for_event("probe-rate-limited");
    assert_eq!(limited[0]["project"], "demo", "{limited:?}");
    assert_eq!(limited[0]["reset"], "2026-12-21T10:00:00Z", "{limited:?}");
    let kept = limited[0]["output"].as_str().unwrap();
    assert!(fs::read_to_string(kept).unwrap().contains("rate_limited"));
    assert!(run.events_named("probe-failed").is_empty());
}

#[test]
fn a_probe_output_path_with_a_space_in_it_is_the_absolute_path_unchanged() {
    let run = Build {
        probe: Some(json!({ "STAND_IN_STDOUT": "x\n", "STAND_IN_EXIT": "3" })),
        ..Build::default()
    }
    .start("a path with spaces");

    let failed = run.wait_for_event("probe-failed");
    let kept = PathBuf::from(failed[0]["output"].as_str().unwrap());
    assert!(kept.is_absolute(), "{kept:?}");
    assert!(kept.to_string_lossy().contains(' '), "{kept:?}");
    assert!(kept.exists(), "{kept:?}");
}

#[test]
fn child_started_names_the_child_log_and_the_file_exists_by_then() {
    let run = Build {
        work_demand: 1,
        ..Build::default()
    }
    .start("child-log");

    let started = run.wait_for_event("child-started");
    let log = started[0]["childLog"].as_str().unwrap();
    assert!(Path::new(log).is_absolute(), "{started:?}");
    assert!(Path::new(log).is_file(), "{started:?}");
}

#[test]
fn child_started_carries_the_projects_pin_and_version_and_the_configurations_revision() {
    let revision = "fedcba9876543210fedcba9876543210fedcba98";
    let run = Build {
        work_demand: 1,
        revision: Some(revision),
        model_acct: Some("team-a"),
        ..Build::default()
    }
    .start("child-provenance");

    let started = &run.wait_for_event("child-started")[0];
    assert_eq!(started["project"], "demo", "{started:?}");
    assert_eq!(started["kind"], "work", "{started:?}");
    assert_eq!(
        started["pin"], "0123456789abcdef0123456789abcdef01234567",
        "{started:?}"
    );
    assert_eq!(started["spindriftVersion"], "0.40.2", "{started:?}");
    assert_eq!(started["configurationRevision"], revision, "{started:?}");
    assert_eq!(started["modelAccount"], "team-a", "{started:?}");
    assert!(
        started["slot"].is_u64() && started["child"].is_u64(),
        "{started:?}"
    );
}

#[test]
fn child_started_leaves_out_the_revision_of_a_dirty_build() {
    let run = Build {
        work_demand: 1,
        ..Build::default()
    }
    .start("child-dirty");

    let started = &run.wait_for_event("child-started")[0];
    assert!(started.get("modelAccount").is_none(), "{started:?}");
    assert!(
        started.get("configurationRevision").is_none(),
        "{started:?}"
    );
}

#[test]
fn the_events_file_holds_exactly_the_json_lines_the_program_printed() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete"}"#;
    let mut run = Build {
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({ "STAND_IN_REPORT": format!("{claim}\n{settled}\n") })),
        ..Build::default()
    }
    .start("events-file");

    run.wait_for_event("child-started");
    run.signal_program("TERM");
    run.wait_for_exit(Duration::from_secs(10));

    let filed = run.event_lines();
    assert!(!filed.is_empty());
    let printed: Vec<String> = run.stdout().lines().map(String::from).collect();
    assert_eq!(filed, printed);
    // Same lines, same count, none missing or doubled; sorted because the view has no write
    // order a reader could use.
    let mut sorted = printed.clone();
    sorted.sort();
    assert_eq!(run.event_column(), sorted);
    for line in &printed {
        let event: Value = serde_json::from_str(line).unwrap_or_else(|e| panic!("{line:?}: {e}"));
        assert!(event.is_object(), "{line:?}");
        assert_eq!(event["schema"], 1, "{event:?}");
        assert!(event["at"].is_string(), "{event:?}");
    }
    // The demand readings came from probes, not Children: every kind of report shares the stream.
    assert!(
        !run.events_named("demand-changed").is_empty(),
        "{printed:?}"
    );
}

#[test]
fn a_claim_is_an_event_with_its_issue_and_record_id() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log","record_id":"rec-1"}"#;
    let run = Build {
        work_demand: 1,
        dispatch: Some(json!({ "STAND_IN_REPORT": format!("{claim}\n") })),
        ..Build::default()
    }
    .start("claim-event");

    let claimed = run.wait_for_event("child-claimed");
    assert_eq!(claimed.len(), 1, "{claimed:?}");
    let claimed = &claimed[0];
    assert_eq!(claimed["project"], "demo", "{claimed:?}");
    assert_eq!(claimed["issue"], "1", "{claimed:?}");
    assert_eq!(claimed["recordId"], "rec-1", "{claimed:?}");
    let started = &run.events_named("child-started")[0];
    assert_eq!(claimed["child"], started["child"], "{claimed:?}");
    assert_eq!(claimed["slot"], started["slot"], "{claimed:?}");
}

#[test]
fn a_claim_is_followed_by_its_first_box_with_the_phase_and_pass_log() {
    let run = Build {
        work_demand: 1,
        ..Build::default()
    }
    .start("first-box");

    let boxes = run.wait_for_event("box-started");
    assert_eq!(boxes.len(), 1, "{boxes:?}");
    let first = &boxes[0];
    assert_eq!(first["issue"], "1", "{first:?}");
    assert_eq!(first["phase"], "initial", "{first:?}");
    let pass_log = first["passLog"].as_str().unwrap();
    assert!(
        Path::new(pass_log).is_absolute() && pass_log.ends_with("/pass-1.log"),
        "{first:?}"
    );
    let events = run.events();
    let position = |name: &str| events.iter().position(|e| e["event"] == name).unwrap();
    assert!(
        position("child-claimed") < position("box-started"),
        "{events:?}"
    );
}

#[test]
fn a_further_box_the_child_reports_is_a_second_box_started() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let again = r#"{"v":1,"event":"box","issue":"1","phase":"fix","pass_log":"pass-2.log"}"#;
    let run = Build {
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({ "STAND_IN_REPORT": format!("{claim}\n{again}\n") })),
        ..Build::default()
    }
    .start("second-box");

    let deadline = Instant::now() + Duration::from_secs(10);
    let boxes = loop {
        let boxes = run.events_named("box-started");
        if boxes.len() >= 2 {
            break boxes;
        }
        assert!(Instant::now() < deadline, "{:?}", run.event_lines());
        thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(boxes[1]["issue"], "1", "{boxes:?}");
    assert_eq!(boxes[1]["phase"], "fix", "{boxes:?}");
    let pass_log = boxes[1]["passLog"].as_str().unwrap();
    assert!(
        Path::new(pass_log).is_absolute() && pass_log.ends_with("/pass-2.log"),
        "{boxes:?}"
    );
    assert_eq!(boxes[1]["child"], boxes[0]["child"], "{boxes:?}");
}

impl Run {
    /// One column of the `children_v1` row whose `id` is `child_id`, read as a reader would:
    /// read-only, the view alone. `None` when the row is absent or the column is NULL.
    fn child_column(&self, child_id: &str, column: &str) -> Option<String> {
        let db = rusqlite::Connection::open_with_flags(
            self.state_root.join("katabatic.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .unwrap();
        db.query_row(
            &format!("SELECT {column} FROM children_v1 WHERE id = ?1"),
            [child_id],
            |row| row.get(0),
        )
        .unwrap_or(None)
    }

    /// `child_column`, but from `children_v2`, the view that adds `source`.
    fn child_v2_column(&self, child_id: &str, column: &str) -> Option<String> {
        let db = rusqlite::Connection::open_with_flags(
            self.state_root.join("katabatic.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .unwrap();
        db.query_row(
            &format!("SELECT {column} FROM children_v2 WHERE id = ?1"),
            [child_id],
            |row| row.get(0),
        )
        .unwrap_or(None)
    }

    /// The `event` and `child` columns of the `events_v1` rows whose `child_id` is `child_id`.
    fn events_of_child_id(&self, child_id: &str) -> Vec<(String, i64)> {
        let db = rusqlite::Connection::open_with_flags(
            self.state_root.join("katabatic.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .unwrap();
        let mut statement = db
            .prepare("SELECT event, child FROM events_v1 WHERE child_id = ?1 ORDER BY event, id")
            .unwrap();
        statement
            .query_map([child_id], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

#[test]
fn every_event_about_one_child_carries_its_own_child_id_and_two_children_differ() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete"}"#;
    let run = Build {
        pool: 2,
        work_demand: 2,
        dispatch: Some(json!({ "STAND_IN_REPORT": format!("{claim}\n{settled}\n") })),
        ..Build::default()
    }
    .start("child-id");

    let deadline = Instant::now() + Duration::from_secs(20);
    while run.events_named("child-ended").len() < 2 {
        assert!(Instant::now() < deadline, "{:?}", run.event_lines());
        thread::sleep(Duration::from_millis(20));
    }
    let events = run.events();
    let started = run.events_named("child-started");
    assert!(started.len() >= 2, "{started:?}");
    let ids: Vec<&str> = started
        .iter()
        .map(|e| e["childId"].as_str().unwrap_or_else(|| panic!("{e:?}")))
        .collect();
    assert_ne!(ids[0], ids[1], "{started:?}");
    for id in &ids {
        assert_eq!(id.len(), 36, "{id}");
        assert_eq!(id.as_bytes()[14], b'7', "{id}");
    }

    for first in &started[..2] {
        let (number, id) = (&first["child"], first["childId"].as_str().unwrap());
        let mine: Vec<&Value> = events.iter().filter(|e| e["child"] == *number).collect();
        assert!(mine.len() >= 3, "{mine:?}");
        for event in &mine {
            assert_eq!(event["childId"], id, "{event:?}");
        }
        let mut ids_in_file: Vec<&str> = mine.iter().map(|e| e["id"].as_str().unwrap()).collect();
        ids_in_file.sort();
        let mut from_view: Vec<Value> = run
            .events_of_child_id(id)
            .into_iter()
            .map(|(event, child)| {
                assert_eq!(Some(child), number.as_i64());
                serde_json::from_str(&event).unwrap()
            })
            .collect();
        from_view.sort_by_key(|e| e["id"].as_str().unwrap().to_string());
        let ids_in_view: Vec<&str> = from_view
            .iter()
            .map(|e| e["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids_in_view, ids_in_file, "{id}");
    }
}

#[test]
fn a_child_that_ends_while_its_katabatic_runs_is_ended_by_katabatic() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete"}"#;
    let run = Build {
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({ "STAND_IN_REPORT": format!("{claim}\n{settled}\n") })),
        ..Build::default()
    }
    .start("ended-by-katabatic");
    let ended = run.wait_for_event("child-ended")[0].clone();
    let id = ended["childId"].as_str().unwrap();

    assert_eq!(run.child_column(id, "state").unwrap(), "ended");
    assert_eq!(run.child_column(id, "ended_by").unwrap(), "katabatic");
    assert_eq!(
        run.child_column(id, "ended_at").unwrap(),
        ended["at"].as_str().unwrap()
    );
}

#[test]
fn the_childs_record_holds_the_child_id_its_events_carry() {
    let (run, _) = leave_a_child_behind("record-child-id", Signals::ExitOn(2), 5);

    let started = &run.events_named("child-started")[0];
    let records: Vec<Value> = fs::read_dir(run.state_root.join("children"))
        .unwrap()
        .map(|entry| serde_json::from_slice(&fs::read(entry.unwrap().path()).unwrap()).unwrap())
        .collect();
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["child_id"], started["childId"], "{records:?}");
    assert!(started["childId"].is_string(), "{started:?}");
}

#[test]
fn a_database_that_cannot_be_written_never_stops_a_child_starting_with_its_identity() {
    let state_root = scratch_dir("database-unwritable-start").join("state");
    // A directory where the database should be: every open fails at once.
    fs::create_dir_all(state_root.join("katabatic.db")).unwrap();
    let mut run = Build {
        pool: 1,
        work_demand: 1,
        state_root: Some(state_root),
        ..Build::default()
    }
    .start("database-unwritable-start");

    run.wait_for_within("the Child to start", Duration::from_secs(5), |log| {
        log.iter().any(|l| l.starts_with("start dispatch"))
    });
    let started = run.wait_for_stdout_event_where("child-started", |_| true);
    let id = started[0]["childId"].as_str().expect("an identity");
    assert_eq!((id.len(), id.as_bytes()[14]), (36, b'7'), "{id}");
    run.wait_for_database_reports(1);
    let stderr = run.stderr();
    assert_eq!(
        stderr
            .lines()
            .filter(|l| l.contains("cannot write the Events database"))
            .count(),
        1,
        "{stderr:?}"
    );
}

#[test]
fn while_the_database_cannot_be_written_children_start_on_time_and_stdout_carries_every_event() {
    let state_root = scratch_dir("database-unwritable-stdout").join("state");
    fs::create_dir_all(state_root.join("katabatic.db")).unwrap();
    let mut run = Build {
        pool: 1,
        work_demand: 1,
        state_root: Some(state_root),
        ..Build::default()
    }
    .start("database-unwritable-stdout");

    run.wait_for_within("the Child to start", Duration::from_secs(5), |log| {
        log.iter().any(|l| l.starts_with("start dispatch"))
    });
    run.wait_for_stdout_event_where("child-started", |_| true);

    // Every event is on stdout, a line each, though the database took none.
    let on_stdout: Vec<String> = run.stdout().lines().map(String::from).collect();
    assert!(on_stdout.iter().any(|l| l.contains("child-started")));
    assert_eq!(run.stdout_events().len(), on_stdout.len(), "{on_stdout:?}");
}

#[test]
fn a_quiet_writer_with_a_queue_catches_up_on_its_timer_without_a_new_event() {
    let state_root = scratch_dir("database-catch-up").join("state");
    // A directory where the database should be: every open fails until it is removed.
    fs::create_dir_all(state_root.join("katabatic.db")).unwrap();
    let mut run = Build {
        pool: 1,
        work_demand: 1,
        state_root: Some(state_root.clone()),
        ..Build::default()
    }
    .start("database-catch-up");
    run.wait_for_within("the Child to start", Duration::from_secs(5), |log| {
        log.iter().any(|l| l.starts_with("start dispatch"))
    });
    run.wait_for_stdout_event_where("child-started", |_| true);
    // Nothing more is written once the Child is up and quiet; what is on stdout now is all
    // the database will ever be owed.
    thread::sleep(Duration::from_millis(500));
    let owed = run.stdout().lines().count();
    assert!(owed > 0);

    fs::remove_dir(state_root.join("katabatic.db")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !run
        .try_event_column()
        .is_ok_and(|events| events.len() >= owed)
    {
        assert!(Instant::now() < deadline, "{:?}", run.stderr());
        thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(run.stdout().lines().count(), owed, "{:?}", run.stdout());
    assert_eq!(run.event_column().len(), owed);
}

#[test]
fn retries_on_the_timer_add_no_report_to_a_run_of_failed_writes_and_a_failure_after_a_success_does()
{
    let box_line = |phase: &str| {
        format!(r#"{{"v":1,"event":"box","issue":"1","phase":"{phase}","pass_log":"p.log"}}"#)
    };
    let state_root = scratch_dir("database-retry-reports").join("state");
    // A directory where the database should be: every open fails until it is removed.
    fs::create_dir_all(state_root.join("katabatic.db")).unwrap();
    let run = Build {
        pool: 1,
        work_demand: 1,
        state_root: Some(state_root.clone()),
        dispatch_runs: Some(json!([{
            "STAND_IN_REPORT": format!("{}\n", box_line("initial")),
            "STAND_IN_WAIT_FOR": "@ROOT@/locked",
            "STAND_IN_REPORT_AFTER": format!("{}\n", box_line("fix")),
        }])),
        ..Build::default()
    }
    .start("database-retry-reports");
    let database_lines = |run: &Run| {
        run.stderr()
            .lines()
            .filter(|l| l.contains("cannot write the Events database"))
            .count()
    };
    let wait_for_database = |run: &Run, what: &str, done: &dyn Fn(&[String]) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !run.try_event_column().is_ok_and(|events| done(&events)) {
            assert!(Instant::now() < deadline, "{what}: {:?}", run.stderr());
            thread::sleep(Duration::from_millis(50));
        }
    };

    run.wait_for_stdout_event_where("box-started", |e| e["phase"] == "initial");
    run.wait_for_database_reports(1);
    // Several retries fail while the writer is quiet, and say nothing.
    thread::sleep(Duration::from_millis(2_500));
    assert_eq!(database_lines(&run), 1, "{:?}", run.stderr());

    fs::remove_dir(state_root.join("katabatic.db")).unwrap();
    wait_for_database(&run, "the queue to catch up", &|column| {
        column.iter().any(|e| e.contains(r#""phase":"initial""#))
    });
    assert_eq!(database_lines(&run), 1, "{:?}", run.stderr());

    let blocker = rusqlite::Connection::open(state_root.join("katabatic.db")).unwrap();
    blocker.execute_batch("BEGIN EXCLUSIVE").unwrap();
    fs::write(run.root.join("locked"), "").unwrap();
    run.wait_for_stdout_event_where("box-started", |e| e["phase"] == "fix");
    let deadline = Instant::now() + Duration::from_secs(10);
    while database_lines(&run) < 2 {
        assert!(Instant::now() < deadline, "{:?}", run.stderr());
        thread::sleep(Duration::from_millis(20));
    }
    // The timer goes on failing against the lock, and goes on saying nothing.
    thread::sleep(Duration::from_millis(1_500));
    assert_eq!(database_lines(&run), 2, "{:?}", run.stderr());
    blocker.execute_batch("ROLLBACK").unwrap();
    wait_for_database(&run, "the queue to catch up", &|column| {
        column.iter().any(|e| e.contains(r#""phase":"fix""#))
    });
}

#[test]
fn a_database_that_is_locked_never_delays_a_child_starting() {
    let state_root = scratch_dir("database-locked-start").join("state");
    fs::create_dir_all(&state_root).unwrap();
    // Every insert would wait out the whole busy timeout, so a start that waits on one is late.
    let blocker = rusqlite::Connection::open(state_root.join("katabatic.db")).unwrap();
    blocker.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let mut run = Build {
        pool: 1,
        work_demand: 1,
        state_root: Some(state_root),
        ..Build::default()
    }
    .start("database-locked-start");

    run.wait_for_within("the Child to start", Duration::from_secs(3), |log| {
        log.iter().any(|l| l.starts_with("start dispatch"))
    });
    blocker.execute_batch("ROLLBACK").unwrap();
    let started = run.wait_for_event("child-started");
    let id = started[0]["childId"].as_str().expect("an identity");
    assert_eq!((id.len(), id.as_bytes()[14]), (36, b'7'), "{id}");
}

#[test]
fn two_children_with_the_same_number_from_runs_before_and_after_a_restart_have_different_identities()
 {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete"}"#;
    let build = |state_root: Option<PathBuf>| Build {
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({ "STAND_IN_REPORT": format!("{claim}\n{settled}\n") })),
        state_root,
        ..Build::default()
    };
    let mut first = build(None).start("same-number-before");
    first.wait_for_event("child-ended");
    first.program.kill().unwrap();
    first.program.wait().unwrap();

    let second = build(Some(first.state_root.clone())).start("same-number-after");
    // Numbers restart with each program run, so the second run's first Child is a 0 again. Both
    // runs share the state root's events, so two `child-ended` with child 0 is one from each run.
    let deadline = Instant::now() + Duration::from_secs(10);
    while second
        .events_named("child-ended")
        .iter()
        .filter(|e| e["child"] == 0)
        .count()
        < 2
    {
        assert!(Instant::now() < deadline, "{:?}", second.event_lines());
        thread::sleep(Duration::from_millis(20));
    }

    let events = second.events();
    let zeros: Vec<&Value> = events
        .iter()
        .filter(|e| e["event"] == "child-started" && e["child"] == 0)
        .collect();
    assert_eq!(zeros.len(), 2, "{zeros:?}");
    let ids: Vec<&str> = zeros
        .iter()
        .map(|e| e["childId"].as_str().unwrap())
        .collect();
    assert_ne!(ids[0], ids[1], "{zeros:?}");
    for id in &ids {
        assert_eq!((id.len(), id.as_bytes()[14]), (36, b'7'), "{id}");
    }

    for id in ids {
        let mut from_file: Vec<&str> = events
            .iter()
            .filter(|e| e["childId"] == id)
            .map(|e| e["id"].as_str().unwrap())
            .collect();
        from_file.sort();
        assert!(from_file.len() >= 3, "{id}: {from_file:?}");
        let mut from_view: Vec<String> = second
            .events_of_child_id(id)
            .into_iter()
            .map(|(event, number)| {
                assert_eq!(number, 0, "{id}");
                serde_json::from_str::<Value>(&event).unwrap()["id"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect();
        from_view.sort();
        assert_eq!(from_view, from_file, "{id}");
    }
}

/// `date -u +%F`: the UTC date a file in `events/` would have been named for today.
fn utc_date_today() -> String {
    let out = Command::new("date").args(["-u", "+%F"]).output().unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

#[test]
fn a_run_makes_no_events_directory() {
    let mut run = Build {
        work_demand: 1,
        ..Build::default()
    }
    .start("no-events-dir");

    run.wait_for_event("child-started");
    run.signal_program("TERM");
    run.wait_for_exit(Duration::from_secs(10));

    assert!(!run.state_root.join("events").exists());
}

#[test]
fn an_existing_events_directory_and_its_files_are_left_unchanged() {
    let state_root = scratch_dir("events-dir-kept").join("state");
    let events = state_root.join("events");
    fs::create_dir_all(&events).unwrap();
    let files = [
        events.join("2026-01-01.jsonl"),
        events.join(format!("{}.jsonl", utc_date_today())),
    ];
    for file in &files {
        fs::write(file, "{\"v\":1,\"event\":\"old\"}\n").unwrap();
    }
    let snapshot = |files: &[PathBuf]| -> Vec<_> {
        files
            .iter()
            .map(|f| {
                (
                    fs::read_to_string(f).unwrap(),
                    fs::metadata(f).unwrap().modified().unwrap(),
                )
            })
            .collect()
    };
    let before = snapshot(&files);
    let mut run = Build {
        work_demand: 1,
        state_root: Some(state_root),
        ..Build::default()
    }
    .start("events-dir-kept");

    run.wait_for_event("child-started");
    run.signal_program("TERM");
    run.wait_for_exit(Duration::from_secs(10));

    let mut names: Vec<_> = fs::read_dir(&events)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    names.sort();
    assert_eq!(names, files);
    assert_eq!(snapshot(&files), before);
}

#[test]
fn a_stdout_that_cannot_be_written_is_named_once_and_the_events_database_is_still_written() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let again = r#"{"v":1,"event":"box","issue":"1","phase":"fix","pass_log":"pass-2.log"}"#;
    let run = Build {
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({ "STAND_IN_REPORT": format!("{claim}\n{again}\n") })),
        stdout_closed: true,
        ..Build::default()
    }
    .start("stdout-closed");

    run.wait_for_event("box-started");
    run.wait_for_event_where("box-started", |e| e["phase"] == "fix");
    let stderr = run.stderr();
    let lines: Vec<&str> = stderr
        .lines()
        .filter(|l| l.contains("cannot write"))
        .collect();
    assert_eq!(lines.len(), 1, "{stderr:?}");
    assert!(lines[0].contains("stdout"), "{stderr:?}");
}

#[test]
fn an_events_database_that_cannot_be_written_is_named_once_until_a_write_succeeds() {
    let box_line = |issue: &str, phase: &str| {
        format!(r#"{{"v":1,"event":"box","issue":"{issue}","phase":"{phase}","pass_log":"p.log"}}"#)
    };
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete"}"#;
    let state_root = scratch_dir("database-failure").join("state");
    // A directory where the database should be: every open fails until it is removed.
    fs::create_dir_all(state_root.join("katabatic.db")).unwrap();
    let run = Build {
        pool: 1,
        work_demand: 2,
        state_root: Some(state_root.clone()),
        dispatch_runs: Some(json!([
            {
                "STAND_IN_REPORT": format!("{}\n{}\n", box_line("1", "initial"), box_line("1", "fix")),
                "STAND_IN_WAIT_FOR": "@ROOT@/heal",
                "STAND_IN_REPORT_AFTER": format!("{settled}\n"),
            },
            {
                "STAND_IN_REPORT": format!("{}\n", box_line("2", "initial")),
                "STAND_IN_WAIT_FOR": "@ROOT@/locked",
                "STAND_IN_REPORT_AFTER": format!("{}\n", box_line("2", "fix")),
            },
        ])),
        ..Build::default()
    }
    .start("database-failure");
    let database_lines = |run: &Run| {
        run.stderr()
            .lines()
            .filter(|l| l.contains("cannot write the Events database"))
            .count()
    };

    // Stdout is written before the failure is reported, so the report is waited for.
    run.wait_for_stdout_event_where("box-started", |e| e["issue"] == "1" && e["phase"] == "fix");
    run.wait_for_database_reports(1);
    assert_eq!(database_lines(&run), 1, "{:?}", run.stderr());

    fs::remove_dir(state_root.join("katabatic.db")).unwrap();
    fs::write(run.root.join("heal"), "").unwrap();
    run.wait_for_event_where("box-started", |e| {
        e["issue"] == "2" && e["phase"] == "initial"
    });
    assert_eq!(database_lines(&run), 1, "{:?}", run.stderr());
    assert!(
        run.event_column()
            .iter()
            .any(|e| e.contains(r#""issue":"2""#)),
        "{:?}",
        run.event_column()
    );

    // Another connection holding the write lock makes the next insert fail once the busy timeout
    // runs out.
    let blocker = rusqlite::Connection::open(state_root.join("katabatic.db")).unwrap();
    blocker.execute_batch("BEGIN EXCLUSIVE").unwrap();
    fs::write(run.root.join("locked"), "").unwrap();
    run.wait_for_stdout_event_where("box-started", |e| e["issue"] == "2" && e["phase"] == "fix");
    // The report follows the event's own file line, so it may not be on stderr yet.
    let deadline = Instant::now() + Duration::from_secs(10);
    while database_lines(&run) < 2 {
        assert!(Instant::now() < deadline, "{:?}", run.stderr());
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(database_lines(&run), 2, "{:?}", run.stderr());
    blocker.execute_batch("ROLLBACK").unwrap();
}

#[test]
fn an_empty_state_root_is_refused_with_a_message_and_a_failing_exit() {
    let mut run = Build {
        state_root: Some(PathBuf::new()),
        ..Build::default()
    }
    .start("empty-state-root");

    let status = run.program.wait().unwrap();
    assert_eq!(status.code(), Some(1), "{status:?}");
    let stderr = run.stderr();
    assert!(stderr.starts_with("katabatic: "), "{stderr:?}");
    assert!(!stderr.contains("panicked"), "{stderr:?}");
}

#[test]
fn started_with_a_description_but_no_run_it_exits_with_usage_and_makes_no_state_root() {
    let scratch = std::env::temp_dir().join(format!(
        "katabatic-program-usage-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let state_root = scratch.join("state");
    // Refused before the description is read, so it need not exist.
    let output = Command::new(env!("CARGO_BIN_EXE_katabatic"))
        .arg("--description")
        .arg(scratch.join("description.json"))
        .arg("--state-root")
        .arg(&state_root)
        .env_clear()
        .stdin(Stdio::null())
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("usage:"), "{stderr:?}");
    assert!(!state_root.exists());
}

#[test]
fn with_nothing_applied_it_exits_saying_a_build_must_be_applied_and_starts_no_launcher() {
    let mut run = Build {
        work_demand: 1,
        nothing_applied: true,
        ..Build::default()
    }
    .start("nothing-applied");

    let status = run.program.wait().unwrap();
    assert_eq!(status.code(), Some(1), "{status:?}");
    let stderr = run.stderr();
    assert!(stderr.contains("must be Applied first"), "{stderr:?}");
    assert!(run.log().is_empty(), "{:?}", run.log());
    assert!(!run.state_root.join(katabatic::lock::FILE).exists());
}

#[test]
fn a_state_root_setting_that_does_not_exist_is_created() {
    let scratch = scratch_dir("absent-state-root");
    let state_root = scratch.join("not/yet/there");
    let mut run = Build {
        state_root: Some(state_root.clone()),
        nothing_applied: true,
        ..Build::default()
    }
    .start("absent-state-root");

    let status = run.program.wait().unwrap();
    assert_eq!(status.code(), Some(1), "{status:?}");
    let stderr = run.stderr();
    assert!(stderr.contains("must be Applied first"), "{stderr:?}");
    assert!(stderr.contains(state_root.to_str().unwrap()), "{stderr:?}");
    assert!(state_root.is_dir());
    fs::remove_dir_all(scratch).unwrap();
}

#[test]
fn without_a_setting_and_without_xdg_state_home_the_root_is_under_the_home_directory() {
    let home = scratch_dir("home");
    fs::create_dir_all(&home).unwrap();
    let mut run = Build {
        pool: 1,
        work_demand: 1,
        state_root: Some(home.join(".local/state/katabatic")),
        no_setting: true,
        env: vec![("HOME", home.clone())],
        ..Build::default()
    }
    .start("home-root");

    run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    let pid = i32::try_from(run.program.id()).unwrap();
    assert_eq!(katabatic::lock::holder(&run.state_root).unwrap(), Some(pid));
    drop(run);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn without_a_setting_xdg_state_home_gives_the_root_and_the_home_directory_is_left_alone() {
    let home = scratch_dir("xdg-home");
    let xdg = scratch_dir("xdg");
    fs::create_dir_all(&home).unwrap();
    let mut run = Build {
        pool: 1,
        work_demand: 1,
        state_root: Some(xdg.join("katabatic")),
        no_setting: true,
        env: vec![("HOME", home.clone()), ("XDG_STATE_HOME", xdg.clone())],
        ..Build::default()
    }
    .start("xdg-root");

    run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    let pid = i32::try_from(run.program.id()).unwrap();
    assert_eq!(katabatic::lock::holder(&run.state_root).unwrap(), Some(pid));
    assert!(!home.join(".local").exists());
    drop(run);
    fs::remove_dir_all(home).unwrap();
    fs::remove_dir_all(xdg).unwrap();
}

#[test]
fn without_a_setting_or_either_variable_it_exits_naming_them() {
    let mut run = Build {
        no_setting: true,
        nothing_applied: true,
        ..Build::default()
    }
    .start("no-root");

    let status = run.program.wait().unwrap();
    assert_eq!(status.code(), Some(1), "{status:?}");
    let stderr = run.stderr();
    assert!(stderr.starts_with("katabatic: "), "{stderr:?}");
    assert!(
        stderr.contains("XDG_STATE_HOME") && stderr.contains("HOME"),
        "{stderr:?}"
    );
    assert!(run.log().is_empty(), "{:?}", run.log());
}

#[test]
fn started_from_a_build_that_is_not_applied_it_keeps_its_pid_and_runs_as_the_applied_build() {
    let applied = Build {
        pool: 1,
        work_demand: 1,
        ..Build::default()
    }
    .lay_down("applied-build");
    let _guard = AppliedBuild(applied.clone());
    let run = Build {
        pool: 1,
        work_demand: 1,
        applied: Some(applied.clone()),
        ..Build::default()
    }
    .start("unapplied-build");

    let applied_log = || -> Vec<String> {
        fs::read_to_string(applied.join("log"))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while count(&applied_log(), "start dispatch") == 0 {
        assert!(Instant::now() < deadline, "{:?}", run.stderr());
        thread::sleep(Duration::from_millis(20));
    }
    let pid = i32::try_from(run.program.id()).unwrap();
    assert_eq!(katabatic::lock::holder(&run.state_root).unwrap(), Some(pid));
    assert!(run.log().is_empty(), "{:?}", run.log());
}

#[test]
fn with_an_applied_link_that_names_nothing_it_exits_saying_the_build_cannot_be_found() {
    let scratch = std::env::temp_dir().join(format!(
        "katabatic-program-dangling-link-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let state_root = scratch.join("state");
    fs::create_dir_all(&state_root).unwrap();
    symlink(
        scratch.join("no-such-build"),
        state_root.join(katabatic::state_root::APPLIED),
    )
    .unwrap();
    let mut run = Build {
        state_root: Some(state_root.clone()),
        nothing_applied: true,
        ..Build::default()
    }
    .start("dangling-link");

    let status = run.program.wait().unwrap();
    assert_eq!(status.code(), Some(1), "{status:?}");
    let stderr = run.stderr();
    assert!(stderr.starts_with("katabatic: "), "{stderr:?}");
    assert!(
        stderr.contains("cannot find the Applied build"),
        "{stderr:?}"
    );
    assert!(run.log().is_empty(), "{:?}", run.log());
    assert!(!state_root.join(katabatic::lock::FILE).exists());
    drop(run);
    fs::remove_dir_all(scratch).unwrap();
}

#[test]
fn with_an_applied_build_that_has_no_executable_it_exits_saying_it_cannot_be_started() {
    let applied = Build::default().lay_down("applied-without-executable");
    fs::remove_file(applied.join("bin").join("katabatic")).unwrap();
    let mut run = Build {
        applied: Some(applied.clone()),
        ..Build::default()
    }
    .start("unapplied-build-without-target");

    let status = run.program.wait().unwrap();
    assert_eq!(status.code(), Some(1), "{status:?}");
    let stderr = run.stderr();
    assert!(stderr.starts_with("katabatic: "), "{stderr:?}");
    assert!(
        stderr.contains("cannot start the Applied build"),
        "{stderr:?}"
    );
    assert!(run.log().is_empty(), "{:?}", run.log());
    assert!(!run.state_root.join(katabatic::lock::FILE).exists());
    drop(run);
    remove_build(&applied);
}

#[test]
fn a_relative_applied_link_is_taken_from_the_state_root_not_the_working_directory() {
    let applied = Build {
        pool: 1,
        work_demand: 1,
        ..Build::default()
    }
    .lay_down("relative-applied-build");
    let _guard = AppliedBuild(applied.clone());
    let state_root = std::env::temp_dir().join(format!(
        "katabatic-program-relative-link-state-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&state_root).unwrap();
    // The State root and the build are both directly in the temp directory, so one step up from
    // the State root reaches the build, while from the test's working directory it reaches nothing.
    let relative = Path::new("..").join(applied.file_name().unwrap());
    assert_eq!(state_root.parent(), applied.parent());
    symlink(&relative, state_root.join(katabatic::state_root::APPLIED)).unwrap();
    let run = Build {
        pool: 1,
        work_demand: 1,
        state_root: Some(state_root.clone()),
        nothing_applied: true,
        ..Build::default()
    }
    .start("relative-link-unapplied-build");

    let applied_log = || -> Vec<String> {
        fs::read_to_string(applied.join("log"))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while count(&applied_log(), "start dispatch") == 0 {
        assert!(Instant::now() < deadline, "{:?}", run.stderr());
        thread::sleep(Duration::from_millis(20));
    }
    let pid = i32::try_from(run.program.id()).unwrap();
    assert_eq!(katabatic::lock::holder(&state_root).unwrap(), Some(pid));
    assert!(run.log().is_empty(), "{:?}", run.log());
    drop(run);
    fs::remove_dir_all(state_root).unwrap();
}

#[test]
fn a_report_line_that_cannot_be_decoded_is_an_event_with_the_line() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let run = Build {
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({ "STAND_IN_REPORT": format!("{claim}\n{{\"series\":\n") })),
        ..Build::default()
    }
    .start("undecodable");

    let undecodable = &run.wait_for_event("report-line-undecodable")[0];
    assert_eq!(undecodable["project"], "demo", "{undecodable:?}");
    assert_eq!(undecodable["line"], r#"{"series":"#, "{undecodable:?}");
    let started = &run.events_named("child-started")[0];
    assert_eq!(undecodable["child"], started["child"], "{undecodable:?}");
}

#[test]
fn a_childs_image_build_reports_are_events_naming_the_child_without_an_issue() {
    let started = r#"{"v":1,"event":"image_build","state":"started"}"#;
    let finished = r#"{"v":1,"event":"image_build","state":"finished"}"#;
    let run = Build {
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({ "STAND_IN_REPORT": format!("{started}\n{finished}\n") })),
        ..Build::default()
    }
    .start("image-build");

    let children = run.wait_for_event("child-started");
    assert_eq!(children.len(), 1, "{children:?}");
    let child = &children[0];
    for kind in ["image-build-started", "image-build-finished"] {
        let reported = run.wait_for_event(kind);
        assert_eq!(reported.len(), 1, "{kind}: {reported:?}");
        let built = &reported[0];
        assert_eq!(built["project"], "demo", "{built:?}");
        assert_eq!(built["slot"], child["slot"], "{built:?}");
        assert_eq!(built["child"], child["child"], "{built:?}");
        assert_eq!(built["childId"], child["childId"], "{built:?}");
        assert!(built.get("issue").is_none(), "{built:?}");
    }
}

#[test]
fn a_child_that_claims_and_settles_has_an_end_event_with_its_issue_outcome_and_logs() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete","pr_url":"https://example.test/pr/9"}"#;
    let run = Build {
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({ "STAND_IN_REPORT": format!("{claim}\n{settled}\n") })),
        ..Build::default()
    }
    .start("end-event");

    let ended = &run.wait_for_event("child-ended")[0];
    assert_eq!(ended["project"], "demo", "{ended:?}");
    assert_eq!(ended["issue"], "1", "{ended:?}");
    assert_eq!(ended["exit"], "exited", "{ended:?}");
    assert_eq!(ended["code"], 0, "{ended:?}");
    assert_eq!(ended["outcome"], "complete", "{ended:?}");
    assert_eq!(ended["prUrl"], "https://example.test/pr/9", "{ended:?}");
    assert_eq!(ended["stoppedOnRequest"], false, "{ended:?}");
    let started = &run.events_named("child-started")[0];
    assert_eq!(ended["child"], started["child"], "{ended:?}");
    assert_eq!(ended["slot"], started["slot"], "{ended:?}");
    assert_eq!(ended["childLog"], started["childLog"], "{ended:?}");

    let log = ended["childLog"].as_str().unwrap();
    assert!(
        Path::new(log).is_absolute() && Path::new(log).is_file(),
        "{ended:?}"
    );
    let passes = ended["passLogs"].as_array().unwrap();
    assert_eq!(passes.len(), 1, "{ended:?}");
    let pass = passes[0].as_str().unwrap();
    assert!(
        Path::new(pass).is_absolute() && pass.ends_with("/pass-1.log"),
        "{ended:?}"
    );
    let first_box = &run.events_named("box-started")[0];
    assert_eq!(first_box["passLog"], passes[0], "{first_box:?}");
}

#[test]
fn a_recover_settle_names_the_recover_outcome() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete","outcome":"landed"}"#;
    let mut run = Build {
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({ "STAND_IN_REPORT": format!("{claim}\n{settled}\n") })),
        ..Build::default()
    }
    .start("end-recover");

    let ended = &run.wait_for_event("child-ended")[0];
    assert_eq!(ended["recover"], "landed", "{ended:?}");
    assert_eq!(ended["outcome"], "complete", "{ended:?}");
    // The settle's outcome is read for any Child, but only a recover Child's is an outcome.
    // Stopped first, so a recover-outcome written just after `child-ended` would be in the file.
    run.signal_program("TERM");
    let status = run.wait_for_exit(Duration::from_secs(10));
    assert!(status.success(), "{status}");
    let written = run.events_named("recover-outcome");
    assert!(written.is_empty(), "{written:?}");
}

#[test]
fn a_recover_child_that_settles_has_its_recover_outcome_written() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"recover"}"#;
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete","outcome":"landed"}"#;
    let run = Build {
        pool: 1,
        recover_demand: 1,
        recover: Some(json!({ "STAND_IN_REPORT": format!("{claim}\n{settled}\n") })),
        ..Build::default()
    }
    .start("recover-outcome");

    let outcome = &run.wait_for_event("recover-outcome")[0];
    assert_eq!(outcome["project"], "demo", "{outcome:?}");
    assert_eq!(outcome["issue"], "1", "{outcome:?}");
    assert_eq!(outcome["outcome"], "landed", "{outcome:?}");
}

#[test]
fn a_stranded_claim_is_taken_up_by_a_recover_child_that_releases_it() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"recover"}"#;
    let settled =
        r#"{"v":1,"event":"settled","issue":"1","state":"complete","outcome":"released"}"#;
    // The claim stays reported while the recover Demand drops after the first
    // reading, so no second recover Child is wanted however late the program stops.
    let reading = |recover: u64| {
        format!(
            r#"{{"v":1,"kinds":{{"work":{{"ready":0,"in_progress":{{"marked_free":["1"]}}}},"research":{{"ready":0}},"recover":{{"ready":{recover}}}}},"error":null}}"#
        )
    };
    let mut run = Build {
        pool: 1,
        probe_runs: Some(json!([
            { "STAND_IN_STDOUT": format!("{}\n", reading(1)) },
            { "STAND_IN_STDOUT": format!("{}\n", reading(0)) },
        ])),
        recover: Some(json!({
            "STAND_IN_RECORD": "@ROOT@/recover-record.json",
            "STAND_IN_REPORT": format!("{claim}\n{settled}\n"),
        })),
        ..Build::default()
    }
    .start("stranded-recovered");

    let outcome = &run.wait_for_event("recover-outcome")[0];
    assert_eq!(outcome["project"], "demo", "{outcome:?}");
    assert_eq!(outcome["issue"], "1", "{outcome:?}");
    assert_eq!(outcome["outcome"], "released", "{outcome:?}");
    // The status carries no Stranded claims, so wait until the program has
    // taken in the reading with the claim but no recover Demand: from then on
    // the claim alone must not start a second recover Child.
    run.wait_for_status("no recover Demand", |s| {
        s["projects"][0]["demand"]["recover"]["count"] == 0
    });
    // Stopped first, so a Hold written just after the outcome would be in the file.
    run.signal_program("TERM");
    let status = run.wait_for_exit(Duration::from_secs(10));
    assert!(status.success(), "{status}");

    let read = |name: &str| -> Value {
        serde_json::from_slice(&fs::read(run.root.join(name)).unwrap()).unwrap()
    };
    let probe = read("record.json");
    assert_eq!(
        probe["args"],
        json!(["demand", "--include-stranded", "--answer-cache"]),
        "{probe}"
    );
    let recover = read("recover-record.json");
    // Exact, because spindrift refuses an issue number alongside --include-stranded.
    assert_eq!(
        recover["args"],
        json!([
            "recover",
            "--max-jobs",
            "1",
            "--max-parallel",
            "1",
            "--continuous-dispatch=0",
            "--no-build",
            "--include-stranded",
        ]),
        "{recover}"
    );
    let log = run.log();
    assert_eq!(count(&log, "start recover"), 1, "{log:?}");
    let held = run.holds("held");
    assert!(held.is_empty(), "{held:?}");
}

#[test]
fn a_recover_child_that_settles_while_the_program_stops_has_its_recover_outcome_written() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"recover"}"#;
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete","outcome":"landed"}"#;
    let mut run = Build {
        pool: 1,
        recover_demand: 1,
        recover: Some(json!({
            "STAND_IN_REPORT": format!("{claim}\n"),
            "STAND_IN_SIGNALS": "signals",
            "STAND_IN_HANG": "1",
            "STAND_IN_EXIT_ON_SIGNAL": "1",
            "STAND_IN_REPORT_ON_STOP": format!("{settled}\n"),
        })),
        ..Build::default()
    }
    .start("recover-outcome-stopping");
    run.wait_for_event("child-claimed");
    run.signal_program("TERM");
    let status = run.wait_for_exit(Duration::from_secs(10));
    assert!(status.success(), "{status}");

    let events = run.events();
    let position = |name: &str| events.iter().position(|e| e["event"] == name);
    let outcomes: Vec<&Value> = events
        .iter()
        .filter(|e| e["event"] == "recover-outcome")
        .collect();
    assert_eq!(outcomes.len(), 1, "{events:?}");
    assert_eq!(outcomes[0]["project"], "demo", "{events:?}");
    assert_eq!(outcomes[0]["issue"], "1", "{events:?}");
    assert_eq!(outcomes[0]["outcome"], "landed", "{events:?}");
    assert!(
        position("stopping") < position("recover-outcome"),
        "{events:?}"
    );
}

fn end_after_settle_note(name: &str, note: &str) -> Value {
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
    let ended = run.wait_for_event("child-ended").remove(0);
    // One event per line, whatever the note held.
    assert!(
        run.event_lines().iter().all(|l| !l.contains('\u{1b}')),
        "{:?}",
        run.event_lines()
    );
    ended
}

#[test]
fn a_settled_failure_with_an_unclassified_note_shows_the_note_text_as_why() {
    let ended = end_after_settle_note("end-why", "box failed: image missing");
    assert_eq!(ended["outcome"], "failed", "{ended:?}");
    assert_eq!(ended["why"], "box failed: image missing", "{ended:?}");
    assert!(ended.get("note").is_none(), "{ended:?}");
}

#[test]
fn a_classified_note_shows_both_its_class_and_its_text() {
    let ended = end_after_settle_note("end-why-class", "budget-exhausted: 3 passes");
    assert_eq!(ended["note"], "budget-exhausted", "{ended:?}");
    assert_eq!(ended["why"], "budget-exhausted: 3 passes", "{ended:?}");
}

#[test]
fn a_settle_note_with_control_characters_is_escaped() {
    let ended = end_after_settle_note("end-why-controls", "a\nb\u{1b}[31mc");
    assert_eq!(ended["why"], r"a\nb\u{1b}[31mc", "{ended:?}");
}

fn end_after_settle_reason(name: &str, reason: Option<&str>) -> Value {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let mut settled = json!({"v": 1, "event": "settled", "issue": "1", "state": "complete"});
    if let Some(reason) = reason {
        settled["reason"] = json!(reason);
    }
    let run = Build {
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({ "STAND_IN_REPORT": format!("{claim}\n{settled}\n") })),
        ..Build::default()
    }
    .start(name);
    run.wait_for_event("child-ended").remove(0)
}

#[test]
fn a_settled_reason_is_written_escaped_as_settle_reason_on_child_ended() {
    let ended = end_after_settle_reason("end-settle-reason", Some("pr-open\u{1b}[31m"));
    assert_eq!(ended["settleReason"], r"pr-open\u{1b}[31m", "{ended:?}");
    assert!(ended.get("reason").is_none(), "{ended:?}");
}

#[test]
fn a_settled_without_a_reason_writes_no_settle_reason() {
    let ended = end_after_settle_reason("end-no-settle-reason", None);
    assert!(ended.get("settleReason").is_none(), "{ended:?}");
}

#[test]
fn the_first_settled_reason_is_the_one_written_when_a_later_settled_differs() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let first = r#"{"v":1,"event":"settled","issue":"1","state":"complete","reason":"manual"}"#;
    let later = r#"{"v":1,"event":"settled","issue":"1","state":"complete","reason":"merged"}"#;
    let run = Build {
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({ "STAND_IN_REPORT": format!("{claim}\n{first}\n{later}\n") })),
        ..Build::default()
    }
    .start("end-first-settle-reason");
    let ended = run.wait_for_event("child-ended").remove(0);
    assert_eq!(ended["settleReason"], "manual", "{ended:?}");
    assert!(run.events_named("pr-merged").is_empty());
}

#[test]
fn a_project_name_that_needs_quoting_is_the_project_of_every_event_that_names_it() {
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

    run.wait_for_event("child-ended");
    for name in [
        "child-started",
        "child-claimed",
        "box-started",
        "child-ended",
    ] {
        let events = run.events_named(name);
        assert!(!events.is_empty(), "{name}");
        assert_eq!(events[0]["project"], "my app", "{events:?}");
    }
}

#[test]
fn a_project_name_that_needs_quoting_is_the_project_of_the_hold_events() {
    let run = Build {
        work_demand: 1,
        missing_credential: true,
        project: "my app",
        ..Build::default()
    }
    .start("quoted-hold");

    let held = run.wait_for_hold("held");
    assert_eq!(held[0]["project"], "my app", "{held:?}");

    write_secrets(&run.root.join("secrets"), "OTHER=y\nDEMO_TOKEN=x\n");
    let ended = run.wait_for_hold("hold-ended");
    assert_eq!(ended[0]["project"], "my app", "{ended:?}");
}

#[test]
fn a_child_that_exits_without_a_claim_has_an_end_event_with_its_reason_and_no_issue() {
    let run = Build {
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({ "STAND_IN_EXIT": "2" })),
        ..Build::default()
    }
    .start("end-no-claim");

    let ended = &run.wait_for_event("child-ended")[0];
    assert_eq!(ended["exit"], "exited", "{ended:?}");
    assert_eq!(ended["code"], 2, "{ended:?}");
    assert_eq!(ended["reason"], "nothing-to-do", "{ended:?}");
    for absent in ["issue", "outcome", "note", "why", "prUrl", "signal"] {
        assert!(ended.get(absent).is_none(), "{absent}: {ended:?}");
    }
    assert_eq!(ended["passLogs"], json!([]), "{ended:?}");
}

/// A probe answer: `work` ready, nothing else.
fn work_reading(work: u32) -> Value {
    let answer = format!(
        r#"{{"v":1,"kinds":{{"work":{{"ready":{work}}},"research":{{"ready":0}},"recover":{{"ready":0}}}},"error":null}}"#
    );
    json!({ "STAND_IN_STDOUT": format!("{answer}\n") })
}

/// A Child exits with `code` and no claim while a probe that began before the exit is out. That
/// probe shows two ready, so one is left over after the Child that took the first. Returns how
/// many Children were started half a second after the `expected` count was reached.
fn starts_on_a_reading_older_than_the_exit(label: &str, code: &str, expected: usize) -> usize {
    let gates = std::env::temp_dir().join(format!(
        "katabatic-program-{label}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&gates).unwrap();
    let (exit_gate, probe_gate, last_gate) = (
        gates.join("exit-gate"),
        gates.join("probe-gate"),
        gates.join("last-gate"),
    );
    let mut stale = work_reading(2);
    stale["STAND_IN_STDOUT_WAIT_FOR"] = json!(probe_gate);
    let mut last = work_reading(0);
    last["STAND_IN_STDOUT_WAIT_FOR"] = json!(last_gate);
    let mut run = Build {
        pool: 1,
        probe_runs: Some(json!([work_reading(1), stale, last])),
        dispatch: Some(json!({ "STAND_IN_WAIT_FOR": exit_gate, "STAND_IN_EXIT": code })),
        ..Build::default()
    }
    .start(label);

    run.wait_for("the second probe out", |log| {
        count(log, "start demand") >= 2
    });
    fs::write(&exit_gate, "").unwrap();
    run.wait_for_event("child-ended");
    fs::write(&probe_gate, "").unwrap();
    run.wait_for("the third probe", |log| count(log, "start demand") >= 3);
    // A failed Child's next start waits out a base interval; the last probe stays unanswered
    // until then, so it cannot clear the Demand that start needs.
    run.wait_for("the starts the reading allows", |log| {
        count(log, "start dispatch") >= expected
    });
    thread::sleep(Duration::from_millis(500));
    let starts = count(&run.log(), "start dispatch");
    fs::write(&last_gate, "").unwrap();
    let _ = fs::remove_dir_all(&gates);
    starts
}

#[test]
fn a_child_waiting_out_a_limit_has_an_event_when_the_wait_begins_and_one_when_it_ends() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let limit_wait = r#"{"v":1,"event":"limit_wait","reset_at":"2026-03-14T12:30:00Z"}"#;
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete"}"#;
    let run = Build {
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({
            "STAND_IN_REPORT": format!("{claim}\n{limit_wait}\n"),
            "STAND_IN_WAIT_FOR": "@ROOT@/release",
            "STAND_IN_REPORT_AFTER": format!("{claim}\n{settled}\n"),
        })),
        ..Build::default()
    }
    .start("limit-wait-events");
    let began = &run.wait_for_event("waiting-out-a-limit")[0];

    assert_eq!(began["issue"], "1", "{began:?}");
    assert_eq!(began["reset"], "2026-03-14T12:30:00Z", "{began:?}");
    assert!(run.events_named("waiting-out-a-limit-ended").is_empty());

    fs::write(run.root.join("release"), "").unwrap();
    let ended = &run.wait_for_event("waiting-out-a-limit-ended")[0];

    assert_eq!(ended["issue"], "1", "{ended:?}");
    assert_eq!(ended["child"], began["child"], "{ended:?}");
    assert_eq!(ended["reset"], "2026-03-14T12:30:00Z", "{ended:?}");
    let names: Vec<String> = run
        .events()
        .iter()
        .map(|e| e["event"].as_str().unwrap().to_string())
        .filter(|name| name.starts_with("waiting-out") || name == "child-claimed")
        .collect();
    assert_eq!(
        names,
        [
            "child-claimed",
            "waiting-out-a-limit",
            "waiting-out-a-limit-ended"
        ]
    );
}

#[test]
fn a_child_reporting_a_ci_wait_has_an_event_for_each_report_naming_its_pr_and_run() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let pr = "https://github.com/example/repo/pull/77";
    let run_url = "https://github.com/example/repo/actions/runs/5";
    let began = format!(r#"{{"v":1,"event":"ci_wait","issue":"1","pr_url":"{pr}"}}"#);
    let found =
        format!(r#"{{"v":1,"event":"ci_wait","issue":"1","pr_url":"{pr}","run_url":"{run_url}"}}"#);
    let run = Build {
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({
            "STAND_IN_REPORT": format!("{claim}\n{began}\n"),
            "STAND_IN_WAIT_FOR": "@ROOT@/release",
            "STAND_IN_REPORT_AFTER": format!("{found}\n"),
        })),
        ..Build::default()
    }
    .start("ci-wait-events");
    let first = run.wait_for_event("waiting-on-ci")[0].clone();

    assert_eq!(first["issue"], "1", "{first:?}");
    assert_eq!(first["prUrl"], pr, "{first:?}");
    assert!(first.get("runUrl").is_none(), "{first:?}");
    assert!(first["childId"].is_string(), "{first:?}");

    fs::write(run.root.join("release"), "").unwrap();
    let found = &run.wait_for_event_where("waiting-on-ci", |e| e.get("runUrl").is_some())[0];

    assert_eq!(found["runUrl"], run_url, "{found:?}");
    assert_eq!(found["child"], first["child"], "{found:?}");
    assert_eq!(run.events_named("waiting-on-ci").len(), 2);
}

#[test]
fn a_ci_wait_from_a_child_that_has_claimed_nothing_or_another_issue_has_no_event() {
    let pr = "https://github.com/example/repo/pull/77";
    let ci_wait =
        |issue: &str| format!(r#"{{"v":1,"event":"ci_wait","issue":"{issue}","pr_url":"{pr}"}}"#);
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete"}"#;
    let run = Build {
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({
            "STAND_IN_REPORT": format!(
                "{}\n{claim}\n{}\n{settled}\n",
                ci_wait("1"),
                ci_wait("2")
            ),
        })),
        ..Build::default()
    }
    .start("ci-wait-not-recorded");
    run.wait_for_event("child-ended");

    assert!(run.events_named("waiting-on-ci").is_empty());
}

/// A Child that Waits out a limit until `release` and then keeps running, so the status can be
/// seen showing it running but no longer Waiting.
fn start_a_waiting_child_that_resumes_and_runs_on(label: &str, reset: Option<&str>) -> Run {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let limit_wait = match reset {
        Some(reset) => format!(r#"{{"v":1,"event":"limit_wait","reset_at":"{reset}"}}"#),
        None => r#"{"v":1,"event":"limit_wait"}"#.to_string(),
    };
    Build {
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({
            "STAND_IN_REPORT": format!("{claim}\n{limit_wait}\n"),
            "STAND_IN_WAIT_FOR": "@ROOT@/release",
            "STAND_IN_REPORT_AFTER": format!("{claim}\n"),
            "STAND_IN_HANG": "1",
        })),
        ..Build::default()
    }
    .start(label)
}

#[test]
fn the_status_shows_a_waiting_child_with_its_reset_and_none_once_the_wait_has_ended() {
    let run = start_a_waiting_child_that_resumes_and_runs_on(
        "limit-wait-status",
        Some("2026-03-14T12:30:00Z"),
    );
    let status = run.wait_for_status("a waiting Child", |s| {
        s["children"]
            .as_array()
            .is_some_and(|c| c.iter().any(|c| !c["waiting"].is_null()))
    });
    assert_eq!(
        status["children"][0]["waiting"],
        json!({ "reset": "2026-03-14T12:30:00Z" }),
        "{status:?}"
    );

    fs::write(run.root.join("release"), "").unwrap();
    run.wait_for_event("waiting-out-a-limit-ended");
    let status = run.wait_for_status("a running Child that is not waiting", |s| {
        s["children"]
            .as_array()
            .is_some_and(|c| c.len() == 1 && c[0]["waiting"].is_null())
    });
    assert_eq!(status["children"][0]["issue"], "1", "{status:?}");
}

#[test]
fn a_limit_reported_with_no_reset_time_has_an_event_without_one_and_a_status_without_one() {
    let run = start_a_waiting_child_that_resumes_and_runs_on("limit-wait-no-reset", None);
    let began = &run.wait_for_event("waiting-out-a-limit")[0];

    assert_eq!(began["issue"], "1", "{began:?}");
    assert!(
        !began.as_object().unwrap().contains_key("reset"),
        "{began:?}"
    );
    let status = run.wait_for_status("a waiting Child", |s| {
        s["children"]
            .as_array()
            .is_some_and(|c| c.iter().any(|c| !c["waiting"].is_null()))
    });
    assert_eq!(
        status["children"][0]["waiting"],
        json!({ "reset": null }),
        "{status:?}"
    );

    fs::write(run.root.join("release"), "").unwrap();
    let ended = &run.wait_for_event("waiting-out-a-limit-ended")[0];
    assert_eq!(ended["issue"], "1", "{ended:?}");
    assert!(
        !ended.as_object().unwrap().contains_key("reset"),
        "{ended:?}"
    );
}

#[test]
fn a_child_that_found_nothing_to_do_is_not_followed_by_another_of_its_kind_on_a_stale_reading() {
    assert_eq!(
        starts_on_a_reading_older_than_the_exit("nothing-to-do", "2", 1),
        1
    );
}

/// Runs the stop scenario of the tests above, with `requests` signals sent, and returns the
/// events written by the time the program has exited.
fn events_after_stopping(label: &str, signals: Signals, requests: u32) -> Vec<Value> {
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
    run.events()
}

#[test]
fn a_child_that_ends_while_the_program_stops_has_an_end_event_saying_whether_it_was_aborted() {
    let events = events_after_stopping("stop-end-drain", Signals::ExitOn(1), 1);
    let ends: Vec<&Value> = events
        .iter()
        .filter(|e| e["event"] == "child-ended")
        .collect();
    assert_eq!(ends.len(), 1, "{events:?}");
    assert_eq!(ends[0]["stoppedOnRequest"], false, "{events:?}");
    let position = |name: &str| events.iter().position(|e| e["event"] == name).unwrap();
    assert!(position("stopping") < position("child-ended"), "{events:?}");
    assert_eq!(
        events.iter().filter(|e| e["event"] == "stopping").count(),
        1,
        "{events:?}"
    );

    let events = events_after_stopping("stop-end-abort", Signals::ExitOn(2), 2);
    let ends: Vec<&Value> = events
        .iter()
        .filter(|e| e["event"] == "child-ended")
        .collect();
    assert_eq!(ends.len(), 1, "{events:?}");
    assert_eq!(ends[0]["stoppedOnRequest"], true, "{events:?}");
}

#[test]
fn a_box_and_an_undecodable_line_reported_while_the_program_stops_are_still_events() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let later = r#"{"v":1,"event":"box","issue":"1","phase":"fix","pass_log":"pass-2.log"}"#;
    let mut run = Build {
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({
            "STAND_IN_REPORT": format!("{claim}\n"),
            "STAND_IN_SIGNALS": "signals",
            "STAND_IN_HANG": "1",
            "STAND_IN_EXIT_ON_SIGNAL": "1",
            "STAND_IN_REPORT_ON_STOP": format!("{later}\n{{\"series\":\n"),
        })),
        ..Build::default()
    }
    .start("stop-reports");
    run.wait_for_event("child-claimed");
    run.signal_program("TERM");
    let status = run.wait_for_exit(Duration::from_secs(10));
    assert!(status.success(), "{status}");

    let events = run.events();
    let named = |name: &str| events.iter().filter(|e| e["event"] == name).count();
    assert_eq!(named("box-started"), 2, "{events:?}");
    assert_eq!(named("report-line-undecodable"), 1, "{events:?}");
}

#[test]
fn nothing_the_program_reports_holds_a_credential_value() {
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

    run.wait_for_event("child-ended");
    for name in ["child-started", "child-claimed", "box-started"] {
        assert!(!run.events_named(name).is_empty(), "{name}");
    }
    run.wait_for_event("demand-changed");
    run.assert_no_secret(SECRET);
}

#[test]
fn an_untraced_work_issue_in_a_reading_holds_the_project_on_a_foreign_claim() {
    let record = r#"{"v":1,"kinds":{"work":{"ready":0,"in_progress":{"unmarked":["8"],"marked_locked":[],"marked_free":[]}},"research":{"ready":0},"recover":{"ready":0}},"error":null}"#;
    let run = Build {
        probe: Some(json!({ "STAND_IN_STDOUT": format!("{record}\n") })),
        ..Build::default()
    }
    .start("foreign-claim");

    let held = run.wait_for_hold("held");
    assert_eq!(held[0]["project"], "demo", "{held:?}");
    assert_eq!(held[0]["cause"], "foreign-claim", "{held:?}");
    assert_eq!(
        held[0]["issues"],
        json!([{ "kind": "work", "issue": "8" }]),
        "{held:?}"
    );
    assert_eq!(held[0]["history"], "already-in-progress", "{held:?}");
    assert!(held[0].get("stampedAt").is_none(), "{held:?}");
}

#[test]
fn a_project_held_on_a_foreign_claim_starts_no_child_while_the_other_project_carries_on() {
    let record = r#"{"v":1,"kinds":{"work":{"ready":1,"in_progress":{"unmarked":["8"],"marked_locked":[],"marked_free":[]}},"research":{"ready":0},"recover":{"ready":0}},"error":null}"#;
    let run = Build {
        probe: Some(json!({ "STAND_IN_STDOUT": format!("{record}\n") })),
        second_project: Some("other"),
        // The other Project's Children never end and it adds one per probe; a small pool would
        // fill and make demo's zero starts meaningless.
        pool: 8,
        ..Build::default()
    }
    .start("one-held");

    let held = run.wait_for_hold("held");
    assert_eq!(held[0]["project"], "demo", "{held:?}");
    assert_eq!(held[0]["cause"], "foreign-claim", "{held:?}");
    assert_eq!(
        held[0]["issues"],
        json!([{ "kind": "work", "issue": "8" }]),
        "{held:?}"
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    while count(&run.log_of("other-log"), "start dispatch") < 2 {
        assert!(
            Instant::now() < deadline,
            "the other Project did not keep starting Children: {:?}",
            run.log_of("other-log")
        );
        thread::sleep(Duration::from_millis(20));
    }
    // Past a probe interval, so a Held Project that still started Children would have by now.
    thread::sleep(Duration::from_millis(2500));
    let log = run.log();
    assert_eq!(started(&log).count(), 0, "{log:?}");
}

#[test]
fn an_issue_a_siblings_child_claimed_is_not_a_foreign_claim_for_the_other_project() {
    let nothing = r#"{"v":1,"kinds":{"work":{"ready":0},"research":{"ready":0},"recover":{"ready":0}},"error":null}"#;
    let claimed = r#"{"v":1,"kinds":{"work":{"ready":1,"in_progress":{"unmarked":["1"],"marked_locked":[],"marked_free":[]}},"research":{"ready":0},"recover":{"ready":0}},"error":null}"#;
    let run = Build {
        // The first reading is held back until the sibling's Child has claimed, so the second is
        // asked after the claim; a reading asked before it would be discarded, not subtracted.
        probe_runs: Some(json!([
            { "STAND_IN_STDOUT": format!("{nothing}\n"), "STAND_IN_STDOUT_WAIT_FOR": "@ROOT@/probe-gate" },
            { "STAND_IN_STDOUT": format!("{claimed}\n") },
        ])),
        second_project: Some("other"),
        second_shares_scope: true,
        pool: 8,
        ..Build::default()
    }
    .start("sibling-claim");

    run.wait_for_event_where("child-claimed", |e| e["project"] == "other");
    fs::write(run.root.join("probe-gate"), "").unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    while count(&run.log(), "start dispatch") == 0 {
        assert!(
            Instant::now() < deadline,
            "no Child started on the reading: {:?}",
            run.log()
        );
        thread::sleep(Duration::from_millis(20));
    }
    let holds = run.holds("held");
    assert!(holds.is_empty(), "{holds:?}");
}

#[test]
fn a_siblings_child_that_crossed_a_replacement_still_traces_its_issue_for_the_new_program() {
    let claimed = r#"{"v":1,"kinds":{"work":{"ready":1,"in_progress":{"unmarked":["1"],"marked_locked":[],"marked_free":[]}},"research":{"ready":0},"recover":{"ready":0}},"error":null}"#;
    let run = Build {
        check_interval: Some(1),
        second_project: Some("other"),
        second_shares_scope: true,
        pool: 8,
        ..Build::default()
    }
    .start("sibling-crossed");
    run.wait_for_event_where("child-claimed", |e| e["project"] == "other");
    let next = Build {
        probe_runs: Some(json!([{ "STAND_IN_STDOUT": format!("{claimed}\n") }])),
        second_project: Some("other"),
        second_shares_scope: true,
        second_work_demand: 0,
        pool: 8,
        ..Build::default()
    }
    .lay_down("sibling-crossed-next");
    apply(&run.state_root, &next);
    run.wait_for_event("replaced");

    let deadline = Instant::now() + Duration::from_secs(10);
    while count(&log_in(&next), "start dispatch") == 0 {
        assert!(
            Instant::now() < deadline,
            "no Child started under the new program: {:?}",
            run.holds("held")
        );
        thread::sleep(Duration::from_millis(20));
    }
    let holds = run.holds("held");
    assert!(holds.is_empty(), "{holds:?}");
    drop(run);
    remove_build(&next);
}

#[test]
fn a_hold_writes_one_event_at_each_end_and_the_project_starts_a_child_once_it_is_over() {
    let held = r#"{"v":1,"kinds":{"work":{"ready":1,"in_progress":{"unmarked":["8"],"marked_locked":[],"marked_free":[]}},"research":{"ready":0},"recover":{"ready":0}},"error":null}"#;
    let clean = r#"{"v":1,"kinds":{"work":{"ready":1},"research":{"ready":0},"recover":{"ready":0}},"error":null}"#;
    let mut run = Build {
        probe: Some(json!({
            "STAND_IN_STDOUT": format!("{held}\n"),
            "STAND_IN_STDOUT_THEN": format!("{clean}\n"),
        })),
        switchable_probe: true,
        second_project: Some("other"),
        // The other Project's Children never end and it adds one per probe, so a small pool
        // could be full by the time this Project's Hold ends.
        pool: 8,
        ..Build::default()
    }
    .start("hold-ends");

    let began = run.wait_for_hold("held");
    assert_eq!(began[0]["project"], "demo", "{began:?}");
    assert_eq!(count(&run.log(), "start dispatch"), 0, "{:?}", run.log());

    fs::write(run.root.join("issue-gone"), "").unwrap();
    let ended = run.wait_for_hold("hold-ended");
    assert_eq!(ended[0]["project"], "demo", "{ended:?}");
    assert_eq!(ended[0]["cause"], "foreign-claim", "{ended:?}");
    assert_eq!(
        ended[0]["issues"],
        json!([{ "kind": "work", "issue": "8" }]),
        "{ended:?}"
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    while count(&run.log(), "start dispatch") == 0 {
        assert!(
            Instant::now() < deadline,
            "no Child started once the Hold ended: {:?}",
            run.log()
        );
        thread::sleep(Duration::from_millis(20));
    }
    // Past a probe interval, so a repeated event would be in the file by now.
    thread::sleep(Duration::from_millis(2500));
    let events = run.events();
    for name in ["held", "hold-ended"] {
        let of_demo = events
            .iter()
            .filter(|e| e["event"] == name && e["project"] == "demo" && e["cause"] != "box")
            .count();
        assert_eq!(of_demo, 1, "{name}: {events:?}");
    }
    run.signal_program("TERM");
    run.wait_for_exit(Duration::from_secs(10));
}

#[test]
fn an_issue_reported_in_a_traced_group_does_not_hold_the_project() {
    let record = r#"{"v":1,"kinds":{"work":{"ready":1,"in_progress":{"unmarked":[],"marked_locked":["8"],"marked_free":[]}},"research":{"ready":0},"recover":{"ready":0}},"error":null}"#;
    let run = Build {
        probe: Some(json!({ "STAND_IN_STDOUT": format!("{record}\n") })),
        ..Build::default()
    }
    .start("traced-group");

    let deadline = Instant::now() + Duration::from_secs(10);
    while count(&run.log(), "start dispatch") == 0 {
        assert!(
            Instant::now() < deadline,
            "no Child started: {:?}",
            run.log()
        );
        thread::sleep(Duration::from_millis(20));
    }
    // Past a probe interval, so a later reading that held the Project would have by now.
    thread::sleep(Duration::from_millis(2500));
    let events = run.events();
    assert!(
        events
            .iter()
            .all(|e| e["event"] != "held" || e["project"] != "demo" || e["cause"] == "box"),
        "{events:?}"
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
    first.wait_for_hold("held");
    first.signal_program("TERM");
    first.wait_for_exit(Duration::from_secs(10));

    // The second run shares the state root, so the first run's events are read too.
    let second = build(Some(first.root.join("state"))).start("history-second");
    let held = second.wait_for_event_where("held", |e| e["history"] == "not-katabatic");
    assert_eq!(held[0]["cause"], "foreign-claim", "{held:?}");
    assert_eq!(
        held[0]["issues"],
        json!([{ "kind": "work", "issue": "8" }]),
        "{held:?}"
    );
    let stamped = held[0]["stampedAt"].as_str().unwrap();
    assert!(
        stamped.len() == 20 && stamped.ends_with('Z') && stamped.contains('T'),
        "{held:?}"
    );
}

#[test]
fn a_disabled_or_removed_projects_state_directory_is_still_there_after_a_new_configuration() {
    let mut enabled = Build::default().start("state-kept-enabled");
    let state_root = enabled.root.join("state");
    let directory = state_root.join("projects").join("demo");
    enabled.wait_for_event("demand-changed");
    enabled.signal_program("TERM");
    enabled.wait_for_exit(Duration::from_secs(10));
    let stamp = directory.join("katabatic-stamp.json");
    let before = fs::read(&stamp).unwrap();

    for (label, disabled, removed) in [("disabled", true, false), ("removed", false, true)] {
        // So the wait below sees this run's status, not the last one's.
        let _ = fs::remove_file(state_root.join("status.json"));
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

#[test]
fn the_status_file_shows_the_log_removal_days_when_enabled_and_null_when_not() {
    for (days, shown) in [(Some(14), json!({ "days": 14 })), (None, Value::Null)] {
        let mut run = Build {
            log_removal_days: days,
            ..Build::default()
        }
        .start("status-log-removal");
        let status = run.wait_for_status("the first status", |s| s["katabatic"].is_object());
        assert_eq!(
            status["katabatic"].get("logRemoval"),
            Some(&shown),
            "{days:?}: {status}"
        );
        run.signal_program("TERM");
        run.wait_for_exit(Duration::from_secs(10));
    }
}

#[test]
fn the_status_file_shows_a_running_child_and_its_busy_slot_and_none_once_the_run_ends() {
    let revision = "fedcba9876543210fedcba9876543210fedcba98";
    let mut run = Build {
        pool: 3,
        work_demand: 1,
        revision: Some(revision),
        ..Build::default()
    }
    .start("status-running");

    let status = run.wait_for_status("a Child", |s| {
        s["children"].as_array().is_some_and(|c| !c.is_empty())
    });
    assert_eq!(status["schema"], 1, "{status}");
    assert_eq!(
        status["katabatic"]["spindriftVersion"], "0.40.2",
        "{status}"
    );
    assert_eq!(status["katabatic"]["configurationRevision"], revision);
    assert_eq!(status["pool"]["size"], 3, "{status}");
    assert_eq!(status["pool"]["slots"].as_array().unwrap().len(), 3);
    let child = &status["children"][0];
    assert_eq!(child["project"], "demo", "{status}");
    assert_eq!(child["kind"], "work", "{status}");
    assert_eq!(
        child["pin"], "0123456789abcdef0123456789abcdef01234567",
        "{status}"
    );
    assert_eq!(child["spindriftVersion"], "0.40.2", "{status}");
    assert_eq!(child["configurationRevision"], revision, "{status}");
    let busy: Vec<&Value> = status["pool"]["slots"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["state"] == "busy")
        .collect();
    assert_eq!(busy.len(), 1, "{status}");
    assert_eq!(busy[0]["slot"], child["slot"], "{status}");
    assert_eq!(busy[0]["project"], "demo", "{status}");
    assert_eq!(busy[0]["child"], child["child"], "{status}");
    let demo = &status["projects"][0];
    assert_eq!(demo["name"], "demo", "{status}");
    assert_eq!(demo["enabled"], true, "{status}");
    assert_eq!(demo["running"], 1, "{status}");
    assert_eq!(demo["spindriftVersion"], "0.40.2", "{status}");

    run.release();
    run.signal_program("TERM");
    run.wait_for_exit(Duration::from_secs(10));
    let status = run.status().expect("the status file stays after the run");
    assert_eq!(status["children"], json!([]), "{status}");
    assert!(
        status["pool"]["slots"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["state"] == "idle"),
        "{status}"
    );
}

#[test]
fn the_status_file_shows_a_childs_starting_turn_until_it_claims_and_then_its_issue() {
    let run = Build {
        pool: 3,
        work_demand: 1,
        claim_gated: true,
        ..Build::default()
    }
    .start("status-claim");

    let started = run.wait_for_event("child-started");
    assert_eq!(started.len(), 1, "{started:?}");
    let id = started[0]["child"].clone();
    let slot = started[0]["slot"].as_u64().unwrap();
    let status = run.wait_for_status("the starting turn", |s| {
        !s["pool"]["startingTurn"].is_null()
    });
    let child = &status["children"][0];
    assert_eq!(child["child"], id, "{status}");
    assert_eq!(status["pool"]["startingTurn"]["child"], id, "{status}");
    let since = status["pool"]["startingTurn"]["since"].as_str().unwrap();
    assert_eq!(child["started"], since, "{status}");
    assert_same_moment(since, started[0]["at"].as_str().unwrap());
    assert!(child["issue"].is_null(), "{status}");
    assert!(child["claimed"].is_null(), "{status}");
    assert!(slot < 3, "{status}");
    assert_eq!(child["slot"], slot, "{status}");
    let busy_slot = &status["pool"]["slots"][slot as usize];
    assert_eq!(busy_slot["state"], "busy", "{status}");
    assert_eq!(busy_slot["child"], id, "{status}");

    fs::write(run.root.join("claim-gate"), "").unwrap();
    let claimed = run.wait_for_event("child-claimed");
    assert_eq!(claimed[0]["child"], id, "{claimed:?}");
    // A later Child may be started by the next probe; the lowest id is the first.
    let first = |s: &Value| s["children"][0].clone();
    let status = run.wait_for_status("the claim", |s| !first(s)["claimed"].is_null());
    let child = first(&status);
    assert_eq!(child["child"], id, "{status}");
    assert_ne!(status["pool"]["startingTurn"]["child"], id, "{status}");
    assert_eq!(child["issue"], claimed[0]["issue"], "{status}");
    assert_eq!(child["issue"], "1", "{status}");
    assert_eq!(child["started"], since, "{status}");
    assert_eq!(child["slot"], slot, "{status}");
    assert_same_moment(
        child["claimed"].as_str().unwrap(),
        claimed[0]["at"].as_str().unwrap(),
    );
}

#[test]
fn a_claim_made_while_the_program_is_stopping_is_in_the_status_file() {
    let mut run = Build {
        work_demand: 1,
        claim_gated: true,
        ..Build::default()
    }
    .start("status-claim-stopping");
    let id = run.wait_for_event("child-started")[0]["child"].clone();

    run.signal_program("TERM");
    run.wait_for_event("stopping");
    fs::write(run.root.join("claim-gate"), "").unwrap();
    let claimed = run.wait_for_event("child-claimed");
    let status = run.wait_for_status("the claim", |s| !s["children"][0]["claimed"].is_null());
    let child = &status["children"][0];
    assert_eq!(child["child"], id, "{status}");
    assert_eq!(child["issue"], "1", "{status}");
    assert_same_moment(
        child["claimed"].as_str().unwrap(),
        claimed[0]["at"].as_str().unwrap(),
    );
    run.signal_program("TERM");
    run.wait_for_exit(Duration::from_secs(10));
}

/// Two `YYYY-MM-DDTHH:MM:SSZ` times at most two seconds apart: the status file and an event stamp
/// the same moment from separate clock reads.
fn assert_same_moment(a: &str, b: &str) {
    let epoch_seconds = |t: &str| -> i64 {
        assert!(
            t.len() == 20 && t.ends_with('Z') && t.as_bytes()[10] == b'T',
            "not an RFC 3339 time: {t:?}"
        );
        let n = |range: std::ops::Range<usize>| t[range].parse::<i64>().unwrap();
        let (year, month, day) = (n(0..4), n(5..7), n(8..10));
        // Days from civil (Howard Hinnant's algorithm), counted from 1970-01-01.
        let y = if month <= 2 { year - 1 } else { year };
        let era = y.div_euclid(400);
        let year_of_era = y - era * 400;
        let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
        let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
        let days = era * 146_097 + day_of_era - 719_468;
        days * 86_400 + n(11..13) * 3_600 + n(14..16) * 60 + n(17..19)
    };
    assert!(
        (epoch_seconds(a) - epoch_seconds(b)).abs() <= 2,
        "{a} is not the moment {b} stamps"
    );
}

#[test]
fn a_disabled_project_is_in_the_status_file_as_not_enabled_and_not_held() {
    let run = Build {
        disabled: true,
        ..Build::default()
    }
    .start("status-disabled");

    let status = run.wait_for_status("the Project", |s| s["projects"][0]["name"] == "demo");
    let demo = &status["projects"][0];
    assert_eq!(demo["enabled"], false, "{status}");
    assert_eq!(demo["held"], json!([]), "{status}");
    assert_eq!(demo["running"], 0, "{status}");
    assert!(demo["tracker"].is_null(), "{status}");
    assert!(demo["awakeWindow"].is_null(), "{status}");
}

/// The Project named `name` in a status document.
fn status_project(status: &Value, name: &str) -> Value {
    status["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == name)
        .unwrap_or_else(|| panic!("no {name} in {status}"))
        .clone()
}

#[test]
fn each_project_in_the_status_file_carries_its_own_tracker_and_an_unset_awake_window_as_empty() {
    let run = Build {
        second_project: Some("other"),
        second_tracker: Some(("jira", "OTHER")),
        ..Build::default()
    }
    .start("status-tracker");

    let status = run.wait_for_status("both Projects", |s| {
        s["projects"].as_array().is_some_and(|p| p.len() == 2)
    });
    let demo = status_project(&status, "demo");
    let other = status_project(&status, "other");
    assert_eq!(
        demo["tracker"],
        json!({ "name": "github", "scope": "example/demo" }),
        "{status}"
    );
    assert_eq!(
        other["tracker"],
        json!({ "name": "jira", "scope": "OTHER" }),
        "{status}"
    );
    assert_eq!(demo["awakeWindow"], json!([]), "{status}");
    assert_eq!(other["awakeWindow"], json!([]), "{status}");
}

#[test]
fn a_projects_awake_window_is_in_the_status_file_as_the_description_wrote_it() {
    let run = Build {
        first_asleep: true,
        second_project: Some("other"),
        ..Build::default()
    }
    .start("status-awake-window");

    let status = run.wait_for_status("both Projects", |s| {
        s["projects"].as_array().is_some_and(|p| p.len() == 2)
    });
    let description: Value =
        serde_json::from_slice(&fs::read(run.root.join("description.json")).unwrap()).unwrap();
    let written = &description["projects"]["demo"]["awakeWindow"];
    assert_eq!(written[0]["start"], "00:00", "{description}");
    assert_eq!(written[0]["end"], "00:01", "{description}");
    assert_eq!(
        &status_project(&status, "demo")["awakeWindow"],
        written,
        "{status}"
    );
    assert_eq!(
        status_project(&status, "other")["awakeWindow"],
        json!([]),
        "{status}"
    );
}

#[test]
fn a_project_declaring_no_weight_or_cap_is_in_the_status_file_with_weight_one_and_no_cap() {
    let run = Build::default().start("status-weight-cap");

    let status = run.wait_for_status("the Project", |s| s["projects"][0]["name"] == "demo");
    let demo = &status["projects"][0];
    assert_eq!(demo["weight"], 1, "{status}");
    assert!(demo["cap"].is_null(), "{status}");
}

#[test]
fn a_project_declaring_a_weight_and_a_cap_is_in_the_status_file_with_them() {
    let run = Build {
        declared: vec![("demo", "weight", json!(2)), ("demo", "cap", json!(3))],
        ..Build::default()
    }
    .start("status-declared-weight-cap");

    let status = run.wait_for_status("the Project", |s| s["projects"][0]["name"] == "demo");
    let demo = &status["projects"][0];
    assert_eq!(demo["weight"], 2, "{status}");
    assert_eq!(demo["cap"], 3, "{status}");
}

#[test]
fn a_directory_under_projects_that_is_no_project_is_not_in_the_status_file() {
    let run = Build {
        work_demand: 1,
        ..Build::default()
    }
    .start("status-stray");
    fs::create_dir_all(run.state_root.join("projects").join("stray")).unwrap();

    // The Child's start is a change after the directory was made, so the file is written again.
    run.wait_for_status("a Child", |s| s["children"] != json!([]));
    let status = run.wait_for_status("the Project", |s| s["projects"][0]["name"] == "demo");
    let names: Vec<&Value> = status["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| &p["name"])
        .collect();
    assert_eq!(names, ["demo"], "{status}");
}

#[test]
fn a_project_held_for_a_credential_shows_the_hold_in_the_status_file_and_no_value() {
    let run = Build {
        work_demand: 1,
        missing_credential: true,
        rules: Some(vec![vec!["DEMO_TOKEN", "DEMO_KEY"]]),
        secrets: Some((format!("DEMO_TOKEN={SECRET}\n"), 0o644)),
        ..Build::default()
    }
    .start("status-held");

    let status = run.wait_for_status("a hold", |s| !other_holds(s).is_empty());
    let held = other_holds(&status);
    assert_eq!(held.len(), 1, "{status}");
    assert_eq!(held[0]["cause"], "credentials", "{status}");
    assert_eq!(held[0]["need"], json!([["DEMO_TOKEN", "DEMO_KEY"]]));
    assert_eq!(
        held[0]["files"],
        json!([{ "path": run.root.join("secrets"), "problem": "readable-by-other" }]),
        "{status}"
    );
    let text = fs::read_to_string(run.state_root.join("status.json")).unwrap();
    assert!(!text.contains(SECRET), "{text}");
}

#[test]
fn a_project_held_on_a_foreign_claim_shows_its_issues_and_history_in_the_status_file() {
    let record = r#"{"v":1,"kinds":{"work":{"ready":0,"in_progress":{"unmarked":["8"],"marked_locked":[],"marked_free":[]}},"research":{"ready":0},"recover":{"ready":0}},"error":null}"#;
    let run = Build {
        probe: Some(json!({ "STAND_IN_STDOUT": format!("{record}\n") })),
        ..Build::default()
    }
    .start("status-foreign-claim");

    let status = run.wait_for_status("a hold", |s| !other_holds(s).is_empty());
    assert_eq!(
        json!(other_holds(&status)),
        json!([{
            "cause": "foreign-claim",
            "issues": [{ "kind": "work", "issue": "8" }],
            "history": "already-in-progress",
        }]),
        "{status}"
    );
}

#[test]
fn the_status_file_shows_each_kinds_count_and_when_it_was_asked() {
    let run = Build {
        research_demand: 1,
        work_demand: 2,
        recover_demand: 3,
        pool: 1,
        gate_first_probe: false,
        ..Build::default()
    }
    .start("status-demand");

    let status = run.wait_for_status("a demand reading", |s| {
        s["projects"][0]["demand"]["research"]["count"] != json!(null)
    });
    let demo = &status["projects"][0];
    assert_eq!(demo["probeFailed"], false, "{status}");
    for (kind, count) in [("research", 1), ("work", 2), ("recover", 3)] {
        let reading = &demo["demand"][kind];
        assert_eq!(reading["count"], count, "{kind}: {status}");
        assert_eq!(reading["failed"], false, "{kind}: {status}");
        let asked = reading["asked"].as_str().unwrap();
        assert!(
            asked.len() == 20 && asked.ends_with('Z') && asked.contains('T'),
            "{kind}: {status}"
        );
    }
}

#[test]
fn a_failed_probe_shows_in_the_status_file_as_failed_with_no_count() {
    let run = Build {
        probe: Some(json!({ "STAND_IN_STDOUT": "no counts here\n", "STAND_IN_EXIT": "3" })),
        ..Build::default()
    }
    .start("status-probe-failed");

    let status = run.wait_for_status("a failed probe", |s| {
        s["projects"][0]["probeFailed"] == true
            && s["projects"][0]["demand"]["work"]["failed"] == true
    });
    let demo = &status["projects"][0];
    for kind in ["research", "work", "recover"] {
        let reading = &demo["demand"][kind];
        assert_eq!(reading["failed"], true, "{kind}: {status}");
        assert_eq!(reading["count"], Value::Null, "{kind}: {status}");
        assert!(reading["asked"].is_string(), "{kind}: {status}");
    }
}

const SOURCES_ANSWER: &str = r#"{"v":1,"kinds":{"work":{"ready":0},"research":{"ready":0},"recover":{"ready":0},"security":[{"name":"osv","due":true},{"name":"audit","due":false,"next_due":"2027-03-04T05:06:07Z"},{"name":"dependabot","due":false,"next_due":"on_tip_move"},{"name":"scanner","unreadable":true,"reason":"token expired"}]},"error":null}"#;

#[test]
fn the_status_file_shows_each_security_source_in_the_launchers_order_with_its_state() {
    let run = Build {
        probe: Some(json!({ "STAND_IN_STDOUT": format!("{SOURCES_ANSWER}\n") })),
        ..Build::default()
    }
    .start("status-security-sources");

    let status = run.wait_for_status("the sources", |s| {
        s["projects"][0]["securitySources"] != json!(null)
    });
    assert_eq!(
        status["projects"][0]["securitySources"],
        json!([
            { "name": "osv", "state": "due" },
            { "name": "audit", "state": "not-due", "until": "2027-03-04T05:06:07Z" },
            { "name": "dependabot", "state": "not-due-until-tip-move" },
            { "name": "scanner", "state": "unreadable", "reason": "token expired" },
        ]),
        "{status}"
    );
}

#[test]
fn a_project_with_no_security_sources_has_no_section_for_them_in_the_status_file() {
    let run = Build {
        research_demand: 1,
        gate_first_probe: false,
        ..Build::default()
    }
    .start("status-no-security-sources");

    let status = run.wait_for_status("a demand reading", |s| {
        s["projects"][0]["demand"]["research"]["count"] != json!(null)
    });
    let demo = status["projects"][0].as_object().unwrap();
    assert!(!demo.contains_key("securitySources"), "{status}");
}

#[test]
fn a_failed_probe_shows_the_sources_of_the_last_reading_as_not_known() {
    let failing = json!({ "STAND_IN_STDOUT": "no counts here\n", "STAND_IN_EXIT": "3" });
    let run = Build {
        probe_runs: Some(json!([
            { "STAND_IN_STDOUT": format!("{SOURCES_ANSWER}\n") },
            failing,
        ])),
        ..Build::default()
    }
    .start("status-security-sources-failed");

    let status = run.wait_for_status("the sources not known", |s| {
        s["projects"][0]["probeFailed"] == true
    });
    assert_eq!(
        status["projects"][0]["securitySources"],
        json!([
            { "name": "osv", "state": "not-known" },
            { "name": "audit", "state": "not-known" },
            { "name": "dependabot", "state": "not-known" },
            { "name": "scanner", "state": "not-known" },
        ]),
        "{status}"
    );
}

#[test]
fn a_rate_limited_probe_shows_the_sources_of_the_last_reading_as_not_known() {
    let limited = r#"{"v":1,"kinds":null,"error":{"class":"rate_limited","reset":null}}"#;
    let run = Build {
        probe_runs: Some(json!([
            { "STAND_IN_STDOUT": format!("{SOURCES_ANSWER}\n") },
            { "STAND_IN_STDOUT": format!("{limited}\n"), "STAND_IN_EXIT": "4" },
        ])),
        ..Build::default()
    }
    .start("status-security-sources-rate-limited");

    let status = run.wait_for_status("the sources not known", |s| {
        s["projects"][0]["securitySources"][0]["state"] == "not-known"
    });
    assert_eq!(
        status["projects"][0]["securitySources"],
        json!([
            { "name": "osv", "state": "not-known" },
            { "name": "audit", "state": "not-known" },
            { "name": "dependabot", "state": "not-known" },
            { "name": "scanner", "state": "not-known" },
        ]),
        "{status}"
    );
}

#[test]
fn a_probe_held_for_a_credential_shows_the_sources_of_the_last_reading_as_not_known() {
    let run = Build {
        probe: Some(json!({ "STAND_IN_STDOUT": format!("{SOURCES_ANSWER}\n") })),
        missing_credential: true,
        secrets: Some(("DEMO_TOKEN=x\n".to_string(), 0o600)),
        ..Build::default()
    }
    .start("status-security-sources-held");

    run.wait_for_status("the sources", |s| {
        s["projects"][0]["securitySources"] != json!(null)
    });
    write_secrets(&run.root.join("secrets"), "OTHER=y\n");

    let status = run.wait_for_status("the sources not known", |s| {
        s["projects"][0]["securitySources"][0]["state"] == "not-known"
    });
    assert_eq!(
        status["projects"][0]["securitySources"],
        json!([
            { "name": "osv", "state": "not-known" },
            { "name": "audit", "state": "not-known" },
            { "name": "dependabot", "state": "not-known" },
            { "name": "scanner", "state": "not-known" },
        ]),
        "{status}"
    );
    assert!(!other_holds(&status).is_empty(), "{status}");
}

#[test]
fn a_probe_that_cannot_be_started_shows_the_sources_of_the_last_reading_as_not_known() {
    let run = Build {
        probe: Some(json!({ "STAND_IN_STDOUT": format!("{SOURCES_ANSWER}\n") })),
        ..Build::default()
    }
    .start("status-security-sources-unstartable");

    run.wait_for_status("the sources", |s| {
        s["projects"][0]["securitySources"] != json!(null)
    });
    fs::remove_file(run.root.join("bin").join("demo")).unwrap();

    let status = run.wait_for_status("the sources not known", |s| {
        s["projects"][0]["securitySources"][0]["state"] == "not-known"
    });
    assert_eq!(
        status["projects"][0]["securitySources"],
        json!([
            { "name": "osv", "state": "not-known" },
            { "name": "audit", "state": "not-known" },
            { "name": "dependabot", "state": "not-known" },
            { "name": "scanner", "state": "not-known" },
        ]),
        "{status}"
    );
    assert!(
        run.stderr().contains("katabatic: cannot probe demo"),
        "{}",
        run.stderr()
    );
}

/// Every file under `dir` with its contents, and every directory, by path relative to `dir`.
/// The lock file is read by its metadata alone: opening it in the process that holds the lock
/// would drop the lock.
fn tree(dir: &Path) -> std::collections::BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn walk(
        dir: &Path,
        at: &Path,
        into: &mut std::collections::BTreeMap<PathBuf, Option<Vec<u8>>>,
    ) {
        for entry in fs::read_dir(at).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(dir).unwrap().to_path_buf();
            // The harness's link to the build, not something the program wrote.
            if name == Path::new(katabatic::state_root::APPLIED) {
                continue;
            }
            if path.is_dir() {
                into.insert(name, None);
                walk(dir, &path, into);
            } else {
                let seen = if name == Path::new(katabatic::lock::FILE) {
                    let meta = fs::metadata(&path).unwrap();
                    format!("{} {:?}", meta.len(), meta.modified().unwrap()).into_bytes()
                } else {
                    fs::read(&path).unwrap()
                };
                into.insert(name, Some(seen));
            }
        }
    }
    let mut into = std::collections::BTreeMap::new();
    walk(dir, dir, &mut into);
    into
}

#[test]
fn a_second_katabatic_on_a_locked_state_root_is_refused_naming_the_holder_and_writes_nothing() {
    let state_root = std::env::temp_dir().join(format!(
        "katabatic-program-locked-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let _lock = katabatic::lock::acquire(&state_root).unwrap();
    let before = tree(&state_root);

    let mut run = Build {
        state_root: Some(state_root.clone()),
        ..Build::default()
    }
    .start("locked");
    let status = run.wait_for_exit(Duration::from_secs(10));

    assert_eq!(status.code(), Some(1), "{status:?}");
    let stderr = run.stderr();
    assert!(stderr.contains(state_root.to_str().unwrap()), "{stderr:?}");
    assert!(
        stderr.contains(&format!("process {}", std::process::id())),
        "{stderr:?}"
    );
    assert_eq!(tree(&state_root), before);
    let _ = fs::remove_dir_all(&state_root);
}

#[test]
fn the_state_root_lock_is_released_when_its_holder_is_killed() {
    let mut run = Build::default().start("lock-killed");
    let holder = i32::try_from(run.program.id()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while katabatic::lock::holder(&run.state_root).unwrap() != Some(holder) {
        assert!(
            Instant::now() < deadline,
            "the program never took the lock: {:?}",
            run.stderr()
        );
        thread::sleep(Duration::from_millis(20));
    }

    run.program.kill().unwrap();
    run.program.wait().unwrap();

    assert_eq!(katabatic::lock::holder(&run.state_root).unwrap(), None);
    katabatic::lock::acquire(&run.state_root).unwrap();
}

#[test]
fn a_child_that_exited_with_issues_open_but_none_dispatchable_is_treated_the_same() {
    assert_eq!(
        starts_on_a_reading_older_than_the_exit("none-dispatchable", "3", 1),
        1
    );
}

#[test]
fn a_child_that_exited_for_another_reason_leaves_its_kind_startable_on_a_stale_reading() {
    assert_eq!(starts_on_a_reading_older_than_the_exit("failed", "1", 2), 2);
}

/// Runs the `try-again` command against `state_root`, as a user would.
fn try_again(state_root: &Path, project: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_katabatic"))
        .args(["try-again", project, "--state-root"])
        .arg(state_root)
        .env_clear()
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn try_again_starts_a_backing_off_projects_trial_child_well_before_its_wait_ends() {
    let run = Build {
        work_demand: 1,
        backing_off_threshold: Some(2),
        // The wait is far past the test, so only the command can bring the Trial forward.
        backing_off_first_wait: Some(600),
        dispatch: Some(json!({ "STAND_IN_EXIT": "1" })),
        pool: 16,
        ..Build::default()
    }
    .start("try-again");
    run.wait_for_event("backing-off");
    let started = |run: &Run| run.events_named("child-started").len();
    let before = started(&run);

    let output = try_again(&run.state_root, "demo");

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.trim_end(),
        "Accepted: demo was asked to start its Trial Child now."
    );
    let brought = run.wait_for_event("trial-brought-forward");
    assert_eq!(brought[0]["project"], "demo", "{brought:?}");
    let deadline = Instant::now() + Duration::from_secs(10);
    while started(&run) <= before {
        assert!(
            Instant::now() < deadline,
            "no Trial Child started: {:?}",
            run.events()
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn try_again_for_a_project_that_is_not_backing_off_prints_the_reason_and_exits_non_zero() {
    let run = Build { ..Build::default() }.start("try-again-refused");
    run.wait_for_event("demand-changed");

    let output = try_again(&run.state_root, "demo");

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("refused: demo is not Backing off"),
        "{stderr:?}"
    );
    assert!(output.stdout.is_empty(), "{output:?}");
    let refused = run.wait_for_stdout_event_where("request-refused", |_| true);
    assert_eq!(refused[0]["reason"], "not-backing-off", "{refused:?}");
}

#[test]
fn the_status_shows_a_backing_off_project_with_its_failures_and_next_trial_until_it_recovers() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete"}"#;
    let run = Build {
        work_demand: 1,
        backing_off_threshold: Some(2),
        backing_off_first_wait: Some(3),
        dispatch_runs: Some(json!([
            { "STAND_IN_EXIT": "1" },
            { "STAND_IN_EXIT": "1" },
            {
                "STAND_IN_REPORT": format!("{claim}\n"),
                "STAND_IN_HOLD_MS": "1500",
                "STAND_IN_REPORT_AFTER": format!("{settled}\n"),
            },
        ])),
        ..Build::default()
    }
    .start("backing-off-status");

    let began = run.wait_for_event("backing-off");
    let began = began[0]["at"]
        .as_str()
        .and_then(katabatic::events::parse_rfc3339)
        .expect("the backing-off event carries an RFC 3339 stamp");
    let backing_off = |s: &Value| s["projects"][0]["backingOff"]["failures"] == 2;
    let status = run.wait_for_status("demo Backing off after two failures", backing_off);
    let next_trial = status["projects"][0]["backingOff"]["nextTrial"]
        .as_str()
        .unwrap_or_else(|| panic!("no nextTrial while waiting: {status}"));
    let next_trial = katabatic::events::parse_rfc3339(next_trial)
        .unwrap_or_else(|| panic!("nextTrial is not RFC 3339: {next_trial}"));
    // The first wait is 3 seconds plus a draw of up to a quarter; both stamps are truncated to
    // whole seconds, so allow a second either way. It excludes the start of the Backing off.
    let earliest = began + Duration::from_secs(2);
    let latest = began + Duration::from_secs(5);
    assert!(
        (earliest..=latest).contains(&next_trial),
        "nextTrial {next_trial:?} outside {earliest:?}..{latest:?}"
    );

    let status = run.wait_for_status("demo's Trial Child running", |s| {
        s["projects"][0]["running"] == 1 && !s["projects"][0]["backingOff"].is_null()
    });
    assert!(
        status["projects"][0]["backingOff"]["nextTrial"].is_null(),
        "{status}"
    );

    run.wait_for_event("backing-off-ended");
    let status = run.wait_for_status("demo no longer Backing off", |s| {
        s["projects"][0]["backingOff"].is_null()
    });
    assert_eq!(status["projects"][0]["name"], "demo", "{status}");
}

#[test]
fn two_projects_with_deep_queues_share_a_pool_and_their_starts_alternate() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete"}"#;
    let child = json!({
        "STAND_IN_REPORT": format!("{claim}\n"),
        "STAND_IN_WAIT_FOR": "@ROOT@/release",
        "STAND_IN_HOLD_MS": "300",
        "STAND_IN_REPORT_AFTER": format!("{settled}\n"),
    });
    let run = Build {
        work_demand: 20,
        dispatch: Some(child.clone()),
        second_project: Some("other"),
        second_work_demand: 20,
        second_dispatch: Some(child),
        pool: 2,
        ..Build::default()
    }
    .start("alternating");

    // Both Projects are known and the Pool is full before the Children are let go, so every start
    // after the first two is a freed Slot going to one of the Projects.
    for project in ["demo", "other"] {
        run.wait_for_event_where("demand-changed", |e| e["project"] == project);
    }
    thread::sleep(Duration::from_millis(500));
    run.release();

    let deadline = Instant::now() + Duration::from_secs(10);
    let events = loop {
        let events = run.events();
        let starts = events.iter().filter(|e| e["event"] == "child-started");
        if starts.count() >= 10 {
            break events;
        }
        assert!(Instant::now() < deadline, "too few starts: {events:?}");
        thread::sleep(Duration::from_millis(20));
    };

    let mut between_start_and_claim: Option<&Value> = None;
    for e in &events {
        match e["event"].as_str().unwrap() {
            "child-started" => {
                assert_eq!(
                    between_start_and_claim, None,
                    "two Children between start and claim: {events:?}"
                );
                between_start_and_claim = Some(&e["child"]);
            }
            "child-claimed" | "child-ended" if between_start_and_claim == Some(&e["child"]) => {
                between_start_and_claim = None;
            }
            _ => {}
        }
    }

    let starts: Vec<&Value> = events
        .iter()
        .filter(|e| e["event"] == "child-started")
        .collect();
    assert_eq!(starts[0]["slot"], 0, "{starts:?}");
    assert_eq!(starts[1]["slot"], 1, "{starts:?}");
    let freed = &starts[2..10];
    // Which Children end first is only a claim-latency apart for the two Projects, so assert on
    // the event order instead of a fixed demo/other sequence: a freed Slot goes to the Project with
    // fewer running Children (the one whose Child just ended, unless the Pool started out as two
    // of one Project because the other's Demand was not yet known). The first two Children are
    // released together, so both can end before the next start: the Projects are then tied and
    // that start may take either free Slot.
    for start in freed {
        let position = events.iter().position(|e| e == *start).unwrap();
        let before = &events[..position];
        let running = |project: &str| {
            let of = |name: &str| {
                before
                    .iter()
                    .filter(|e| e["event"] == name && e["project"] == project)
                    .count()
            };
            of("child-started") - of("child-ended")
        };
        let (own, other) = if start["project"] == "demo" {
            (running("demo"), running("other"))
        } else {
            (running("other"), running("demo"))
        };
        assert!(
            own <= other,
            "not the Project with fewer Children: {events:?}"
        );
        let last_in_slot = before
            .iter()
            .rfind(|e| {
                e["slot"] == start["slot"]
                    && (e["event"] == "child-started" || e["event"] == "child-ended")
            })
            .unwrap_or_else(|| panic!("no Child ran in the Slot before {start:?}"));
        assert_eq!(last_in_slot["event"], "child-ended", "{events:?}");
    }
    let mut demo_ahead = 0_i32;
    for start in freed {
        demo_ahead += if start["project"] == "demo" { 1 } else { -1 };
        assert!(
            demo_ahead.abs() <= 1,
            "a Project got two starts ahead: {freed:?}"
        );
    }
    for project in ["demo", "other"] {
        let slots: Vec<&Value> = freed
            .iter()
            .filter(|e| e["project"] == project)
            .map(|e| &e["slot"])
            .collect();
        assert_eq!(slots.len(), 4, "{freed:?}");
        assert!(slots.iter().all(|s| *s == slots[0]), "{freed:?}");
    }
    assert_ne!(freed[0]["slot"], freed[1]["slot"], "{freed:?}");
}

/// A program that has a claimed Child running, as `leave_a_child_behind` but still running.
fn run_a_child(label: &str, signals: Signals, abort_wait: u64) -> (Run, String) {
    let mut run = Build {
        pool: 1,
        work_demand: 3,
        signals: Some(signals),
        abort_wait,
        ..Build::default()
    }
    .start(label);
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
    (run, child)
}

fn leftover_events(run: &Run) -> Vec<String> {
    run.event_lines()
        .into_iter()
        .filter(|l| l.contains("\"event\":\"leftover-child-"))
        .collect()
}

#[test]
fn after_a_drain_that_completed_the_next_start_finds_no_child_to_abort() {
    let (mut first, child) = run_a_child("drained", Signals::ExitOn(1), 5);
    first.signal_program("TERM");
    let status = first.wait_for_exit(Duration::from_secs(10));
    assert!(status.success(), "{status}");
    assert!(first.log().contains(&format!("exit {child}")));
    let signals_before = count(&first.log(), "signal ");

    let mut second = Build {
        pool: 1,
        work_demand: 3,
        state_root: Some(first.state_root.clone()),
        ..Build::default()
    }
    .start("drained-restart");
    let began = Instant::now();
    second.wait_for("a probe", |log| count(log, "start demand") > 0);

    assert!(began.elapsed() < Duration::from_secs(3));
    assert_eq!(leftover_events(&second), Vec::<String>::new());
    assert_eq!(count(&first.log(), "signal "), signals_before);
}

#[test]
fn after_a_child_did_not_stop_within_the_abort_wait_the_next_start_finds_it_and_asks_it_to_abort() {
    let (mut first, child) = run_a_child("did-not-stop-kept", Signals::Ignored, 1);
    first.signal_program("TERM");
    first.wait_for("the drain", |log| {
        log.contains(&format!("signal TERM {child}"))
    });
    first.signal_program("TERM");
    let status = first.wait_for_exit(Duration::from_secs(5));
    assert!(status.success(), "{status}");
    let log = first.log();
    assert!(!log.contains(&format!("exit {child}")), "{log:?}");
    assert_eq!(count(&log, "signal "), 2, "{log:?}");

    let mut second = Build {
        pool: 1,
        work_demand: 3,
        abort_wait: 1,
        state_root: Some(first.state_root.clone()),
        ..Build::default()
    }
    .start("did-not-stop-kept-restart");
    second.wait_for("a probe", |log| count(log, "start demand") > 0);

    let log = first.log();
    assert_eq!(
        log.iter()
            .filter(|l| l.starts_with("signal ") && l.ends_with(&child))
            .cloned()
            .collect::<Vec<_>>(),
        ["TERM", "INT", "TERM", "INT"].map(|s| format!("signal {s} {child}")),
        "{log:?}"
    );
    let asked = second.events_named("leftover-child-asked-to-stop");
    assert_eq!(asked.len(), 1, "{:?}", second.event_lines());
    assert_eq!(asked[0]["project"], "demo");
    assert_eq!(asked[0]["issue"], "1");
}

/// Polls until `pid` is gone or a zombie nobody reaps, which is as gone as the program sees it.
fn wait_until_gone(pid: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if katabatic::child_record::start_token(pid.parse().unwrap()).is_none() {
            return;
        }
        assert!(Instant::now() < deadline, "process {pid} did not go");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_recorded_child_whose_process_is_gone_is_removed_with_an_event_naming_it_and_the_start_probes_at_once()
 {
    let (first, child) = leave_a_child_behind("gone", Signals::Ignored, 30);
    let status = Command::new("kill").args(["-9", &child]).status().unwrap();
    assert!(status.success());
    wait_until_gone(&child);

    let mut second = Build {
        pool: 1,
        work_demand: 3,
        abort_wait: 30,
        state_root: Some(first.state_root.clone()),
        ..Build::default()
    }
    .start("gone-restart");
    let began = Instant::now();
    second.wait_for("a probe", |log| count(log, "start demand") > 0);

    assert!(
        began.elapsed() < Duration::from_secs(10),
        "{:?}",
        began.elapsed()
    );
    let gone = second.events_named("leftover-child-gone");
    assert_eq!(gone.len(), 1, "{:?}", second.event_lines());
    assert_eq!(gone[0]["project"], "demo");
    assert_eq!(gone[0]["issue"], "1");
    let started = first.events_named("child-started");
    assert_eq!(gone[0]["childLog"], started[0]["childLog"]);
    let child_id = started[0]["childId"].as_str().unwrap();
    assert_eq!(second.child_column(child_id, "state").unwrap(), "ended");
    assert_eq!(
        second.child_column(child_id, "ended_by").unwrap(),
        "leftover"
    );
    assert_eq!(
        second.child_column(child_id, "ended_at").unwrap(),
        gone[0]["at"].as_str().unwrap()
    );
    assert!(
        second
            .events_named("leftover-child-asked-to-stop")
            .is_empty()
    );
    let log = first.log();
    assert_eq!(count(&log, "signal "), 0, "{log:?}");
}

/// The real `katabatic apply`, as a separate process, in place of the `apply` helper's bare link.
fn apply_for_real(state_root: &Path, build: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_katabatic"))
        .arg("apply")
        .arg(build)
        .arg("--state-root")
        .arg(state_root)
        .output()
        .unwrap()
}

#[test]
fn apply_moves_the_link_to_a_build_from_before_the_apply_wait_option() {
    let older = Build {
        before_apply_wait: true,
        ..Build::default()
    }
    .lay_down("apply-before-apply-wait");
    let _guard = AppliedBuild(older.clone());
    let state_root = scratch_dir("apply-before-apply-wait-state");

    let output = apply_for_real(&state_root, &older);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        fs::read_link(state_root.join(katabatic::state_root::APPLIED)).unwrap(),
        older.canonicalize().unwrap()
    );
}

#[test]
fn a_start_after_apply_runs_the_build_apply_made_the_applied_one() {
    let applied = Build {
        pool: 1,
        work_demand: 1,
        ..Build::default()
    }
    .lay_down("applied-by-apply");
    let _guard = AppliedBuild(applied.clone());
    let state_root = scratch_dir("applied-by-apply-state");

    let output = apply_for_real(&state_root, &applied);
    assert_eq!(output.status.code(), Some(0), "{output:?}");

    let run = Build {
        pool: 1,
        work_demand: 1,
        state_root: Some(state_root.clone()),
        nothing_applied: true,
        ..Build::default()
    }
    .start("started-after-apply");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let log = fs::read_to_string(applied.join("log")).unwrap_or_default();
        if log.lines().any(|l| l.starts_with("start dispatch")) {
            break;
        }
        assert!(Instant::now() < deadline, "{:?}", run.stderr());
        thread::sleep(Duration::from_millis(20));
    }
    assert!(run.log().is_empty(), "{:?}", run.log());
    drop(run);
    fs::remove_dir_all(state_root).unwrap();
}

#[test]
fn apply_while_a_katabatic_runs_moves_the_link_waits_out_the_replacement_and_signals_nothing() {
    let mut run = Build {
        pool: 1,
        work_demand: 1,
        ..Build::default()
    }
    .start("apply-while-running");
    run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    let running = i32::try_from(run.program.id()).unwrap();
    let child = pid(run
        .log()
        .iter()
        .find(|l| l.starts_with("start dispatch"))
        .unwrap())
    .to_string();
    let next = Build::default().lay_down("apply-while-running-next");

    let output = apply_for_real(&run.state_root, &next);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains(&format!("process {running}")), "{stdout}");
    assert!(
        stdout.contains(&format!(
            "Katabatic is now running {}: the replacement is confirmed",
            next.canonicalize().unwrap().display()
        )),
        "{stdout}"
    );
    assert_eq!(
        fs::read_link(run.state_root.join(katabatic::state_root::APPLIED)).unwrap(),
        next.canonicalize().unwrap()
    );
    assert_eq!(
        katabatic::lock::holder(&run.state_root).unwrap(),
        Some(running)
    );
    assert!(run.program.try_wait().unwrap().is_none());
    let log = run.log();
    assert_eq!(count(&log, "signal"), 0, "{log:?}");
    assert_eq!(count(&log, &format!("exit {child}")), 0, "{log:?}");
    drop(run);
    remove_build(&next);
}

#[test]
fn apply_with_no_child_holding_the_turn_exits_zero_once_the_status_names_the_new_build() {
    let mut run = Build {
        check_interval: Some(1),
        ..Build::default()
    }
    .start("apply-waits-idle");
    run.wait_for("a first probe", |log| count(log, "start demand") >= 1);
    let next = Build::default().lay_down("apply-waits-idle-next");
    let next_named = next.canonicalize().unwrap();

    let output = apply_for_real(&run.state_root, &next);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let confirmed = format!("now running {}", next_named.display());
    assert!(stdout.contains(&confirmed), "{stdout}");
    let status = run.status().unwrap();
    assert_eq!(
        status["katabatic"]["build"],
        json!(next_named.to_str().unwrap())
    );
    drop(run);
    remove_build(&next);
}

/// The real `katabatic apply`, left running, with its lines coming through `lines` as written.
fn spawn_apply(state_root: &Path, build: &Path) -> (Child, std::sync::mpsc::Receiver<String>) {
    use std::io::{BufRead, BufReader};
    let mut apply = Command::new(env!("CARGO_BIN_EXE_katabatic"))
        .arg("apply")
        .arg(build)
        .arg("--state-root")
        .arg(state_root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = apply.stdout.take().unwrap();
    let (sender, lines) = std::sync::mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    (apply, lines)
}

/// Reads `lines` until one contains `wanted`, for a bounded time; returns what was read.
fn lines_until(lines: &std::sync::mpsc::Receiver<String>, wanted: &str) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut seen = Vec::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match lines.recv_timeout(left) {
            Ok(line) => {
                let done = line.contains(wanted);
                seen.push(line);
                if done {
                    return seen;
                }
            }
            Err(_) => break,
        }
    }
    panic!("Apply never said {wanted:?}: {seen:?}");
}

#[test]
fn apply_while_a_child_holds_the_starting_turn_says_it_waits_for_the_turn_then_exits_zero() {
    let mut run = Build {
        check_interval: Some(1),
        pool: 2,
        work_demand: 2,
        claim_gated: true,
        ..Build::default()
    }
    .start("apply-waits-turn");
    run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    let next = Build::default().lay_down("apply-waits-turn-next");
    let next_named = next.canonicalize().unwrap();

    let (mut apply, lines) = spawn_apply(&run.state_root, &next);
    let seen = lines_until(&lines, "waiting for the starting turn");
    assert!(apply.try_wait().unwrap().is_none(), "{seen:?}");
    let holder = run.status().unwrap()["pool"]["startingTurn"]["child"]
        .as_u64()
        .unwrap();
    assert!(
        seen.last().unwrap().contains(&format!(
            "waiting for the starting turn held by Child {holder} before it replaces itself"
        )),
        "{seen:?}"
    );
    assert_eq!(
        seen.iter()
            .filter(|l| l.contains("waiting for the starting turn"))
            .count(),
        1
    );

    fs::write(run.root.join("claim-gate"), "").unwrap();
    let status = apply.wait().unwrap();
    // Apply's exit can beat its reader thread's last lines; the channel closes at its EOF.
    let rest: Vec<String> =
        std::iter::from_fn(|| lines.recv_timeout(Duration::from_secs(10)).ok()).collect();

    assert_eq!(status.code(), Some(0), "{seen:?} {rest:?}");
    assert!(
        rest.iter()
            .any(|l| l.contains(&format!("now running {}", next_named.display()))),
        "{rest:?}"
    );
    assert!(
        !rest
            .iter()
            .any(|l| l.contains("waiting for the starting turn")),
        "{rest:?}"
    );
    drop(run);
    remove_build(&next);
}

#[test]
fn apply_of_a_build_whose_program_cannot_start_exits_nonzero_saying_the_replacement_failed() {
    let mut run = Build {
        check_interval: Some(1),
        pool: 1,
        work_demand: 1,
        signals: Some(Signals::ExitOn(1)),
        ..Build::default()
    }
    .start("apply-replacement-fails");
    run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    run.wait_for_event("child-claimed");
    let running = run.root.canonicalize().unwrap();
    // It passes the self-check, then cannot be started once the replacement tries.
    let broken = Build {
        breaks_after_takes_up: true,
        ..Build::default()
    }
    .lay_down("apply-replacement-fails-next");
    let broken_named = broken.canonicalize().unwrap();

    let output = apply_for_real(&run.state_root, &broken);

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("replacement failed"), "{stderr}");
    assert!(stderr.contains("link has moved"), "{stderr}");
    assert!(stderr.contains("stays the Applied build"), "{stderr}");
    assert_eq!(
        fs::read_link(run.state_root.join(katabatic::state_root::APPLIED)).unwrap(),
        broken_named
    );
    let status = run.status().unwrap();
    assert_eq!(
        status["katabatic"]["applied"]["build"],
        json!(broken_named.to_str().unwrap())
    );
    assert_eq!(
        status["katabatic"]["build"],
        json!(running.to_str().unwrap())
    );
    assert!(run.program.try_wait().unwrap().is_none());
    drop(run);
    fs::remove_dir_all(broken).unwrap();
}

#[test]
fn apply_with_a_bound_shorter_than_a_held_turn_exits_nonzero_and_the_replacement_follows() {
    let mut run = Build {
        check_interval: Some(1),
        pool: 2,
        work_demand: 2,
        claim_gated: true,
        apply_wait: Some(600),
        ..Build::default()
    }
    .start("apply-bound");
    run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    // The bound is read from the build being Applied.
    let next = Build {
        apply_wait: Some(2),
        ..Build::default()
    }
    .lay_down("apply-bound-next");
    let next_named = next.canonicalize().unwrap();
    let started = Instant::now();

    let output = apply_for_real(&run.state_root, &next);

    assert!(started.elapsed() >= Duration::from_secs(2));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("link has moved"), "{stderr}");
    assert!(
        stderr.contains("not yet confirmed after 2 seconds"),
        "{stderr}"
    );
    assert!(stderr.contains("stays the Applied build"), "{stderr}");
    assert_eq!(
        fs::read_link(run.state_root.join(katabatic::state_root::APPLIED)).unwrap(),
        next_named
    );

    fs::write(run.root.join("claim-gate"), "").unwrap();
    run.wait_for_status("the new build running", |s| {
        s["katabatic"]["build"] == json!(next_named.to_str().unwrap())
    });
    drop(run);
    remove_build(&next);
}

#[test]
fn a_failure_left_by_an_earlier_apply_of_the_same_build_is_not_the_answer_to_this_one() {
    let mut run = Build {
        check_interval: Some(6),
        pool: 1,
        work_demand: 1,
        signals: Some(Signals::ExitOn(1)),
        ..Build::default()
    }
    .start("apply-stale-failure");
    run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    run.wait_for_event("child-claimed");
    let running = run.root.canonicalize().unwrap();
    let broken = Build {
        breaks_after_takes_up: true,
        apply_wait: Some(9),
        ..Build::default()
    }
    .lay_down("apply-stale-failure-next");

    let first = apply_for_real(&run.state_root, &broken);
    assert_eq!(first.status.code(), Some(1), "{first:?}");
    assert!(
        String::from_utf8_lossy(&first.stderr).contains("replacement failed"),
        "{first:?}"
    );
    // The failed replacement left the wrapper unrunnable; the self-check needs it to run.
    let wrapper = broken.join("bin").join("katabatic");
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();

    // Back and forth within one look of the link, in a later second: the program never sees it
    // leave the broken build, so no new failure is written. The look is far longer than the
    // moves, so it is unlikely to land between them and retry the build.
    std::thread::sleep(Duration::from_millis(1200));
    apply(&run.state_root, &running);
    let second = apply_for_real(&run.state_root, &broken);

    assert_eq!(second.status.code(), Some(1), "{second:?}");
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(
        stderr.contains("not yet confirmed after 9 seconds"),
        "{stderr}"
    );
    assert!(!stderr.contains("replacement failed"), "{stderr}");
    drop(run);
    fs::remove_dir_all(broken).unwrap();
}

#[test]
fn moving_the_link_makes_the_program_say_it_began_waiting_to_replace_itself() {
    let mut run = Build {
        check_interval: Some(1),
        ..Build::default()
    }
    .start("link-moved");
    run.wait_for("a first probe", |log| count(log, "start demand") >= 1);
    let next = Build::default().lay_down("link-moved-next");
    apply(&run.state_root, &next);

    let lines = run.wait_for_event("began-waiting-to-replace-itself");

    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(
        lines[0]["running"],
        json!(run.root.canonicalize().unwrap().to_str().unwrap())
    );
    assert_eq!(
        lines[0]["applied"],
        json!(next.canonicalize().unwrap().to_str().unwrap())
    );
    assert!(
        run.stdout()
            .contains("\"event\":\"began-waiting-to-replace-itself\"")
    );
    assert!(run.program.try_wait().unwrap().is_none());
    drop(run);
    remove_build(&next);
}

#[test]
fn a_program_waiting_to_replace_itself_starts_no_launcher_of_its_build() {
    let mut run = Build {
        check_interval: Some(1),
        work_demand: 1,
        ..Build::default()
    }
    .start("link-moved-quiet");
    run.wait_for("a first probe", |log| count(log, "start demand") >= 1);
    let next = Build::default().lay_down("link-moved-quiet-next");
    apply(&run.state_root, &next);
    run.wait_for_event("began-waiting-to-replace-itself");
    // What was already started when the event was written may still be recorded.
    thread::sleep(Duration::from_millis(500));
    let before = run.log();

    // Several probe intervals (one second each).
    thread::sleep(Duration::from_millis(3500));

    assert_eq!(run.log(), before);
    assert!(run.program.try_wait().unwrap().is_none());
    drop(run);
    remove_build(&next);
}

#[test]
fn while_a_program_waits_to_replace_itself_no_launcher_of_its_build_starts() {
    // A Demand probe, a sweep, a Runtime check and a routine Box build fall due every second, and
    // a second work Demand is ready for the free Slot once the first Child, which holds the
    // starting turn, claims; nothing but that turn makes the program wait.
    let mut run = Build {
        check_interval: Some(1),
        host_check_interval: Some(1),
        sweep_interval: Some(1),
        pool: 2,
        work_demand: 2,
        claim_gated: true,
        ..Build::default()
    }
    .start("waiting-no-launcher");
    run.wait_for("every kind of launcher", |log| {
        count(log, "start dispatch") == 1
            && count(log, "start demand") >= 1
            && count(log, "start late-merges ") >= 1
            && count(log, "start doctor") >= 2
            && count(log, "start build") >= 2
    });
    let next = Build::default().lay_down("waiting-no-launcher-next");
    apply(&run.state_root, &next);
    run.wait_for_event("began-waiting-to-replace-itself");
    // What was already started when the event was written may still be recorded.
    thread::sleep(Duration::from_millis(500));
    let before = run.log();
    let starts = |log: &[String]| log.iter().filter(|l| l.starts_with("start ")).count();

    // Several intervals (one second each) of every launcher.
    thread::sleep(Duration::from_millis(3500));

    assert_eq!(starts(&run.log()), starts(&before), "{:?}", run.log());
    assert!(run.events_named("replaced").is_empty());
    assert!(run.program.try_wait().unwrap().is_none());
    assert!(
        !run.stderr().contains("asked for after starting stopped"),
        "{}",
        run.stderr()
    );

    // The claim frees the starting turn: the second Child is not started, and the program hands
    // the first over.
    fs::write(run.root.join("claim-gate"), "").unwrap();
    run.wait_for_event("replaced");

    assert_eq!(starts(&run.log()), starts(&before), "{:?}", run.log());
    assert!(
        !run.stderr().contains("asked for after starting stopped"),
        "{}",
        run.stderr()
    );
    drop(run);
    remove_build(&next);
}

#[test]
fn a_program_with_no_child_replaces_itself_with_the_applied_build_in_the_same_process() {
    let mut run = Build {
        check_interval: Some(1),
        ..Build::default()
    }
    .start("replace-idle");
    run.wait_for("a first probe", |log| count(log, "start demand") >= 1);
    let next = Build::default().lay_down("replace-idle-next");
    apply(&run.state_root, &next);

    let waiting = run.wait_for_event("began-waiting-to-replace-itself");
    let replaced = run.wait_for_event("replaced");

    assert_eq!(waiting.len(), 1, "{waiting:?}");
    assert_eq!(replaced.len(), 1, "{replaced:?}");
    let old = run.root.canonicalize().unwrap();
    let new = next.canonicalize().unwrap();
    assert_eq!(replaced[0]["old"], json!(old.to_str().unwrap()));
    assert_eq!(replaced[0]["new"], json!(new.to_str().unwrap()));
    assert_eq!(replaced[0]["children"], json!(0));
    let lines = run.event_lines();
    let position = |name: &str| {
        lines
            .iter()
            .position(|l| l.contains(&format!("\"event\":\"{name}\"")))
            .unwrap()
    };
    assert!(
        position("began-waiting-to-replace-itself") < position("replaced"),
        "{lines:?}"
    );
    assert!(run.stdout().contains("\"event\":\"replaced\""));
    // The new build's launcher is probed, and the process is the one that was started.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !fs::read_to_string(next.join("log"))
        .unwrap_or_default()
        .contains("start demand")
    {
        assert!(Instant::now() < deadline, "{:?}", run.stderr());
        thread::sleep(Duration::from_millis(20));
    }
    assert!(run.program.try_wait().unwrap().is_none());
    assert_eq!(
        katabatic::lock::holder(&run.state_root).unwrap(),
        Some(i32::try_from(run.program.id()).unwrap())
    );
    drop(run);
    remove_build(&next);
}

#[test]
fn a_program_replaces_itself_mid_issue_and_the_new_program_ends_the_child_that_crossed() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete"}"#;
    let mut run = Build {
        check_interval: Some(1),
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({
            "STAND_IN_REPORT": format!("{claim}\n"),
            "STAND_IN_SIGNALS": "@ROOT@/signals",
            "STAND_IN_WAIT_FOR": "@ROOT@/release",
            "STAND_IN_REPORT_AFTER": format!("{settled}\n"),
        })),
        ..Build::default()
    }
    .start("replace-mid-issue");
    let log = run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    let child = pid(log
        .iter()
        .find(|l| l.starts_with("start dispatch"))
        .unwrap())
    .to_string();
    run.wait_for_event("child-claimed");
    let next = Build::default().lay_down("replace-mid-issue-next");
    apply(&run.state_root, &next);

    let replaced = run.wait_for_event("replaced");

    assert_eq!(replaced.len(), 1, "{replaced:?}");
    assert_eq!(replaced[0]["children"], json!(1));
    assert!(run.program.try_wait().unwrap().is_none());
    assert_eq!(
        katabatic::lock::holder(&run.state_root).unwrap(),
        Some(i32::try_from(run.program.id()).unwrap())
    );
    assert!(process_exists(&child));
    assert!(run.events_named("child-ended").is_empty());

    fs::write(run.root.join("release"), "").unwrap();
    let ended = &run.wait_for_event("child-ended")[0];

    assert_eq!(ended["issue"], "1", "{ended:?}");
    assert_eq!(ended["exit"], "exited", "{ended:?}");
    assert_eq!(ended["outcome"], "complete", "{ended:?}");
    assert_eq!(ended["stoppedOnRequest"], false, "{ended:?}");
    assert!(run.stdout().contains("\"event\":\"child-ended\""));
    assert_eq!(count(&run.log(), "start dispatch"), 1, "{:?}", run.log());
    let signals = fs::read_to_string(run.root.join("signals")).unwrap();
    assert_eq!(signals, "", "the Child was asked to stop");
    assert!(run.program.try_wait().unwrap().is_none());
    drop(run);
    remove_build(&next);
}

#[test]
fn a_child_handed_across_a_replacement_keeps_its_child_id_in_its_record_and_on_its_later_events() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete"}"#;
    let run = Build {
        check_interval: Some(1),
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({
            "STAND_IN_REPORT": format!("{claim}\n"),
            "STAND_IN_WAIT_FOR": "@ROOT@/release",
            "STAND_IN_REPORT_AFTER": format!("{settled}\n"),
        })),
        ..Build::default()
    }
    .start("replace-child-id");
    let before = run.wait_for_event("child-claimed")[0]["childId"].clone();
    assert!(before.is_string(), "{before:?}");
    let next = Build::default().lay_down("replace-child-id-next");
    apply(&run.state_root, &next);
    run.wait_for_event("replaced");

    let records: Vec<Value> = fs::read_dir(run.state_root.join("children"))
        .unwrap()
        .map(|entry| serde_json::from_slice(&fs::read(entry.unwrap().path()).unwrap()).unwrap())
        .collect();
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["child_id"], before, "{records:?}");

    let id = before.as_str().unwrap();
    assert_eq!(run.child_column(id, "CAST(adopted AS TEXT)").unwrap(), "0");
    assert!(run.events_named("child-adopted").is_empty());

    fs::write(run.root.join("release"), "").unwrap();
    let ended = &run.wait_for_event("child-ended")[0];
    assert_eq!(ended["childId"], before, "{ended:?}");
    assert_eq!(run.child_column(id, "state").unwrap(), "ended");
    assert_eq!(run.child_column(id, "CAST(adopted AS TEXT)").unwrap(), "0");
    drop(run);
    remove_build(&next);
}

/// Makes `build`'s `bin/katabatic` drop the `child_id` of every Child record just before the
/// program takes the Children up across a Handoff, as if an earlier build had written them.
fn strip_child_ids_on_handoff(build: &Path) {
    let tool = |name: &str| {
        std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
            .unwrap()
    };
    let wrapper = build.join("bin").join("katabatic");
    let script = fs::read_to_string(&wrapper).unwrap();
    // The program runs the wrapper with an empty environment, so the tools are named by path.
    // Arguments: run --state-root <root> --handoff <fd> <old>.
    let strip = format!(
        "case \"$4\" in --handoff) for f in \"$3\"/children/*.json; do '{sed}' '/\"child_id\"/d' \"$f\" > \"$f.tmp\" && '{mv}' \"$f.tmp\" \"$f\"; done;; esac\n",
        sed = tool("sed").display(),
        mv = tool("mv").display()
    );
    let script = script.replacen('\n', &format!("\n{strip}"), 1);
    fs::write(&wrapper, script).unwrap();
}

#[test]
fn a_child_handed_across_from_a_record_with_no_identity_gets_one_written_back() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete"}"#;
    let run = Build {
        check_interval: Some(1),
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({
            "STAND_IN_REPORT": format!("{claim}\n"),
            "STAND_IN_WAIT_FOR": "@ROOT@/release",
            "STAND_IN_REPORT_AFTER": format!("{settled}\n"),
        })),
        ..Build::default()
    }
    .start("replace-child-no-id");
    run.wait_for_event("child-claimed");
    let next = Build::default().lay_down("replace-child-no-id-next");
    strip_child_ids_on_handoff(&next);
    apply(&run.state_root, &next);
    run.wait_for_event("replaced");

    let records: Vec<Value> = fs::read_dir(run.state_root.join("children"))
        .unwrap()
        .map(|entry| serde_json::from_slice(&fs::read(entry.unwrap().path()).unwrap()).unwrap())
        .collect();
    assert_eq!(records.len(), 1, "{records:?}");
    let minted = records[0]["child_id"].as_str().expect("a written identity");
    assert_eq!(minted.len(), 36, "{minted}");
    assert_eq!(&minted[14..15], "7", "{minted}");

    fs::write(run.root.join("release"), "").unwrap();
    let ended = &run.wait_for_event("child-ended")[0];
    assert_eq!(ended["childId"], minted, "{ended:?}");
    drop(run);
    remove_build(&next);
}

#[test]
fn a_child_handed_across_from_a_record_with_no_identity_gets_an_adopted_row_from_its_record() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete"}"#;
    // Artificial: the first build gives its Child an identity, so its `child-started` row stays
    // `running` under that id. A real old build writes `child-started` with no `childId` and makes
    // no row; only the adopted row under the minted id is the subject here.
    let run = Build {
        check_interval: Some(1),
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({
            "STAND_IN_REPORT": format!("{claim}\n"),
            "STAND_IN_WAIT_FOR": "@ROOT@/release",
            "STAND_IN_REPORT_AFTER": format!("{settled}\n"),
        })),
        ..Build::default()
    }
    .start("replace-child-no-id-row");
    run.wait_for_event("child-claimed");
    let started = run.events_named("child-started")[0].clone();
    let next = Build::default().lay_down("replace-child-no-id-row-next");
    strip_child_ids_on_handoff(&next);
    apply(&run.state_root, &next);
    run.wait_for_event("replaced");

    let records: Vec<Value> = fs::read_dir(run.state_root.join("children"))
        .unwrap()
        .map(|entry| serde_json::from_slice(&fs::read(entry.unwrap().path()).unwrap()).unwrap())
        .collect();
    let record = &records[0];
    let minted = record["child_id"].as_str().expect("a written identity");
    let adopted = run.wait_for_event("child-adopted");
    assert_eq!(adopted.len(), 1, "{adopted:?}");
    assert_eq!(adopted[0]["childId"], minted, "{adopted:?}");

    let column = |name: &str| run.child_column(minted, name);
    let started_at = katabatic::events::rfc3339(
        std::time::UNIX_EPOCH + Duration::from_secs(record["started_at"].as_u64().unwrap()),
    )
    .unwrap();
    assert_eq!(column("CAST(adopted AS TEXT)").unwrap(), "1");
    assert_eq!(column("state").unwrap(), "running");
    assert_eq!(column("project").unwrap(), started["project"]);
    assert_eq!(column("kind").unwrap(), started["kind"]);
    assert_eq!(
        column("CAST(slot AS TEXT)").unwrap(),
        started["slot"].to_string()
    );
    assert_eq!(column("pin").unwrap(), started["pin"]);
    assert_eq!(
        column("spindrift_version").unwrap(),
        started["spindriftVersion"]
    );
    assert_eq!(
        column("configuration_revision").as_deref(),
        started["configurationRevision"].as_str()
    );
    assert_eq!(
        column("model_account").as_deref(),
        started["modelAccount"].as_str()
    );
    assert_eq!(column("child_log").unwrap(), started["childLog"]);
    assert_eq!(column("started_at").unwrap(), started_at);
    assert_eq!(column("issue").as_deref(), record["issue"].as_str());

    fs::write(run.root.join("release"), "").unwrap();
    run.wait_for_event("child-ended");
    assert_eq!(column("state").unwrap(), "ended");
    assert_eq!(column("ended_by").unwrap(), "katabatic");
    assert_eq!(column("CAST(adopted AS TEXT)").unwrap(), "1");
    drop(run);
    remove_build(&next);
}

#[test]
fn a_child_waiting_out_a_limit_across_a_replacement_ends_its_wait_in_the_new_program() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete"}"#;
    ends_a_crossed_wait_after_release(
        "replace-while-limit-waiting",
        &format!("{claim}\n{settled}\n"),
    );
}

#[test]
fn a_child_waiting_out_a_limit_across_a_replacement_that_exits_ends_its_wait_in_the_new_program() {
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete"}"#;
    ends_a_crossed_wait_after_release(
        "replace-while-limit-waiting-then-exit",
        &format!("{settled}\n"),
    );
}

/// Replaces the program while the Child waits out a limit, then has the Child report
/// `after_release`; the new program must end the wait the old one began.
fn ends_a_crossed_wait_after_release(name: &str, after_release: &str) {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let limit_wait = r#"{"v":1,"event":"limit_wait","reset_at":"2026-03-14T12:30:00Z"}"#;
    let mut run = Build {
        check_interval: Some(1),
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({
            "STAND_IN_REPORT": format!("{claim}\n{limit_wait}\n"),
            "STAND_IN_SIGNALS": "@ROOT@/signals",
            "STAND_IN_WAIT_FOR": "@ROOT@/release",
            "STAND_IN_REPORT_AFTER": after_release,
        })),
        ..Build::default()
    }
    .start(name);
    let log = run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    let child = pid(log
        .iter()
        .find(|l| l.starts_with("start dispatch"))
        .unwrap())
    .to_string();
    run.wait_for_event("child-claimed");
    // The wait is open before the replacement, or the crossing would have nothing to carry.
    let began = run.wait_for_event("waiting-out-a-limit")[0].clone();
    let next = Build::default().lay_down(&format!("{name}-next"));
    apply(&run.state_root, &next);

    let replaced = run.wait_for_event("replaced");

    assert_eq!(replaced.len(), 1, "{replaced:?}");
    assert_eq!(replaced[0]["children"], json!(1));
    assert!(process_exists(&child));
    assert!(run.events_named("child-ended").is_empty());
    assert!(run.events_named("waiting-out-a-limit-ended").is_empty());
    assert_eq!(fs::read_to_string(run.root.join("signals")).unwrap(), "");

    fs::write(run.root.join("release"), "").unwrap();
    let wait_ended = run.wait_for_event("waiting-out-a-limit-ended");
    let ended = &run.wait_for_event("child-ended")[0];

    assert_eq!(wait_ended.len(), 1, "{wait_ended:?}");
    assert_eq!(wait_ended[0]["child"], began["child"], "{wait_ended:?}");
    assert_eq!(wait_ended[0]["issue"], began["issue"], "{wait_ended:?}");
    assert!(
        !wait_ended[0].as_object().unwrap().contains_key("reset"),
        "{wait_ended:?}"
    );
    let events = run.events();
    let position = |name: &str| events.iter().position(|e| e["event"] == name).unwrap();
    assert!(
        position("replaced") < position("waiting-out-a-limit-ended"),
        "{events:?}"
    );
    assert_eq!(
        run.events_named("waiting-out-a-limit").len(),
        1,
        "{events:?}"
    );
    assert_eq!(ended["issue"], "1", "{ended:?}");
    assert_eq!(ended["outcome"], "complete", "{ended:?}");
    assert_eq!(ended["stoppedOnRequest"], false, "{ended:?}");
    assert_eq!(run.events_named("child-claimed").len(), 1);
    assert_eq!(count(&run.log(), "start dispatch"), 1, "{:?}", run.log());
    let signals = fs::read_to_string(run.root.join("signals")).unwrap();
    assert_eq!(signals, "", "the Child was asked to stop");
    drop(run);
    remove_build(&next);
}

#[test]
fn a_child_not_waiting_out_a_limit_across_a_replacement_is_never_reported_as_waiting() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete"}"#;
    let mut run = Build {
        check_interval: Some(1),
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({
            "STAND_IN_REPORT": format!("{claim}\n"),
            "STAND_IN_SIGNALS": "@ROOT@/signals",
            "STAND_IN_WAIT_FOR": "@ROOT@/release",
            "STAND_IN_REPORT_AFTER": format!("{claim}\n{settled}\n"),
        })),
        ..Build::default()
    }
    .start("replace-while-not-limit-waiting");
    run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    run.wait_for_event("child-claimed");
    let next = Build::default().lay_down("replace-while-not-limit-waiting-next");
    apply(&run.state_root, &next);
    run.wait_for_event("replaced");

    fs::write(run.root.join("release"), "").unwrap();
    // The Child's second Box line reaches the new program before its end does, so a wait the
    // crossing wrongly carried would have been reported by then.
    let ended = &run.wait_for_event("child-ended")[0];

    assert_eq!(run.events_named("box-started").len(), 2);
    assert_eq!(ended["outcome"], "complete", "{ended:?}");
    assert_eq!(ended["stoppedOnRequest"], false, "{ended:?}");
    assert!(
        run.events_named("waiting-out-a-limit").is_empty(),
        "{:?}",
        run.event_lines()
    );
    assert!(
        run.events_named("waiting-out-a-limit-ended").is_empty(),
        "{:?}",
        run.event_lines()
    );
    assert_eq!(run.events_named("child-claimed").len(), 1);
    assert_eq!(count(&run.log(), "start dispatch"), 1, "{:?}", run.log());
    assert_eq!(fs::read_to_string(run.root.join("signals")).unwrap(), "");
    drop(run);
    remove_build(&next);
}

#[test]
fn the_status_file_names_the_older_build_of_a_child_that_crossed_until_it_ends() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete"}"#;
    let mut run = Build {
        check_interval: Some(1),
        pool: 2,
        work_demand: 1,
        dispatch: Some(json!({
            "STAND_IN_REPORT": format!("{claim}\n"),
            "STAND_IN_WAIT_FOR": "@ROOT@/release",
            "STAND_IN_REPORT_AFTER": format!("{settled}\n"),
        })),
        ..Build::default()
    }
    .start("status-older-build");
    run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    run.wait_for_event("child-claimed");
    let before = run.wait_for_status("the first Child", |s| {
        s["children"].as_array().is_some_and(|c| c.len() == 1)
    });
    let old = before["katabatic"]["build"].clone();
    let first = before["children"][0].clone();
    assert_eq!(
        before["projects"][0]["olderBuildChildren"],
        json!([]),
        "{before}"
    );
    let next = Build {
        pool: 2,
        work_demand: 2,
        dispatch: Some(json!({ "STAND_IN_WAIT_FOR": "@ROOT@/release" })),
        ..Build::default()
    }
    .lay_down("status-older-build-next");
    apply(&run.state_root, &next);

    run.wait_for_event("replaced");
    let status = run.wait_for_status("both Children", |s| {
        s["children"].as_array().is_some_and(|c| c.len() == 2)
    });

    let project = &status["projects"][0];
    assert_eq!(project["running"], json!(2), "{status}");
    assert_eq!(
        project["olderBuildChildren"],
        json!([{ "child": first["child"], "slot": first["slot"], "build": old }]),
        "{status}"
    );
    assert_ne!(status["katabatic"]["build"], old, "{status}");

    fs::write(run.root.join("release"), "").unwrap();
    run.wait_for_event("child-ended");
    let status = run.wait_for_status("no older Child", |s| {
        s["projects"][0]["olderBuildChildren"] == json!([])
    });
    assert_eq!(status["projects"][0]["running"], json!(1), "{status}");
    drop(run);
    remove_build(&next);
}

/// The targets of the links in the State root's `roots/`, none when it is absent.
fn rooted_builds(state_root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(state_root.join(katabatic::old_roots::DIR)) else {
        return Vec::new();
    };
    // The running program renames a `.new.<pid>` link into place and removes links while this
    // reads, so a listed entry may be gone by the time it is read.
    let mut targets: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with(".new."))
        .filter_map(|entry| fs::read_link(entry.path()).ok())
        .collect();
    targets.sort();
    targets
}

#[test]
fn an_older_build_stays_rooted_while_a_child_that_crossed_runs_and_is_let_go_when_it_ends() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete"}"#;
    let mut run = Build {
        check_interval: Some(1),
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({
            "STAND_IN_REPORT": format!("{claim}\n"),
            "STAND_IN_WAIT_FOR": "@ROOT@/release",
            "STAND_IN_REPORT_AFTER": format!("{settled}\n"),
        })),
        ..Build::default()
    }
    .start("older-build-rooted");
    run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    run.wait_for_event("child-claimed");
    assert_eq!(rooted_builds(&run.state_root), Vec::<PathBuf>::new());
    let old = run.root.canonicalize().unwrap();
    let next = Build::default().lay_down("older-build-rooted-next");
    apply(&run.state_root, &next);

    run.wait_for_event("replaced");
    let deadline = Instant::now() + Duration::from_secs(10);
    while rooted_builds(&run.state_root) != vec![old.clone()] {
        assert!(Instant::now() < deadline, "{:?}", run.stderr());
        thread::sleep(Duration::from_millis(20));
    }

    fs::write(run.root.join("release"), "").unwrap();
    run.wait_for_event("child-ended");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !rooted_builds(&run.state_root).is_empty() {
        assert!(Instant::now() < deadline, "{:?}", run.stderr());
        thread::sleep(Duration::from_millis(20));
    }
    drop(run);
    remove_build(&next);
}

/// A build whose one Child claims `issue` and then waits for `release` in the build's own
/// directory; the pool leaves room for the Children of earlier builds it takes up.
fn build_with_a_waiting_child(issue: &str) -> Build {
    let claim = format!(
        r#"{{"v":1,"event":"box","issue":"{issue}","phase":"initial","pass_log":"pass-{issue}.log"}}"#
    );
    let settled = format!(r#"{{"v":1,"event":"settled","issue":"{issue}","state":"complete"}}"#);
    Build {
        check_interval: Some(1),
        pool: 3,
        work_demand: 1,
        dispatch: Some(json!({
            "STAND_IN_REPORT": format!("{claim}\n"),
            "STAND_IN_WAIT_FOR": "@ROOT@/release",
            "STAND_IN_REPORT_AFTER": format!("{settled}\n"),
        })),
        ..Build::default()
    }
}

/// Waits until the State root's roots are exactly `wanted`.
fn wait_for_rooted_builds(run: &Run, wanted: &[PathBuf]) {
    let mut wanted = wanted.to_vec();
    wanted.sort();
    let deadline = Instant::now() + Duration::from_secs(10);
    while rooted_builds(&run.state_root) != wanted {
        assert!(
            Instant::now() < deadline,
            "rooted {:?}, wanted {wanted:?}: {:?}",
            rooted_builds(&run.state_root),
            run.stderr()
        );
        thread::sleep(Duration::from_millis(20));
    }
}

/// Waits until the build's launcher has started a dispatch Child.
fn wait_for_a_dispatch_child(run: &Run, build: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !fs::read_to_string(build.join("log"))
        .unwrap_or_default()
        .contains("start dispatch")
    {
        assert!(Instant::now() < deadline, "{:?}", run.stderr());
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn with_children_of_two_older_builds_running_each_build_is_rooted_until_its_last_child_ends() {
    let mut run = build_with_a_waiting_child("1").start("two-older-builds");
    run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    run.wait_for_event("child-claimed");
    let first = run.root.canonicalize().unwrap();
    let second = build_with_a_waiting_child("2").lay_down("two-older-builds-second");
    let last = Build::default().lay_down("two-older-builds-last");
    apply(&run.state_root, &second);
    wait_for_rooted_builds(&run, std::slice::from_ref(&first));
    wait_for_a_dispatch_child(&run, &second);
    let second_built = second.canonicalize().unwrap();

    apply(&run.state_root, &last);

    wait_for_rooted_builds(&run, &[first.clone(), second_built.clone()]);
    fs::write(run.root.join("release"), "").unwrap();
    wait_for_rooted_builds(&run, &[second_built]);
    fs::write(second.join("release"), "").unwrap();
    wait_for_rooted_builds(&run, &[]);
    drop(run);
    remove_build(&second);
    remove_build(&last);
}

#[test]
fn a_root_that_could_not_be_made_is_made_later_while_the_child_still_runs() {
    let mut run = build_with_a_waiting_child("1").start("root-made-later");
    run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    run.wait_for_event("child-claimed");
    let old = run.root.canonicalize().unwrap();
    let roots = run.state_root.join(katabatic::old_roots::DIR);
    fs::remove_dir_all(&roots).unwrap();
    fs::write(&roots, "").unwrap();
    let next = Build {
        check_interval: Some(1),
        ..Build::default()
    }
    .lay_down("root-made-later-next");
    apply(&run.state_root, &next);
    run.wait_for_event("replaced");
    // The new build tries its roots right after saying so; let that fail before clearing the way.
    thread::sleep(Duration::from_millis(500));
    assert!(run.stderr().contains("cannot make"), "{:?}", run.stderr());

    fs::remove_file(&roots).unwrap();

    wait_for_rooted_builds(&run, &[old]);
    assert!(run.program.try_wait().unwrap().is_none());
    fs::write(run.root.join("release"), "").unwrap();
    wait_for_rooted_builds(&run, &[]);
    drop(run);
    remove_build(&next);
}

#[test]
fn applying_back_to_an_older_build_with_a_running_child_roots_it_by_the_link_alone() {
    let mut run = build_with_a_waiting_child("1").start("applied-back");
    run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    run.wait_for_event("child-claimed");
    let first = run.root.canonicalize().unwrap();
    let second = build_with_a_waiting_child("2").lay_down("applied-back-second");
    apply(&run.state_root, &second);
    wait_for_rooted_builds(&run, std::slice::from_ref(&first));
    wait_for_a_dispatch_child(&run, &second);
    let second_built = second.canonicalize().unwrap();

    apply(&run.state_root, &first);

    wait_for_rooted_builds(&run, &[second_built]);
    fs::write(second.join("release"), "").unwrap();
    wait_for_rooted_builds(&run, &[]);
    assert!(run.program.try_wait().unwrap().is_none());
    drop(run);
    remove_build(&second);
}

#[test]
fn a_build_that_takes_up_no_children_is_replaced_in_only_once_no_child_runs() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete"}"#;
    let mut run = Build {
        check_interval: Some(1),
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({
            "STAND_IN_REPORT": format!("{claim}\n"),
            "STAND_IN_SIGNALS": "@ROOT@/signals",
            "STAND_IN_WAIT_FOR": "@ROOT@/release",
            "STAND_IN_REPORT_AFTER": format!("{settled}\n"),
        })),
        ..Build::default()
    }
    .start("replace-by-older");
    let log = run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    let child = pid(log
        .iter()
        .find(|l| l.starts_with("start dispatch"))
        .unwrap())
    .to_string();
    run.wait_for_event("child-claimed");
    let running = run.program.id();
    let older = Build {
        takes_up_no_children: true,
        ..Build::default()
    }
    .lay_down("replace-by-older-next");
    apply(&run.state_root, &older);

    let began = run.wait_for_event("began-waiting-to-replace-itself");
    // Several link-check intervals (one second each).
    thread::sleep(Duration::from_millis(3500));

    assert_eq!(began.len(), 1, "{began:?}");
    assert!(run.events_named("replaced").is_empty());
    assert!(process_exists(&child));
    let stderr = run.stderr();
    assert_eq!(
        stderr.matches("takes up no Children").count(),
        1,
        "{stderr}"
    );
    assert!(
        stderr.contains(older.canonicalize().unwrap().to_str().unwrap()),
        "{stderr}"
    );

    fs::write(run.root.join("release"), "").unwrap();
    let ended = &run.wait_for_event("child-ended")[0];
    let replaced = run.wait_for_event("replaced");

    assert_eq!(ended["outcome"], "complete", "{ended:?}");
    assert_eq!(replaced.len(), 1, "{replaced:?}");
    assert_eq!(replaced[0]["children"], json!(0));
    assert_eq!(
        fs::read_to_string(run.root.join("signals")).unwrap(),
        "",
        "the Child was asked to stop"
    );
    assert_eq!(run.program.id(), running);
    assert!(run.program.try_wait().unwrap().is_none());
    drop(run);
    remove_build(&older);
}

/// Makes `build`'s wrapper point the State root's link at `target` when it is started to take
/// over from another program, before anything else: the link moves between the program's start
/// and its first look.
fn repoint_the_link_on_handoff(build: &Path, state_root: &Path, target: &Path) {
    // The program runs the wrapper with an empty environment, so `ln` is named by its path.
    let ln = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("ln"))
        .find(|ln| ln.is_file())
        .unwrap();
    let wrapper = build.join("bin").join("katabatic");
    let script = fs::read_to_string(&wrapper).unwrap();
    let repoint = format!(
        "case \"$*\" in *--handoff*) '{}' -sfn '{}' '{}';; esac\n",
        ln.display(),
        target.display(),
        state_root.join(katabatic::state_root::APPLIED).display()
    );
    fs::write(&wrapper, script.replacen('\n', &format!("\n{repoint}"), 1)).unwrap();
}

#[test]
fn a_program_that_finds_the_link_moved_on_start_starts_nothing_and_replaces_itself_once_its_children_end()
 {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete"}"#;
    let mut run = Build {
        check_interval: Some(1),
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({
            "STAND_IN_REPORT": format!("{claim}\n"),
            "STAND_IN_SIGNALS": "@ROOT@/signals",
            "STAND_IN_WAIT_FOR": "@ROOT@/release",
            "STAND_IN_REPORT_AFTER": format!("{settled}\n"),
        })),
        ..Build::default()
    }
    .start("moved-on-start");
    let log = run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    let child = pid(log
        .iter()
        .find(|l| l.starts_with("start dispatch"))
        .unwrap())
    .to_string();
    run.wait_for_event("child-claimed");
    let running = run.program.id();
    // Would start probes, box builds and more Children, and looks at the link only once a minute.
    let newer = Build {
        check_interval: Some(60),
        pool: 3,
        work_demand: 3,
        ..Build::default()
    }
    .lay_down("moved-on-start-newer");
    let older = Build {
        takes_up_no_children: true,
        ..Build::default()
    }
    .lay_down("moved-on-start-older");
    repoint_the_link_on_handoff(&newer, &run.state_root, &older);
    apply(&run.state_root, &newer);

    let replaced = run.wait_for_event("replaced");
    // The old program's own began-waiting event names the newer build, so it is told apart.
    let older_named = older.canonicalize().unwrap();
    let began = run.wait_for_event_where("began-waiting-to-replace-itself", |e| {
        e["applied"] == older_named.to_str().unwrap()
    });
    thread::sleep(Duration::from_millis(1500));

    assert_eq!(replaced.len(), 1, "{replaced:?}");
    assert_eq!(replaced[0]["children"], json!(1));
    assert_eq!(began.len(), 1, "{began:?}");
    let started = fs::read_to_string(newer.join("log")).unwrap_or_default();
    assert!(!started.contains("start "), "{started}");
    assert_eq!(count(&run.log(), "start dispatch"), 1, "{:?}", run.log());
    assert_eq!(run.events_named("replaced").len(), 1);
    assert!(process_exists(&child));

    fs::write(run.root.join("release"), "").unwrap();
    let ended = &run.wait_for_event("child-ended")[0];
    let replaced = run.wait_for_event_where("replaced", |e| e["children"] == json!(0));

    assert_eq!(ended["outcome"], "complete", "{ended:?}");
    assert_eq!(replaced.len(), 1, "{replaced:?}");
    assert_eq!(
        replaced[0]["new"],
        older.canonicalize().unwrap().to_str().unwrap()
    );
    assert_eq!(fs::read_to_string(run.root.join("signals")).unwrap(), "");
    assert_eq!(run.program.id(), running);
    assert!(run.program.try_wait().unwrap().is_none());
    drop(run);
    remove_build(&newer);
    remove_build(&older);
}

#[test]
fn a_program_that_finds_the_link_moved_on_start_with_no_children_replaces_itself_at_once() {
    let mut run = Build {
        check_interval: Some(1),
        ..Build::default()
    }
    .start("moved-on-start-idle");
    run.wait_for("a first probe", |log| count(log, "start demand") >= 1);
    let running = run.program.id();
    // Its link watcher looks only once an hour, so it cannot be what moves the program on.
    let newer = Build {
        check_interval: Some(3600),
        disabled: true,
        ..Build::default()
    }
    .lay_down("moved-on-start-idle-newer");
    let older = Build {
        takes_up_no_children: true,
        ..Build::default()
    }
    .lay_down("moved-on-start-idle-older");
    repoint_the_link_on_handoff(&newer, &run.state_root, &older);
    apply(&run.state_root, &newer);

    let replaced = run.wait_for_event_where("replaced", |e| {
        e["new"] == older.canonicalize().unwrap().to_str().unwrap()
    });

    assert_eq!(replaced.len(), 1, "{replaced:?}");
    assert_eq!(replaced[0]["children"], json!(0));
    let started = fs::read_to_string(newer.join("log")).unwrap_or_default();
    assert!(!started.contains("start "), "{started}");
    assert_eq!(run.program.id(), running);
    assert!(run.program.try_wait().unwrap().is_none());
    drop(run);
    remove_build(&newer);
    remove_build(&older);
}

/// Lets a Child's record be written (`true`) or not: a directory without write permission refuses
/// the temporary file a record is written through.
fn allow_records_to_be_written(state_root: &Path, allow: bool) {
    use std::os::unix::fs::PermissionsExt;
    let mode = if allow { 0o755 } else { 0o555 };
    fs::set_permissions(children_dir(state_root), fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn a_program_that_cannot_write_the_records_keeps_its_children_and_replaces_itself_once_it_can() {
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: root writes to a directory without write permission");
        return;
    }
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let fix = r#"{"v":1,"event":"box","issue":"1","phase":"fix","pass_log":"pass-2.log"}"#;
    let mut run = Build {
        check_interval: Some(1),
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({
            "STAND_IN_REPORT": format!("{claim}\n"),
            "STAND_IN_SIGNALS": "@ROOT@/signals",
            "STAND_IN_EXIT_ON_SIGNAL": "1",
            "STAND_IN_HANG": "1",
            "STAND_IN_WAIT_FOR": "@ROOT@/release",
            "STAND_IN_REPORT_AFTER": format!("{fix}\n"),
        })),
        ..Build::default()
    }
    .start("replace-unwritable-records");
    let log = run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    let child = pid(log
        .iter()
        .find(|l| l.starts_with("start dispatch"))
        .unwrap())
    .to_string();
    run.wait_for_event("child-claimed");
    allow_records_to_be_written(&run.state_root, false);
    let next = Build::default().lay_down("replace-unwritable-records-next");
    apply(&run.state_root, &next);

    let deadline = Instant::now() + Duration::from_secs(10);
    while !run
        .stderr()
        .contains("cannot hand the Children over, not replacing yet")
    {
        assert!(Instant::now() < deadline, "{:?}", run.stderr());
        thread::sleep(Duration::from_millis(20));
    }
    thread::sleep(Duration::from_millis(1500));

    assert!(run.events_named("replaced").is_empty());
    assert!(run.program.try_wait().unwrap().is_none());
    assert!(process_exists(&child));

    allow_records_to_be_written(&run.state_root, true);
    fs::write(run.root.join("release"), "").unwrap();
    let replaced = run.wait_for_event("replaced");

    assert_eq!(replaced.len(), 1, "{replaced:?}");
    assert_eq!(replaced[0]["children"], json!(1));
    assert_eq!(
        katabatic::lock::holder(&run.state_root).unwrap(),
        Some(i32::try_from(run.program.id()).unwrap())
    );
    assert!(process_exists(&child));
    assert_eq!(fs::read_to_string(run.root.join("signals")).unwrap(), "");
    assert!(run.events_named("child-ended").is_empty());

    run.signal_program("TERM");
    let status = run.wait_for_exit(Duration::from_secs(10));
    assert!(status.success(), "{status}");
    let ended = run.wait_for_event("child-ended");
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(
        fs::read_to_string(run.root.join("signals")).unwrap(),
        "TERM\n"
    );
    remove_build(&next);
}

#[test]
fn a_new_program_that_fails_after_taking_up_its_children_exits_non_zero_and_the_next_start_aborts_them()
 {
    let mut first = Build {
        check_interval: Some(1),
        pool: 1,
        work_demand: 3,
        signals: Some(Signals::ExitOn(2)),
        ..Build::default()
    }
    .start("fail-after-take-up");
    let log = first.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    let child = pid(log
        .iter()
        .find(|l| l.starts_with("start dispatch"))
        .unwrap())
    .to_string();
    first.wait_for_event("child-claimed");
    // A build whose description cannot be read: the program fails only after it took the Child up.
    let broken = Build::default().lay_down("fail-after-take-up-broken");
    fs::write(broken.join("description.json"), "not a description").unwrap();
    apply(&first.state_root, &broken);

    let status = first.wait_for_exit(Duration::from_secs(10));

    assert_eq!(status.code(), Some(1), "{status}");
    assert!(process_exists(&child));
    let log = first.log();
    assert_eq!(count(&log, "signal "), 0, "{log:?}");
    let mut second = Build {
        pool: 1,
        work_demand: 3,
        state_root: Some(first.state_root.clone()),
        ..Build::default()
    }
    .start("fail-after-take-up-restart");

    second.wait_for("a probe", |log| count(log, "start demand") > 0);

    let left = first.log();
    let ends: Vec<&String> = left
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
        "{left:?}"
    );
    assert_eq!(second.events_named("leftover-child-ended").len(), 1);
    drop(second);
    remove_build(&broken);
}

#[test]
fn a_stop_request_after_a_replacement_reaches_the_child_that_crossed() {
    let mut run = Build {
        check_interval: Some(1),
        pool: 1,
        work_demand: 1,
        signals: Some(Signals::ExitOn(1)),
        ..Build::default()
    }
    .start("stop-after-replace");
    let log = run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    let child = pid(log
        .iter()
        .find(|l| l.starts_with("start dispatch"))
        .unwrap())
    .to_string();
    run.wait_for_event("child-claimed");
    let next = Build::default().lay_down("stop-after-replace-next");
    apply(&run.state_root, &next);
    run.wait_for_event("replaced");

    run.signal_program("TERM");

    let status = run.wait_for_exit(Duration::from_secs(10));
    assert!(status.success(), "{status}");
    let log = run.log();
    assert!(
        log.contains(&format!("signal TERM {child}")) && log.contains(&format!("exit {child}")),
        "{log:?}"
    );
    let ended = &run.wait_for_event("child-ended")[0];
    // The program's stop is a drain (SIGTERM only); `stoppedOnRequest` is true only once the
    // abort (SIGINT) reaches a running launcher.
    assert_eq!(ended["stoppedOnRequest"], false, "{ended:?}");
    remove_build(&next);
}

#[test]
fn a_handoff_that_cannot_write_its_queue_reports_the_count_lost_and_does_not_carry_it_across() {
    let state_root = scratch_dir("handoff-loses-queue").join("state");
    // A directory where the database should be: every open fails until it is removed.
    fs::create_dir_all(state_root.join("katabatic.db")).unwrap();
    let run = Build {
        check_interval: Some(1),
        pool: 1,
        work_demand: 1,
        state_root: Some(state_root.clone()),
        ..Build::default()
    }
    .start("handoff-loses-queue");
    run.wait_for_stdout_event_where("child-started", |_| true);
    let next = Build::default().lay_down("handoff-loses-queue-next");
    apply(&run.state_root, &next);
    run.wait_for_stdout_event_where("replaced", |_| true);

    let stderr = run.stderr();
    let lost: usize = stderr
        .lines()
        .find(|l| l.contains("lost to the Handoff"))
        .unwrap_or_else(|| panic!("no loss line in {stderr:?}"))
        .split_whitespace()
        .find_map(|word| word.parse().ok())
        .expect("a count");
    assert!(lost > 0, "{stderr:?}");
    // The new program's own queue goes in once the database can be written; the old one's
    // events never do.
    fs::remove_dir(state_root.join("katabatic.db")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !run
        .try_event_column()
        .is_ok_and(|events| run.stdout().lines().count() == events.len() + lost)
    {
        assert!(
            Instant::now() < deadline,
            "{lost} lost, {:?} in the database of {} on stdout, {:?}",
            run.try_event_column().map(|events| events.len()),
            run.stdout().lines().count(),
            run.stderr()
        );
        thread::sleep(Duration::from_millis(50));
    }
    remove_build(&next);
}

#[test]
fn a_stop_signal_during_the_handoffs_event_drain_is_not_lost() {
    let state_root = scratch_dir("stop-during-handoff-drain").join("state");
    fs::create_dir_all(&state_root).unwrap();
    // Each queued event waits out the busy timeout, so the drain before the exec is long.
    let blocker = rusqlite::Connection::open(state_root.join("katabatic.db")).unwrap();
    blocker.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let mut run = Build {
        check_interval: Some(1),
        pool: 1,
        work_demand: 1,
        signals: Some(Signals::ExitOn(1)),
        state_root: Some(state_root),
        ..Build::default()
    }
    .start("stop-during-handoff-drain");
    run.wait_for_within("the Child to start", Duration::from_secs(10), |log| {
        log.iter().any(|l| l.starts_with("start dispatch"))
    });
    let next = Build::default().lay_down("stop-during-handoff-drain-next");
    apply(&run.state_root, &next);

    // A crossing in the record is written just before the program replaces itself.
    let deadline = Instant::now() + Duration::from_secs(30);
    while !fs::read_dir(run.state_root.join("children"))
        .into_iter()
        .flatten()
        .filter_map(|entry| fs::read(entry.ok()?.path()).ok())
        .filter_map(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .any(|record| !record["crossing"].is_null())
    {
        assert!(Instant::now() < deadline, "the Handoff never began");
        thread::sleep(Duration::from_millis(20));
    }
    run.signal_program("TERM");
    blocker.execute_batch("ROLLBACK").unwrap();

    let status = run.wait_for_exit(Duration::from_secs(60));
    assert!(status.success(), "{status}");
    assert!(
        run.events_named("replaced").is_empty(),
        "{:?}",
        run.events()
    );
    remove_build(&next);
}

#[test]
fn a_claim_written_just_before_a_replacement_and_a_settle_just_after_are_each_printed_once() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    // Written in the same breath as the claim, so it is queued behind it while the claim, which
    // ends the starting turn, is what lets the program replace itself.
    let fix = r#"{"v":1,"event":"box","issue":"1","phase":"fix","pass_log":"pass-2.log"}"#;
    let settled = r#"{"v":1,"event":"settled","issue":"1","state":"complete"}"#;
    let mut run = Build {
        check_interval: Some(1),
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({
            "STAND_IN_STDOUT_WAIT_FOR": "@ROOT@/go",
            "STAND_IN_REPORT": format!("{claim}\n{fix}\n"),
            "STAND_IN_WAIT_FOR": "@ROOT@/release",
            "STAND_IN_REPORT_AFTER": format!("{settled}\n"),
        })),
        ..Build::default()
    }
    .start("replace-around-claim");
    run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    let next = Build::default().lay_down("replace-around-claim-next");
    apply(&run.state_root, &next);
    // The Child holds the starting turn until its claim, so the program is already waiting to
    // replace itself when the claim lands, and replaces itself the moment it is handled.
    run.wait_for_event("began-waiting-to-replace-itself");
    fs::write(run.root.join("go"), "").unwrap();
    run.wait_for_event("replaced");

    fs::write(run.root.join("release"), "").unwrap();
    run.wait_for_event("child-ended");

    let ended = run.events_named("child-ended");
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0]["outcome"], "complete", "{ended:?}");
    let stdout = run.stdout();
    for event in ["child-claimed", "child-ended"] {
        let line = format!("\"event\":\"{event}\"");
        assert_eq!(stdout.matches(&line).count(), 1, "{event}: {stdout}");
    }
    let fixes: Vec<Value> = run
        .events_named("box-started")
        .into_iter()
        .filter(|e| e["phase"] == "fix")
        .collect();
    assert_eq!(fixes.len(), 1, "{:?}", run.event_lines());
    assert_eq!(stdout.matches("\"phase\":\"fix\"").count(), 1, "{stdout}");
    drop(run);
    remove_build(&next);
}

#[test]
fn an_apply_while_a_child_holds_the_starting_turn_replaces_nothing_until_it_claims() {
    let mut run = Build {
        check_interval: Some(1),
        pool: 2,
        work_demand: 2,
        claim_gated: true,
        ..Build::default()
    }
    .start("replace-awaits-claim");
    run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    let next = Build::default().lay_down("replace-awaits-claim-next");
    apply(&run.state_root, &next);
    run.wait_for_event("began-waiting-to-replace-itself");

    // Several probe and check intervals, each a second: a free Slot and the Applied build would
    // both have acted by now if the turn did not hold them.
    thread::sleep(Duration::from_millis(3500));

    assert!(run.events_named("replaced").is_empty());
    assert_eq!(count(&run.log(), "start dispatch"), 1, "{:?}", run.log());
    assert!(run.program.try_wait().unwrap().is_none());

    fs::write(run.root.join("claim-gate"), "").unwrap();
    let replaced = run.wait_for_event("replaced");

    assert_eq!(replaced.len(), 1, "{replaced:?}");
    assert_eq!(replaced[0]["children"], json!(1));
    assert_eq!(count(&run.log(), "start dispatch"), 1, "{:?}", run.log());
    drop(run);
    remove_build(&next);
}

#[test]
fn a_stop_request_during_the_wait_cancels_the_replacement_and_the_next_start_runs_the_applied_build()
 {
    let mut run = Build {
        check_interval: Some(1),
        pool: 2,
        work_demand: 2,
        claim_gated: true,
        signals: Some(Signals::ExitOn(1)),
        ..Build::default()
    }
    .start("stop-during-wait");
    run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    let next = Build {
        pool: 1,
        work_demand: 1,
        ..Build::default()
    }
    .lay_down("stop-during-wait-next");
    let state_root = run.state_root.clone();
    apply(&state_root, &next);
    run.wait_for_event("began-waiting-to-replace-itself");

    run.signal_program("TERM");

    let status = run.wait_for_exit(Duration::from_secs(10));
    assert!(status.success(), "{status}");
    let lines = run.event_lines();
    let position = |name: &str| {
        lines
            .iter()
            .position(|l| l.contains(&format!("\"event\":\"{name}\"")))
    };
    let cancelled = run.events_named("replacement-cancelled");
    assert_eq!(cancelled.len(), 1, "{lines:?}");
    assert_eq!(
        cancelled[0]["applied"],
        json!(next.canonicalize().unwrap().to_str().unwrap())
    );
    assert_eq!(run.events_named("stopping").len(), 1, "{lines:?}");
    assert!(position("replacement-cancelled") < position("stopping"));
    assert!(run.events_named("replaced").is_empty());
    drop(run);

    let again = Build {
        pool: 1,
        work_demand: 1,
        state_root: Some(state_root.clone()),
        nothing_applied: true,
        ..Build::default()
    }
    .start("stop-during-wait-again");
    let deadline = Instant::now() + Duration::from_secs(20);
    while count(&log_in(&next), "start dispatch") == 0 {
        assert!(Instant::now() < deadline, "{:?}", again.stderr());
        thread::sleep(Duration::from_millis(20));
    }
    assert!(again.log().is_empty(), "{:?}", again.log());
    drop(again);
    remove_build(&next);
}

#[test]
fn a_second_apply_during_the_wait_ends_on_the_build_it_names() {
    let mut run = Build {
        check_interval: Some(1),
        pool: 2,
        work_demand: 2,
        claim_gated: true,
        ..Build::default()
    }
    .start("replace-twice");
    run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    let second = Build::default().lay_down("replace-twice-second");
    let third = Build::default().lay_down("replace-twice-third");
    apply(&run.state_root, &second);
    run.wait_for_event("began-waiting-to-replace-itself");
    apply(&run.state_root, &third);
    // Two check intervals, each a second: the watcher has seen the move by now.
    thread::sleep(Duration::from_millis(2500));
    assert!(run.events_named("replaced").is_empty());

    fs::write(run.root.join("claim-gate"), "").unwrap();
    let replaced = run.wait_for_event("replaced");

    assert_eq!(replaced.len(), 1, "{replaced:?}");
    let third_named = third.canonicalize().unwrap();
    assert_eq!(replaced[0]["new"], json!(third_named.to_str().unwrap()));
    assert_eq!(run.events_named("began-waiting-to-replace-itself").len(), 1);
    drop(run);
    remove_build(&second);
    remove_build(&third);
}

#[test]
fn moving_the_link_back_to_the_running_build_cancels_the_replacement_and_children_start_again() {
    let mut run = Build {
        check_interval: Some(1),
        pool: 2,
        work_demand: 2,
        claim_gated: true,
        ..Build::default()
    }
    .start("replace-cancelled");
    run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    let running = run.program.id();
    let next = Build::default().lay_down("replace-cancelled-next");
    let old = run.root.canonicalize().unwrap();
    apply(&run.state_root, &next);
    run.wait_for_event("began-waiting-to-replace-itself");
    apply(&run.state_root, &old);

    let cancelled = run.wait_for_event("replacement-cancelled");
    fs::write(run.root.join("claim-gate"), "").unwrap();
    run.wait_for("more dispatch Children", |log| {
        count(log, "start dispatch") > 1
    });

    assert_eq!(cancelled.len(), 1, "{cancelled:?}");
    assert_eq!(cancelled[0]["running"], json!(old.to_str().unwrap()));
    let next_named = next.canonicalize().unwrap();
    assert_eq!(cancelled[0]["applied"], json!(next_named.to_str().unwrap()));
    assert!(run.events_named("replaced").is_empty());
    assert_eq!(run.program.id(), running);
    assert!(run.program.try_wait().unwrap().is_none());
    drop(run);
    remove_build(&next);
}

#[test]
fn a_link_moved_back_before_the_watcher_looks_cancels_once_at_the_claim() {
    let mut run = Build {
        check_interval: Some(3),
        pool: 2,
        work_demand: 2,
        claim_gated: true,
        ..Build::default()
    }
    .start("replace-cancelled-at-claim");
    run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    let running = run.program.id();
    let next = Build::default().lay_down("replace-cancelled-at-claim-next");
    let old = run.root.canonicalize().unwrap();
    apply(&run.state_root, &next);
    run.wait_for_event("began-waiting-to-replace-itself");
    // The watcher looks only every three seconds: the claim lands, and the program is ready to
    // cross, with the link already back on the running build and the move unseen.
    apply(&run.state_root, &old);
    fs::write(run.root.join("claim-gate"), "").unwrap();

    let cancelled = run.wait_for_event("replacement-cancelled");
    run.wait_for("more dispatch Children", |log| {
        count(log, "start dispatch") > 1
    });
    // The watcher's look at the link, which names the running build, changes nothing.
    thread::sleep(Duration::from_millis(3500));

    assert_eq!(cancelled.len(), 1, "{cancelled:?}");
    assert_eq!(run.events_named("replacement-cancelled").len(), 1);
    assert!(run.events_named("replaced").is_empty());
    assert_eq!(run.events_named("began-waiting-to-replace-itself").len(), 1);
    assert_eq!(run.program.id(), running);
    assert!(run.program.try_wait().unwrap().is_none());
    drop(run);
    remove_build(&next);
}

#[test]
fn applying_again_right_after_a_cancel_at_the_claim_replaces_the_program() {
    let mut run = Build {
        check_interval: Some(3),
        pool: 2,
        work_demand: 2,
        claim_gated: true,
        ..Build::default()
    }
    .start("replace-applied-again-after-cancel");
    run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    let next = Build::default().lay_down("replace-applied-again-after-cancel-next");
    let old = run.root.canonicalize().unwrap();
    apply(&run.state_root, &next);
    run.wait_for_event("began-waiting-to-replace-itself");
    apply(&run.state_root, &old);
    fs::write(run.root.join("claim-gate"), "").unwrap();
    run.wait_for_event("replacement-cancelled");
    // Inside the same check interval: the watcher has only ever seen the link name `next`.
    apply(&run.state_root, &next);

    let replaced = run.wait_for_event("replaced");
    let next_named = next.canonicalize().unwrap();
    assert_eq!(replaced[0]["new"], json!(next_named.to_str().unwrap()));
    drop(run);
    remove_build(&next);
}

/// A build laid down whose program cannot be started: execve and spawn both give EACCES.
fn lay_down_unstartable(label: &str) -> PathBuf {
    let build = Build::default().lay_down(label);
    fs::set_permissions(
        build.join("bin/katabatic"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    build
}

#[test]
fn a_build_that_cannot_be_started_leaves_the_old_program_running_with_one_failed_event() {
    let mut run = Build {
        check_interval: Some(1),
        ..Build::default()
    }
    .start("replace-fails-idle");
    run.wait_for("a first probe", |log| count(log, "start demand") >= 1);
    let running = run.program.id();
    let broken = lay_down_unstartable("replace-fails-idle-next");
    apply(&run.state_root, &broken);

    let failed = run.wait_for_event("replacement-failed");
    let probes = count(&run.log(), "start demand");
    run.wait_for("a probe after the failure", |log| {
        count(log, "start demand") > probes
    });
    // Several check intervals, each a second.
    thread::sleep(Duration::from_millis(3500));

    assert_eq!(failed.len(), 1, "{failed:?}");
    let old = run.root.canonicalize().unwrap();
    let broken_named = broken.canonicalize().unwrap();
    assert_eq!(failed[0]["running"], json!(old.to_str().unwrap()));
    assert_eq!(failed[0]["applied"], json!(broken_named.to_str().unwrap()));
    assert!(!failed[0]["why"].as_str().unwrap().is_empty(), "{failed:?}");
    assert_eq!(run.events_named("replacement-failed").len(), 1);
    assert!(run.events_named("replaced").is_empty());
    assert_eq!(run.program.id(), running);
    assert!(run.program.try_wait().unwrap().is_none());
    drop(run);
    remove_build(&broken);
}

#[test]
fn a_failed_replacement_with_children_running_starts_children_again_and_waits_for_the_link() {
    let mut run = Build {
        check_interval: Some(1),
        pool: 2,
        work_demand: 2,
        claim_gated: true,
        ..Build::default()
    }
    .start("replace-fails-children");
    run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    let running = run.program.id();
    let broken = lay_down_unstartable("replace-fails-children-broken");
    apply(&run.state_root, &broken);
    run.wait_for_event("began-waiting-to-replace-itself");
    fs::write(run.root.join("claim-gate"), "").unwrap();

    let failed = run.wait_for_event("replacement-failed");
    run.wait_for("more dispatch Children", |log| {
        count(log, "start dispatch") > 1
    });
    // Several check intervals, each a second.
    thread::sleep(Duration::from_millis(3500));

    assert_eq!(failed.len(), 1, "{failed:?}");
    let broken_named = broken.canonicalize().unwrap();
    assert_eq!(failed[0]["applied"], json!(broken_named.to_str().unwrap()));
    assert_eq!(run.events_named("replacement-failed").len(), 1);
    assert!(run.events_named("replaced").is_empty());
    assert_eq!(run.program.id(), running);
    assert!(run.program.try_wait().unwrap().is_none());

    let next = Build::default().lay_down("replace-fails-children-next");
    apply(&run.state_root, &next);
    let replaced = run.wait_for_event("replaced");
    assert_eq!(replaced.len(), 1, "{replaced:?}");
    let next_named = next.canonicalize().unwrap();
    assert_eq!(replaced[0]["new"], json!(next_named.to_str().unwrap()));
    assert_eq!(run.events_named("replacement-failed").len(), 1);
    drop(run);
    remove_build(&broken);
    remove_build(&next);
}

#[test]
fn a_replacement_that_fails_to_start_after_the_children_are_released_leaves_them_supervised() {
    let mut run = Build {
        check_interval: Some(1),
        pool: 1,
        work_demand: 1,
        signals: Some(Signals::ExitOn(1)),
        ..Build::default()
    }
    .start("replace-fails-after-release");
    let log = run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    let child = pid(log
        .iter()
        .find(|l| l.starts_with("start dispatch"))
        .unwrap())
    .to_string();
    run.wait_for_event("child-claimed");
    let running = run.program.id();
    // Answers the probe with yes, so the Children are released and the exec is what fails.
    let broken = Build {
        breaks_after_takes_up: true,
        ..Build::default()
    }
    .lay_down("replace-fails-after-release-next");
    apply(&run.state_root, &broken);

    let failed = run.wait_for_event("replacement-failed");
    // Several check intervals, each a second.
    thread::sleep(Duration::from_millis(3500));

    assert_eq!(failed.len(), 1, "{failed:?}");
    let broken_named = broken.canonicalize().unwrap();
    assert_eq!(failed[0]["applied"], json!(broken_named.to_str().unwrap()));
    assert_eq!(run.events_named("replacement-failed").len(), 1);
    assert!(run.events_named("replaced").is_empty());
    assert_eq!(run.program.id(), running);
    assert!(run.program.try_wait().unwrap().is_none());
    assert!(process_exists(&child));
    assert!(run.events_named("child-ended").is_empty());

    run.signal_program("TERM");
    let status = run.wait_for_exit(Duration::from_secs(10));

    assert!(status.success(), "{status}");
    let ended = run.events_named("child-ended");
    assert_eq!(ended.len(), 1, "{:?}", run.event_lines());
    assert_eq!(ended[0]["issue"], "1", "{ended:?}");
    assert!(run.log().contains(&format!("signal TERM {child}")));
    assert!(run.events_named("replaced").is_empty());
    drop(run);
    remove_build(&broken);
}

#[test]
fn a_replacement_that_cannot_start_is_not_tried_again_when_the_watcher_names_that_build_late() {
    let mut run = Build {
        check_interval: Some(2),
        pool: 2,
        work_demand: 2,
        claim_gated: true,
        ..Build::default()
    }
    .start("replace-fails-seen-late");
    run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    let next = Build::default().lay_down("replace-fails-seen-late-next");
    apply(&run.state_root, &next);
    run.wait_for_event("began-waiting-to-replace-itself");
    // The link moves again before the watcher's next look, and the replacement meets it first.
    let broken = lay_down_unstartable("replace-fails-seen-late-broken");
    apply(&run.state_root, &broken);
    fs::write(run.root.join("claim-gate"), "").unwrap();

    let failed = run.wait_for_event("replacement-failed");
    // Several check intervals, each two seconds.
    thread::sleep(Duration::from_millis(5500));

    assert_eq!(failed.len(), 1, "{failed:?}");
    let broken_named = broken.canonicalize().unwrap();
    assert_eq!(failed[0]["applied"], json!(broken_named.to_str().unwrap()));
    assert_eq!(run.events_named("replacement-failed").len(), 1);
    assert!(run.events_named("replaced").is_empty());
    assert!(run.program.try_wait().unwrap().is_none());
    drop(run);
    remove_build(&next);
    remove_build(&broken);
}

#[test]
fn a_turn_that_runs_out_its_bound_ends_the_wait_and_the_child_crosses_unclaimed() {
    let mut run = Build {
        check_interval: Some(1),
        pool: 1,
        work_demand: 1,
        turn_bound: 2,
        hang_first_dispatch: true,
        ..Build::default()
    }
    .start("replace-awaits-bound");
    let log = run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    let child = pid(log
        .iter()
        .find(|l| l.starts_with("start dispatch"))
        .unwrap())
    .to_string();
    let next = Build::default().lay_down("replace-awaits-bound-next");
    apply(&run.state_root, &next);
    run.wait_for_event("began-waiting-to-replace-itself");
    let began = Instant::now();

    let replaced = run.wait_for_event("replaced");

    assert_eq!(replaced.len(), 1, "{replaced:?}");
    assert_eq!(replaced[0]["children"], json!(1));
    // The wait began some time after the Child started, so it lasts at most the bound.
    assert!(
        began.elapsed() <= Duration::from_secs(4),
        "{:?}",
        began.elapsed()
    );
    assert!(run.events_named("child-claimed").is_empty());
    assert!(process_exists(&child));
    assert!(run.program.try_wait().unwrap().is_none());
    drop(run);
    remove_build(&next);
}

/// The lines of the launcher log in the build laid down at `build`.
fn log_in(build: &Path) -> Vec<String> {
    fs::read_to_string(build.join("log"))
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect()
}

/// Two work Children, each claiming its own issue and held until its own `release-<issue>` file.
fn two_held_children() -> serde_json::Value {
    let child = |issue: &str| {
        json!({
            "STAND_IN_REPORT": format!(
                "{{\"v\":1,\"event\":\"box\",\"issue\":\"{issue}\",\"phase\":\"initial\",\"pass_log\":\"pass-{issue}.log\"}}\n"
            ),
            "STAND_IN_WAIT_FOR": format!("@ROOT@/release-{issue}"),
        })
    };
    json!([child("1"), child("2")])
}

#[test]
fn with_a_full_pool_of_handed_children_the_new_program_starts_nothing_until_one_exits() {
    let mut run = Build {
        check_interval: Some(1),
        pool: 2,
        work_demand: 2,
        dispatch_runs: Some(two_held_children()),
        ..Build::default()
    }
    .start("replace-full-pool");
    run.wait_for("two dispatch Children", |log| {
        count(log, "start dispatch") == 2
    });
    run.wait_for_event_where("child-claimed", |e| e["issue"] == "2");
    let next = Build {
        pool: 2,
        work_demand: 2,
        // The ceiling at the base keeps the new program probing while the Pool is full.
        host_idle_ceiling: Some(PROBE_BASE_INTERVAL_SECS),
        ..Build::default()
    }
    .lay_down("replace-full-pool-next");
    apply(&run.state_root, &next);
    let replaced = run.wait_for_event("replaced");
    assert_eq!(replaced[0]["children"], json!(2), "{replaced:?}");

    // The new program probes, reads demand for two, and has no Slot to start either in.
    let deadline = Instant::now() + Duration::from_secs(10);
    while count(&log_in(&next), "start demand") < 2 {
        assert!(Instant::now() < deadline, "{:?}", run.stderr());
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(count(&log_in(&next), "start dispatch"), 0);

    fs::write(run.root.join("release-1"), "").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while count(&log_in(&next), "start dispatch") < 1 {
        assert!(Instant::now() < deadline, "{:?}", run.stderr());
        thread::sleep(Duration::from_millis(20));
    }
    // The other handed Child still holds its Slot, so the freed one is the only one started.
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(count(&log_in(&next), "start dispatch"), 1);
    assert_eq!(run.events_named("child-ended").len(), 1);
    fs::write(next.join("release"), "").unwrap();
    drop(run);
    remove_build(&next);
}

#[test]
fn a_handed_child_runs_to_its_end_on_its_own_launcher_and_a_new_child_uses_the_new_builds() {
    let mut run = Build {
        check_interval: Some(1),
        pool: 1,
        work_demand: 1,
        ..Build::default()
    }
    .start("replace-launchers");
    let log = run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    let child = pid(log
        .iter()
        .find(|l| l.starts_with("start dispatch"))
        .unwrap())
    .to_string();
    run.wait_for_event("child-claimed");
    let next = Build {
        pool: 1,
        work_demand: 1,
        ..Build::default()
    }
    .lay_down("replace-launchers-next");
    apply(&run.state_root, &next);
    run.wait_for_event("replaced");
    let before = run.log();

    // The Slot is the handed Child's until it is gone, so the new build starts nothing yet.
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(count(&log_in(&next), "start dispatch"), 0);
    run.release();
    run.wait_for_event("child-ended");
    let deadline = Instant::now() + Duration::from_secs(10);
    while count(&log_in(&next), "start dispatch") < 1 {
        assert!(Instant::now() < deadline, "{:?}", run.stderr());
        thread::sleep(Duration::from_millis(20));
    }

    let after: Vec<String> = run.log().split_off(before.len());
    assert_eq!(after, [format!("exit {child}")], "{:?}", run.log());
    assert!(
        log_in(&next).iter().all(|l| !l.ends_with(&child)),
        "{:?}",
        log_in(&next)
    );
    assert_eq!(count(&log_in(&next), "start dispatch"), 1);
    fs::write(next.join("release"), "").unwrap();
    drop(run);
    remove_build(&next);
}

#[test]
fn after_a_replacement_a_first_stop_request_drains_the_handed_child_and_a_second_aborts_it() {
    let mut run = Build {
        check_interval: Some(1),
        pool: 1,
        work_demand: 3,
        signals: Some(Signals::ExitOn(2)),
        ..Build::default()
    }
    .start("stop-twice-after-replace");
    let log = run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    let child = pid(log
        .iter()
        .find(|l| l.starts_with("start dispatch"))
        .unwrap())
    .to_string();
    run.wait_for_event("child-claimed");
    let next = Build::default().lay_down("stop-twice-after-replace-next");
    apply(&run.state_root, &next);
    run.wait_for_event("replaced");

    run.signal_program("TERM");
    run.wait_for("the drain", |log| {
        log.contains(&format!("signal TERM {child}"))
    });
    thread::sleep(Duration::from_millis(500));
    assert!(!run.log().contains(&format!("signal INT {child}")));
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
    remove_build(&next);
}

#[test]
fn a_record_half_written_at_a_replacement_is_printed_once_whole_and_never_undecodable() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let (first, rest) = (r#"{"v":1,"event":"box","issue":"1","ph"#, r#"ase":"fix"}"#);
    let run = Build {
        check_interval: Some(1),
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({
            "STAND_IN_REPORT": format!("{claim}\n{first}"),
            "STAND_IN_AT_GATE": "@ROOT@/at-gate",
            "STAND_IN_WAIT_FOR": "@ROOT@/release",
            "STAND_IN_REPORT_AFTER": format!("{rest}\n"),
        })),
        ..Build::default()
    }
    .start("replace-half-record");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !run.root.join("at-gate").exists() {
        assert!(Instant::now() < deadline, "{:?}", run.stderr());
        thread::sleep(Duration::from_millis(5));
    }
    run.wait_for_event("child-claimed");
    let next = Build::default().lay_down("replace-half-record-next");
    apply(&run.state_root, &next);
    run.wait_for_event("replaced");

    fs::write(run.root.join("release"), "").unwrap();
    run.wait_for_event("child-ended");

    let fixes: Vec<Value> = run
        .events_named("box-started")
        .into_iter()
        .filter(|e| e["phase"] == "fix")
        .collect();
    assert_eq!(fixes.len(), 1, "{:?}", run.event_lines());
    let stdout = run.stdout();
    assert_eq!(stdout.matches("\"phase\":\"fix\"").count(), 1, "{stdout}");
    assert!(
        run.events_named("report-line-undecodable").is_empty(),
        "{:?}",
        run.event_lines()
    );
    assert!(!stdout.contains("report-line-undecodable"), "{stdout}");
    drop(run);
    remove_build(&next);
}

#[test]
fn the_child_log_holds_every_line_the_child_wrote_across_a_replacement_in_order() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let run = Build {
        check_interval: Some(1),
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({
            "STAND_IN_STDOUT": "out before\n",
            "STAND_IN_STDERR": "err before\n",
            "STAND_IN_REPORT": format!("{claim}\n"),
            "STAND_IN_WAIT_FOR": "@ROOT@/release",
            "STAND_IN_STDOUT_AFTER": "out after\n",
        })),
        ..Build::default()
    }
    .start("replace-child-log");
    let started = run.wait_for_event("child-started");
    let child_log = PathBuf::from(started[0]["childLog"].as_str().unwrap());
    run.wait_for_event("child-claimed");
    let next = Build::default().lay_down("replace-child-log-next");
    apply(&run.state_root, &next);
    run.wait_for_event("replaced");

    fs::write(run.root.join("release"), "").unwrap();
    run.wait_for_event("child-ended");

    let text = fs::read_to_string(&child_log).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines, ["out before", "err before", "out after"], "{text:?}");
    drop(run);
    remove_build(&next);
}

/// Whether a process of that id exists. The program reaps what it ends, so a gone launcher is gone.
fn process_exists(pid: &str) -> bool {
    let pid: libc::pid_t = pid.parse().unwrap();
    // SAFETY: signal 0 only checks that the process exists; EPERM means it does, out of our reach.
    unsafe {
        libc::kill(pid, 0) == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

#[test]
fn a_probe_still_out_when_the_link_moves_is_ended_and_its_reading_never_printed() {
    let mut held = work_reading(3);
    held["STAND_IN_STDOUT_WAIT_FOR"] = json!("@ROOT@/probe-gate");
    let mut run = Build {
        check_interval: Some(1),
        // Far beyond the test, so only being ended explains the probe going.
        probe_time_limit: Some(600),
        probe_runs: Some(json!([held])),
        ..Build::default()
    }
    .start("replace-hanging-probe");
    let log = run.wait_for("a probe held at its gate", |log| {
        count(log, "start demand") == 1
    });
    let probe = pid(log.iter().find(|l| l.starts_with("start demand")).unwrap()).to_string();
    let next = Build::default().lay_down("replace-hanging-probe-next");
    apply(&run.state_root, &next);

    let replaced = run.wait_for_event("replaced");

    assert_eq!(replaced.len(), 1, "{replaced:?}");
    assert!(!process_exists(&probe), "the probe {probe} still exists");
    fs::write(run.root.join("probe-gate"), "").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !fs::read_to_string(next.join("log"))
        .unwrap_or_default()
        .contains("start demand")
    {
        assert!(Instant::now() < deadline, "{:?}", run.stderr());
        thread::sleep(Duration::from_millis(20));
    }
    thread::sleep(Duration::from_millis(500));
    let demand_changed = run.events_named("demand-changed");
    assert!(
        demand_changed.iter().all(|e| e["work"] != json!(3)),
        "{demand_changed:?}"
    );
    assert!(!run.stdout().contains("\"work\":3"), "{}", run.stdout());
    assert!(
        run.events_named("probe-failed").is_empty(),
        "{:?}",
        run.event_lines()
    );
    assert!(run.program.try_wait().unwrap().is_none());
    drop(run);
    remove_build(&next);
}

#[test]
fn a_late_merge_sweep_still_out_when_the_link_moves_is_ended_and_the_program_replaced() {
    let mut run = Build {
        check_interval: Some(1),
        sweep_interval: Some(1),
        // Neither the sweep's own limit nor its gate ends it within the test.
        sweep: Some(json!({ "STAND_IN_WAIT_FOR": "@ROOT@/sweep-gate" })),
        ..Build::default()
    }
    .start("replace-hanging-sweep");
    let log = run.wait_for("a sweep held at its gate", |log| {
        count(log, "start late-merges ") == 1
    });
    let sweep = pid(log
        .iter()
        .find(|l| l.starts_with("start late-merges "))
        .unwrap())
    .to_string();
    // The ended sweep's result is a failure the core must never hear: status.json would show it
    // for the moment between this program's last status write and the successor's first.
    let failing = Arc::new(AtomicBool::new(false));
    let watching = {
        let failing = Arc::clone(&failing);
        let status = run.state_root.join("status.json");
        let done = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&done);
        let thread = thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                if fs::read_to_string(&status).is_ok_and(|s| s.contains(r#""sweepFailing": true"#))
                {
                    failing.store(true, Ordering::Relaxed);
                }
                thread::sleep(Duration::from_micros(100));
            }
        });
        (done, thread)
    };
    let next = Build::default().lay_down("replace-hanging-sweep-next");
    apply(&run.state_root, &next);

    let replaced = run.wait_for_event("replaced");

    assert_eq!(replaced.len(), 1, "{replaced:?}");
    assert!(!process_exists(&sweep), "the sweep {sweep} still exists");
    thread::sleep(Duration::from_millis(500));
    watching.0.store(true, Ordering::Relaxed);
    watching.1.join().unwrap();
    assert!(
        !failing.load(Ordering::Relaxed),
        "the ended sweep was heard as failed"
    );
    assert!(run.program.try_wait().unwrap().is_none());
    drop(run);
    remove_build(&next);
}

#[test]
fn a_second_katabatic_is_still_refused_after_the_program_replaced_itself() {
    let mut run = Build {
        check_interval: Some(1),
        ..Build::default()
    }
    .start("replace-lock");
    run.wait_for("a first probe", |log| count(log, "start demand") >= 1);
    let next = Build::default().lay_down("replace-lock-next");
    apply(&run.state_root, &next);
    run.wait_for_event("replaced");
    let running = run.program.id();

    let second = Command::new(next.join("bin").join("katabatic"))
        .arg("run")
        .arg("--state-root")
        .arg(&run.state_root)
        .env_clear()
        .output()
        .unwrap();

    assert_eq!(second.status.code(), Some(1), "{second:?}");
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(stderr.contains(&format!("process {running}")), "{stderr}");
    assert!(run.program.try_wait().unwrap().is_none());
    drop(run);
    remove_build(&next);
}

/// Runs `build` as a program started by a Handoff naming descriptor 0, which is no lock file,
/// with `applied` Applied; returns its stderr.
fn handoff_start_with(build: &Path, applied: &Path) -> String {
    let state_root = build.join("state");
    apply(&state_root, applied);
    let output = Command::new(build.join("bin").join("katabatic"))
        .args(["run", "--state-root"])
        .arg(&state_root)
        .args(["--handoff", "0"])
        .arg(build)
        .env_clear()
        .stdin(Stdio::null())
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn a_handoff_is_not_forwarded_to_an_applied_build_that_takes_up_no_children() {
    let build = Build::default().lay_down("handoff-no-forward");
    let older = Build {
        takes_up_no_children: true,
        ..Build::default()
    }
    .lay_down("handoff-no-forward-older");
    // Whatever runs the older build's description fails on it, so only forwarding shows.
    fs::write(older.join("description.json"), "not a description").unwrap();

    let stderr = handoff_start_with(&build, &older);

    assert!(stderr.contains("handoff descriptor 0"), "{stderr}");
    fs::remove_dir_all(build).unwrap();
    remove_build(&older);
}

#[test]
fn a_handoff_is_forwarded_to_an_applied_build_that_takes_up_children() {
    let build = Build::default().lay_down("handoff-forward");
    let newer = Build::default().lay_down("handoff-forward-newer");
    fs::write(newer.join("description.json"), "not a description").unwrap();

    let stderr = handoff_start_with(&build, &newer);

    assert!(!stderr.contains("handoff descriptor 0"), "{stderr}");
    assert!(stderr.contains("description"), "{stderr}");
    fs::remove_dir_all(build).unwrap();
    remove_build(&newer);
}

#[test]
fn a_handoff_naming_a_descriptor_that_is_not_the_lock_file_is_refused() {
    let build = Build::default().lay_down("handoff-bad-fd");
    let state_root = build.join("state");
    apply(&state_root, &build);

    // Descriptor 0 is the standard input, not the lock file.
    let output = Command::new(build.join("bin").join("katabatic"))
        .args(["run", "--state-root"])
        .arg(&state_root)
        .args(["--handoff", "0"])
        .arg(&build)
        .env_clear()
        .stdin(Stdio::null())
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("handoff descriptor 0"), "{stderr}");
    assert!(stderr.contains("katabatic.lock"), "{stderr}");
    assert!(katabatic::lock::holder(&state_root).unwrap().is_none());
    fs::remove_dir_all(build).unwrap();
}

#[test]
fn a_handoff_naming_the_lock_file_this_process_does_not_hold_is_refused() {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;

    let mut holder = Build::default().start("handoff-unheld-lock");
    let holder_pid = i32::try_from(holder.program.id()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while katabatic::lock::holder(&holder.state_root).unwrap() != Some(holder_pid) {
        assert!(
            Instant::now() < deadline,
            "the program never took the lock: {:?}",
            holder.stderr()
        );
        thread::sleep(Duration::from_millis(20));
    }

    // Opening the lock file takes no lock, so the forged descriptor names the right file only.
    let forged = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(holder.state_root.join("katabatic.lock"))
        .unwrap();
    let forged_fd = forged.as_raw_fd();
    let build = holder.root.clone();
    let mut command = Command::new(build.join("bin").join("katabatic"));
    command
        .args(["run", "--state-root"])
        .arg(&holder.state_root)
        .args(["--handoff", "7"])
        .arg(&build)
        .env_clear()
        .stdin(Stdio::null());
    // SAFETY: only `dup2` and `fcntl`, which are async-signal-safe, run between fork and exec.
    unsafe {
        command.pre_exec(move || {
            if libc::dup2(forged_fd, 7) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            // When `forged_fd` is already 7, dup2 does nothing and close-on-exec stays set.
            let flags = libc::fcntl(7, libc::F_GETFD);
            if flags == -1 || libc::fcntl(7, libc::F_SETFD, flags & !libc::FD_CLOEXEC) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let out_path = build.join("second-stdout");
    let err_path = build.join("second-stderr");
    command
        .stdout(fs::File::create(&out_path).unwrap())
        .stderr(fs::File::create(&err_path).unwrap());
    let mut second = command.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = second.try_wait().unwrap() {
            break Some(status);
        }
        if Instant::now() >= deadline {
            second.kill().unwrap();
            second.wait().unwrap();
            break None;
        }
        thread::sleep(Duration::from_millis(20));
    };
    let stdout = fs::read_to_string(&out_path).unwrap();
    let stderr = fs::read_to_string(&err_path).unwrap();

    let status = status.unwrap_or_else(|| {
        panic!("the second program ran beside the holder: {stdout:?} {stderr:?}")
    });
    assert_eq!(status.code(), Some(1), "{stderr}");
    assert!(!stdout.contains("replaced"), "{stdout}");
    assert!(
        stderr.contains(&format!("process {holder_pid}")),
        "{stderr}"
    );
    assert_eq!(
        katabatic::lock::holder(&holder.state_root).unwrap(),
        Some(holder_pid)
    );
    assert!(holder.program.try_wait().unwrap().is_none());
}

#[test]
fn a_sweep_falls_due_on_its_interval_and_runs_the_launchers_late_merges_verb() {
    let mut run = Build {
        sweep_interval: Some(1),
        ..Build::default()
    }
    .start("sweep-due");
    run.wait_for("a late-merges run", |log| {
        count(log, "start late-merges ") >= 1
    });
    let record: serde_json::Value =
        serde_json::from_slice(&fs::read(run.root.join("late-merges-record.json")).unwrap())
            .unwrap();
    assert_eq!(record["args"], json!(["late-merges"]));
}

#[test]
fn the_program_waits_for_a_sweep_still_running_when_it_is_asked_to_stop() {
    let mut run = Build {
        sweep_interval: Some(1),
        sweep: Some(json!({ "STAND_IN_WAIT_FOR": "@ROOT@/sweep-gate" })),
        ..Build::default()
    }
    .start("sweep-at-stop");
    run.wait_for("a late-merges run", |log| {
        count(log, "start late-merges ") >= 1
    });
    run.wait_for_stop_handler();
    run.signal_program("TERM");
    thread::sleep(Duration::from_millis(500));
    assert!(run.program.try_wait().unwrap().is_none());
    fs::write(run.root.join("sweep-gate"), "").unwrap();
    assert!(run.wait_for_exit(Duration::from_secs(10)).success());
}

/// Makes every Child record under the State root unreadable to any build's reader without naming
/// a field: every number in it becomes a string, and its `project` stays. Returns how many.
/// Holds only while Katabatic leaves a running Child's record alone after `child-claimed`; a later
/// rewrite would undo the damage before Apply reads it.
fn children_dir(state_root: &Path) -> PathBuf {
    state_root.join("children")
}

fn make_the_records_unreadable(state_root: &Path) -> usize {
    let dir = children_dir(state_root);
    let files: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    for file in &files {
        let mut record: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
        for field in record.as_object_mut().unwrap().values_mut() {
            if field.is_number() {
                *field = Value::String(field.to_string());
            }
        }
        fs::write(file, record.to_string()).unwrap();
    }
    files.len()
}

#[test]
fn apply_refuses_a_build_while_a_record_is_unreadable_naming_its_child_and_project_and_changes_nothing()
 {
    let applied = Build {
        pool: 1,
        work_demand: 1,
        ..Build::default()
    }
    .lay_down("unreadable-record-applied");
    let _guard = AppliedBuild(applied.clone());
    let state_root = scratch_dir("unreadable-record-state");
    apply(&state_root, &applied);
    let mut run = Build {
        pool: 1,
        work_demand: 1,
        state_root: Some(state_root.clone()),
        applied: Some(applied.clone()),
        ..Build::default()
    }
    .start("unreadable-record-run");
    let claimed = run.wait_for_event("child-claimed");
    let child = claimed[0]["child"].to_string();
    let project = claimed[0]["project"].as_str().unwrap().to_owned();
    assert_eq!(make_the_records_unreadable(&state_root), 1);
    let next = Build::default().lay_down("unreadable-record-next");

    let output = apply_for_real(&state_root, &next);

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!("Child {child} of Project {project}")),
        "{stderr}"
    );
    assert_eq!(
        fs::read_link(state_root.join(katabatic::state_root::APPLIED)).unwrap(),
        applied
    );
    assert!(run.program.try_wait().unwrap().is_none());
    let log = run.log();
    assert_eq!(count(&log, "signal"), 0, "{log:?}");
    drop(run);
    remove_build(&next);
}

#[test]
fn apply_refuses_with_one_message_per_unreadable_record_each_naming_its_child_and_project() {
    let applied = Build {
        pool: 2,
        work_demand: 1,
        second_project: Some("other"),
        ..Build::default()
    }
    .lay_down("two-unreadable-applied");
    let _guard = AppliedBuild(applied.clone());
    let state_root = scratch_dir("two-unreadable-state");
    apply(&state_root, &applied);
    let run = Build {
        pool: 2,
        work_demand: 1,
        second_project: Some("other"),
        state_root: Some(state_root.clone()),
        applied: Some(applied.clone()),
        ..Build::default()
    }
    .start("two-unreadable-run");
    let mut claimed = Vec::new();
    for project in ["demo", "other"] {
        let events = run.wait_for_event_where("child-claimed", |e| e["project"] == project);
        assert_eq!(events.len(), 1, "{events:?}");
        claimed.push((events[0]["child"].to_string(), project));
    }
    assert_eq!(make_the_records_unreadable(&state_root), 2);
    let next = Build::default().lay_down("two-unreadable-next");

    let output = apply_for_real(&state_root, &next);

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        stderr.matches("cannot read the record of").count(),
        2,
        "{stderr}"
    );
    for (child, project) in claimed {
        let lines: Vec<&str> = stderr
            .lines()
            .filter(|l| l.contains(&format!("Child {child} of Project {project} (")))
            .collect();
        assert_eq!(lines.len(), 1, "{stderr}");
    }
    assert_eq!(
        fs::read_link(state_root.join(katabatic::state_root::APPLIED)).unwrap(),
        applied
    );
    drop(run);
    remove_build(&next);
}

/// Everything observable about each path under `root`, keyed by its path relative to the root:
/// file type, permissions, mtime, bytes (or a symlink's target).
fn snapshot(root: &Path) -> std::collections::BTreeMap<PathBuf, String> {
    use std::os::unix::fs::MetadataExt;
    fn walk(root: &Path, dir: &Path, into: &mut std::collections::BTreeMap<PathBuf, String>) {
        let meta = fs::symlink_metadata(dir).unwrap();
        let kind = meta.file_type();
        let content = if kind.is_symlink() {
            format!("-> {}", fs::read_link(dir).unwrap().display())
        } else if kind.is_file() {
            format!("{:?}", fs::read(dir).unwrap())
        } else {
            String::new()
        };
        let relative = dir.strip_prefix(root).unwrap().to_path_buf();
        into.insert(
            relative,
            format!(
                "{kind:?} mode {:o} mtime {}.{:09} {content}",
                meta.mode(),
                meta.mtime(),
                meta.mtime_nsec()
            ),
        );
        if kind.is_dir() {
            for entry in fs::read_dir(dir).unwrap() {
                walk(root, &entry.unwrap().path(), into);
            }
        }
    }
    let mut paths = std::collections::BTreeMap::new();
    walk(root, root, &mut paths);
    paths
}

#[test]
fn apply_with_katabatic_stopped_reads_a_left_record_refuses_when_it_cannot_and_changes_nothing() {
    let (first, _pid) = leave_a_child_behind("stopped-unreadable", Signals::Ignored, 30);
    let claimed = first.wait_for_event("child-claimed");
    let child = claimed[0]["child"].to_string();
    let project = claimed[0]["project"].as_str().unwrap().to_owned();
    assert_eq!(make_the_records_unreadable(&first.state_root), 1);
    let applied = fs::read_link(first.state_root.join(katabatic::state_root::APPLIED)).unwrap();
    let next = Build::default().lay_down("stopped-unreadable-next");
    let before = snapshot(&first.state_root);
    assert!(
        before.keys().any(|p| p.starts_with("children/")),
        "{before:?}"
    );

    let output = apply_for_real(&first.state_root, &next);

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        stderr.matches("cannot read the record of").count(),
        1,
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!("Child {child} of Project {project} (")),
        "{stderr}"
    );
    assert_eq!(
        fs::read_link(first.state_root.join(katabatic::state_root::APPLIED)).unwrap(),
        applied
    );
    assert_eq!(snapshot(&first.state_root), before);
    drop(first);
    remove_build(&next);
}

#[test]
fn apply_with_katabatic_stopped_refuses_when_the_records_cannot_be_listed_and_changes_nothing() {
    let (first, _pid) = leave_a_child_behind("stopped-unlistable", Signals::Ignored, 30);
    first.wait_for_event("child-claimed");
    let applied = fs::read_link(first.state_root.join(katabatic::state_root::APPLIED)).unwrap();
    let next = Build::default().lay_down("stopped-unlistable-next");
    let children = first.state_root.join("children");
    fs::rename(&children, first.state_root.join("children-moved")).unwrap();
    fs::write(&children, "not a directory").unwrap();
    let before = snapshot(&first.state_root);

    let output = apply_for_real(&first.state_root, &next);

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        stderr.matches("cannot list the Child records").count(),
        1,
        "{stderr}"
    );
    assert!(stderr.contains(&children.display().to_string()), "{stderr}");
    assert_eq!(
        fs::read_link(first.state_root.join(katabatic::state_root::APPLIED)).unwrap(),
        applied
    );
    assert_eq!(snapshot(&first.state_root), before);
    drop(first);
    remove_build(&next);
}

#[test]
fn apply_with_katabatic_stopped_and_a_readable_left_record_moves_the_link_and_nothing_else() {
    let (first, _pid) = leave_a_child_behind("stopped-readable", Signals::Ignored, 30);
    let next = Build::default().lay_down("stopped-readable-next");
    let link = PathBuf::from(katabatic::state_root::APPLIED);
    let mut before = snapshot(&first.state_root);
    assert!(
        before.keys().any(|p| p.starts_with("children/")),
        "{before:?}"
    );

    let output = apply_for_real(&first.state_root, &next);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        fs::read_link(first.state_root.join(&link)).unwrap(),
        next.canonicalize().unwrap()
    );
    let mut after = snapshot(&first.state_root);
    // The link itself, and the State root's own mtime, which moving the link changes.
    for paths in [&mut before, &mut after] {
        paths.remove(&link);
        paths.remove(Path::new(""));
    }
    assert_eq!(after, before);
    drop(first);
    remove_build(&next);
}

/// What a status file shows a Project held for, the Box left out.
fn other_holds(status: &Value) -> Vec<Value> {
    status["projects"][0]["held"]
        .as_array()
        .map(|held| {
            held.iter()
                .filter(|c| c["cause"] != "box")
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn a_fresh_project_is_held_for_its_box_and_its_first_child_starts_after_the_build_with_no_build() {
    let mut run = Build {
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({
            "STAND_IN_RECORD": "@ROOT@/dispatch-record.json",
            "STAND_IN_WAIT_FOR": "@ROOT@/release",
        })),
        ..Build::default()
    }
    .start("box-first");

    let log = run.wait_for("a Child start", |log| started(log).next().is_some());
    let build = log
        .iter()
        .position(|l| l.starts_with("start build"))
        .unwrap();
    let exited = log
        .iter()
        .position(|l| *l == format!("exit {}", pid(&log[build])))
        .unwrap();
    let child = log
        .iter()
        .position(|l| l.starts_with("start dispatch"))
        .unwrap();
    assert!(build < exited && exited < child, "{log:?}");
    assert_eq!(count(&log, "start build"), 1, "{log:?}");

    let dispatch: Value =
        serde_json::from_slice(&fs::read(run.root.join("dispatch-record.json")).unwrap()).unwrap();
    assert!(
        dispatch["args"]
            .as_array()
            .unwrap()
            .contains(&json!("--no-build")),
        "{dispatch}"
    );

    // The launcher can record its start before the program writes the event.
    run.wait_for_event("child-started");
    let order: Vec<(String, String)> = run
        .events()
        .iter()
        .filter(|e| e["project"] == "demo")
        .map(|e| {
            let cause = e["cause"].as_str().unwrap_or("").to_string();
            (e["event"].as_str().unwrap().to_string(), cause)
        })
        .filter(|(event, cause)| {
            matches!(event.as_str(), "child-started" | "box-built")
                || (matches!(event.as_str(), "held" | "hold-ended") && cause == "box")
        })
        .collect();
    let names: Vec<(&str, &str)> = order
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    assert_eq!(
        names,
        [
            ("held", "box"),
            ("box-built", ""),
            ("hold-ended", "box"),
            ("child-started", ""),
        ],
        "{:?}",
        run.event_lines()
    );
    let built = run.events_named("box-built");
    assert_eq!(built[0]["result"], "passed", "{built:?}");
    // Stand-in builds finish near 0s, so only the field's presence and type are stable.
    assert!(built[0]["seconds"].is_u64(), "{built:?}");
    let ended = run.events_named("hold-ended");
    assert_eq!(ended[0]["output"], built[0]["output"], "{ended:?}");

    run.release();
    run.signal_program("TERM");
    run.wait_for_exit(Duration::from_secs(10));
}

#[test]
fn a_child_that_exits_box_absent_is_followed_by_a_build_and_then_a_new_child_start() {
    let mut run = Build {
        pool: 1,
        work_demand: 1,
        dispatch_runs: Some(json!([
            { "STAND_IN_EXIT": "8" },
            { "STAND_IN_WAIT_FOR": "@ROOT@/release" },
        ])),
        ..Build::default()
    }
    .start("box-absent-exit");

    let log = run.wait_for("a second Child start", |log| {
        count(log, "start dispatch") >= 2
    });
    assert_eq!(count(&log, "start build"), 2, "{log:?}");
    let first_child = log
        .iter()
        .position(|l| l.starts_with("start dispatch"))
        .unwrap();
    let rebuild = log
        .iter()
        .rposition(|l| l.starts_with("start build"))
        .unwrap();
    let second_child = log
        .iter()
        .rposition(|l| l.starts_with("start dispatch"))
        .unwrap();
    assert!(first_child < rebuild && rebuild < second_child, "{log:?}");

    // The launcher's log line can come before the second start's event is written.
    run.wait_for_event_where("child-started", |e| e["child"] == 1);
    let names: Vec<String> = run
        .events()
        .iter()
        .filter(|e| e["project"] == "demo")
        .filter(|e| {
            matches!(
                e["event"].as_str().unwrap(),
                "child-started" | "child-ended" | "box-built" | "held" | "hold-ended"
            )
        })
        .map(|e| e["event"].as_str().unwrap().to_string())
        .collect();
    let ended_at = names.iter().position(|n| n == "child-ended").unwrap();
    // The rebuild passes after a pass, so it is routine and writes no `box-built`.
    assert_eq!(
        names[ended_at..(ended_at + 4).min(names.len())],
        ["child-ended", "held", "hold-ended", "child-started"],
        "{:?}",
        run.event_lines()
    );
    assert_eq!(names.iter().filter(|n| *n == "box-built").count(), 1);
    let ended = run.events_named("child-ended");
    assert_eq!(ended[0]["reason"], "box-absent", "{ended:?}");

    run.release();
    run.signal_program("TERM");
    run.wait_for_exit(Duration::from_secs(10));
}

#[test]
fn a_failed_box_build_leaves_the_project_held_with_no_child_until_a_later_build_passes() {
    let mut run = Build {
        pool: 1,
        work_demand: 1,
        host_check_interval: Some(1),
        build_runs: Some(json!([{ "STAND_IN_EXIT": "1" }, { "STAND_IN_EXIT": "1" }, {}])),
        ..Build::default()
    }
    .start("box-fails");

    let log = run.wait_for("a Child start", |log| started(log).next().is_some());
    let first_child = log
        .iter()
        .position(|l| l.starts_with("start dispatch"))
        .unwrap();
    assert_eq!(count(&log[..first_child], "start build"), 3, "{log:?}");

    let built: Vec<String> = run
        .events_named("box-built")
        .iter()
        .map(|e| e["result"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(built, ["failed", "failed", "passed"]);
    // One Hold across the failures, ended once by the build that passed.
    let held = run.events_named("held");
    assert_eq!(held.len(), 1, "{held:?}");
    let ended = run.events_named("hold-ended");
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0]["cause"], "box", "{ended:?}");

    run.release();
    run.signal_program("TERM");
    run.wait_for_exit(Duration::from_secs(10));
}

#[test]
fn a_routine_rebuild_that_passes_writes_no_box_built_but_keeps_its_log() {
    let mut run = Build {
        pool: 1,
        host_check_interval: Some(1),
        ..Build::default()
    }
    .start("box-routine");

    run.wait_for("a routine rebuild", |log| count(log, "start build") >= 3);
    run.signal_program("TERM");
    run.wait_for_exit(Duration::from_secs(10));

    let built = run.events_named("box-built");
    assert_eq!(built.len(), 1, "{:?}", run.event_lines());
    assert_eq!(built[0]["result"], "passed", "{built:?}");
    assert_eq!(run.stdout().matches("\"event\":\"box-built\"").count(), 1);
    let logs: Vec<String> = fs::read_dir(run.state_root.join("projects").join("demo"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("katabatic-box-build-"))
        .collect();
    assert!(logs.len() >= 3, "{logs:?}");
}

#[test]
fn a_program_asked_to_stop_waits_for_a_box_build_still_running() {
    let mut run = Build {
        pool: 1,
        work_demand: 1,
        build_runs: Some(json!([{ "STAND_IN_WAIT_FOR": "@ROOT@/build-gate" }])),
        ..Build::default()
    }
    .start("box-in-flight");

    // The work Demand is read while the build runs, so a pass after TERM must not turn it into a
    // Child.
    run.wait_for("the build and a finished probe", |log| {
        count(log, "start build") >= 1
            && log
                .iter()
                .find(|l| l.starts_with("start demand"))
                .is_some_and(|probe| log.contains(&format!("exit {}", pid(probe))))
    });
    // The probe's exit is logged just before the program hears its reading.
    thread::sleep(Duration::from_millis(300));
    run.signal_program("TERM");
    thread::sleep(Duration::from_millis(1500));
    assert!(run.program.try_wait().unwrap().is_none(), "{:?}", run.log());

    fs::write(run.root.join("build-gate"), "").unwrap();
    let status = run.wait_for_exit(Duration::from_secs(10));
    assert!(status.success(), "{status}");
    let log = run.log();
    assert_eq!(started(&log).count(), 0, "{log:?}");
    let built = run.events_named("box-built");
    assert_eq!(built.len(), 1, "{:?}", run.event_lines());
    assert_eq!(built[0]["project"], "demo", "{built:?}");
}

#[test]
fn a_runtime_check_that_cannot_be_started_holds_the_project_with_no_box_build_or_child() {
    let mut run = Build {
        work_demand: 1,
        launcher_missing: true,
        host_check_interval: Some(1),
        ..Build::default()
    }
    .start("check-not-started");

    let held = run.wait_for_event_where("held", |e| e["cause"] == "runtime");
    assert_eq!(held[0]["project"], "demo", "{held:?}");
    let stderr = run.stderr();
    assert!(
        stderr
            .lines()
            .any(|l| l.starts_with("katabatic: cannot check the Runtime of demo: ")),
        "{stderr:?}"
    );
    assert!(run.events_named("box-built").is_empty());
    assert!(run.events_named("child-started").is_empty());
    assert!(run.events_named("hold-ended").is_empty());

    run.signal_program("TERM");
    run.wait_for_exit(Duration::from_secs(10));
}

#[test]
fn the_status_file_names_the_running_build_and_the_applied_one_with_when_it_was_applied() {
    let run = Build::default().start("status-build");
    let build = json!(run.root.canonicalize().unwrap().to_str().unwrap());

    let status = run.wait_for_status("the running build", |s| s["katabatic"]["build"] == build);

    let katabatic = &status["katabatic"];
    assert_eq!(katabatic["applied"]["build"], build);
    let at = katabatic["applied"]["at"].as_str().unwrap();
    assert!(at.ends_with('Z') && at.len() == 20, "{at:?}");
    assert_eq!(katabatic["replacement"], json!(null));
}

#[test]
fn a_program_waiting_for_the_starting_turn_says_so_and_the_replaced_program_names_the_new_build() {
    let mut run = Build {
        check_interval: Some(1),
        pool: 2,
        work_demand: 2,
        claim_gated: true,
        ..Build::default()
    }
    .start("status-waits-for-turn");
    run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    let next = Build::default().lay_down("status-waits-for-turn-next");
    let next_named = json!(next.canonicalize().unwrap().to_str().unwrap());
    apply(&run.state_root, &next);

    let waiting = run.wait_for_status("a wait for the starting turn", |s| {
        s["katabatic"]["replacement"]["state"] == "waiting-for-turn"
    });
    assert_eq!(waiting["katabatic"]["applied"]["build"], next_named);
    assert_ne!(waiting["katabatic"]["build"], next_named);

    fs::write(run.root.join("claim-gate"), "").unwrap();
    let replaced = run.wait_for_status("the new build running", |s| {
        s["katabatic"]["build"] == next_named
    });

    assert_eq!(replaced["katabatic"]["applied"]["build"], next_named);
    assert_eq!(replaced["katabatic"]["replacement"], json!(null));
    drop(run);
    remove_build(&next);
}

#[test]
fn a_replacement_that_failed_stays_in_the_status_file_until_the_link_moves_back() {
    let mut run = Build {
        check_interval: Some(1),
        ..Build::default()
    }
    .start("status-replacement-failed");
    run.wait_for("a first probe", |log| count(log, "start demand") >= 1);
    let running = json!(run.root.canonicalize().unwrap().to_str().unwrap());
    let before = run.wait_for_status("the running build", |s| {
        s["katabatic"]["applied"]["build"] == running
    });
    let broken = lay_down_unstartable("status-replacement-failed-next");
    let broken_named = json!(broken.canonicalize().unwrap().to_str().unwrap());
    apply(&run.state_root, &broken);

    let failed = run.wait_for_status("the failed replacement", |s| {
        s["katabatic"]["replacement"]["state"] == "failed"
    });
    // Several check intervals, each a second.
    thread::sleep(Duration::from_millis(3500));
    let later = run.status().unwrap();

    let katabatic = &failed["katabatic"];
    assert!(!katabatic["replacement"]["why"].as_str().unwrap().is_empty());
    assert_eq!(katabatic["applied"]["build"], broken_named);
    assert_eq!(katabatic["build"], running);
    let at = |status: &Value| {
        status["katabatic"]["applied"]["at"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert!(at(&failed) >= at(&before), "{failed:?} {before:?}");
    assert_eq!(later["katabatic"]["replacement"], katabatic["replacement"]);
    assert_eq!(later["katabatic"]["applied"], katabatic["applied"]);

    apply(&run.state_root, Path::new(running.as_str().unwrap()));
    let back = run.wait_for_status("the failure cleared", |s| {
        s["katabatic"]["replacement"].is_null()
    });

    assert_eq!(back["katabatic"]["applied"]["build"], running);
    drop(run);
    fs::remove_dir_all(broken).unwrap();
}

#[test]
fn a_failed_sweep_keeps_its_output_and_a_success_reports_the_recovery() {
    let failing = json!({ "STAND_IN_STDERR": "forge unreachable\n", "STAND_IN_EXIT": "1" });
    let run = Build {
        sweep_interval: Some(1),
        sweep_runs: Some(json!([failing, failing, failing, {}])),
        ..Build::default()
    }
    .start("sweep-recovers");

    let recovered = run.wait_for_event("sweep-recovered");
    assert_eq!(recovered[0]["project"], "demo", "{recovered:?}");
    let failed = run.events_named("sweep-failed");
    assert_eq!(failed[0]["project"], "demo", "{failed:?}");
    let kept = failed[0]["output"].as_str().unwrap();
    assert!(
        fs::read_to_string(kept)
            .unwrap()
            .contains("forge unreachable"),
        "{kept}"
    );
}

#[test]
fn a_sweep_that_never_ran_for_a_missing_credential_reports_a_failure_with_no_output() {
    let run = Build {
        sweep_interval: Some(1),
        missing_credential: true,
        ..Build::default()
    }
    .start("sweep-no-output");

    let failed = run.wait_for_event("sweep-failed");
    assert_eq!(failed[0]["project"], "demo", "{failed:?}");
    // Absent, not null: the reference's `output` is optional.
    assert!(failed[0].get("output").is_none(), "{failed:?}");
}

#[test]
fn a_sweep_that_records_late_merges_writes_one_event_for_each_issue() {
    let swept = json!({
        "STAND_IN_STDOUT":
            "reconcile: recorded 2 late merge(s): box:12@2026-05-01T10:20:30.000Z, box:7@2026-05-02T00:00:01.123Z\n",
    });
    let mut run = Build {
        sweep_interval: Some(1),
        sweep_runs: Some(json!([swept, {}])),
        ..Build::default()
    }
    .start("sweep-late-merges");

    // The second run starts only after the first was heard, so both issues are written by then.
    run.wait_for("a second sweep", |log| {
        count(log, "start late-merges ") >= 2
    });
    let recorded = run.wait_for_event("late-merge-recorded");
    let issues: Vec<(&str, &str)> = recorded
        .iter()
        .map(|e| (e["project"].as_str().unwrap(), e["issue"].as_str().unwrap()))
        .collect();
    assert_eq!(issues, [("demo", "12"), ("demo", "7")], "{recorded:?}");
}

#[test]
fn a_sweep_that_records_late_merges_writes_a_late_pr_merged_beside_each() {
    let swept = json!({
        "STAND_IN_STDOUT":
            "reconcile: recorded 2 late merge(s): box:12@2026-05-01T10:20:30.000Z, box:7@2026-05-02T00:00:01.123Z\n",
    });
    let mut run = Build {
        sweep_interval: Some(1),
        sweep_runs: Some(json!([swept, {}])),
        ..Build::default()
    }
    .start("sweep-late-pr-merged");

    run.wait_for("a second sweep", |log| {
        count(log, "start late-merges ") >= 2
    });
    run.wait_for_event("late-merge-recorded");
    let merged = run.events_named("pr-merged");
    let issues: Vec<(&str, &str)> = merged
        .iter()
        .map(|e| (e["project"].as_str().unwrap(), e["issue"].as_str().unwrap()))
        .collect();
    assert_eq!(issues, [("demo", "12"), ("demo", "7")], "{merged:?}");
    for event in &merged {
        assert_eq!(event["late"], true, "{event:?}");
        for key in ["slot", "child", "prUrl"] {
            assert!(event.get(key).is_none(), "{key}: {event:?}");
        }
    }
    assert_eq!(run.events_named("late-merge-recorded").len(), 2);
    let events = run.events();
    for (i, event) in events.iter().enumerate() {
        if event["event"] != "late-merge-recorded" {
            continue;
        }
        let before = &events[i - 1];
        assert_eq!(before["event"], "pr-merged", "{before:?}");
        assert_eq!(before["issue"], event["issue"], "{before:?}");
        assert_eq!(before["late"], true, "{before:?}");
    }
}

#[test]
fn a_failed_sweep_writes_its_late_merges_before_its_sweep_failed_event() {
    let failing = json!({
        "STAND_IN_STDOUT":
            "reconcile: recorded 1 late merge(s): box:12@2026-05-01T10:20:30.000Z\n",
        "STAND_IN_EXIT": "1",
    });
    let run = Build {
        sweep_interval: Some(1),
        sweep_runs: Some(json!([failing, {}])),
        ..Build::default()
    }
    .start("sweep-failed-late-merges");

    run.wait_for_event("sweep-failed");
    let names: Vec<String> = run
        .events()
        .iter()
        .map(|e| e["event"].as_str().unwrap().to_owned())
        .filter(|n| n == "late-merge-recorded" || n == "sweep-failed")
        .collect();
    assert_eq!(names, ["late-merge-recorded", "sweep-failed"], "{names:?}");
    let recorded = run.events_named("late-merge-recorded");
    assert_eq!(recorded[0]["issue"], "12", "{recorded:?}");
}

#[test]
fn a_successful_sweep_keeps_no_output_and_the_status_file_shows_when_it_ended() {
    let mut run = Build {
        sweep_interval: Some(1),
        ..Build::default()
    }
    .start("sweep-last");
    let status = run.wait_for_status("a sweep that ended", |s| {
        !s["projects"][0]["lastSweep"].is_null()
    });
    let last = &status["projects"][0]["lastSweep"];
    assert_eq!(last["succeeded"], true, "{last:?}");
    assert_eq!(last["skippedLogs"], json!([]), "{last:?}");
    let ended = last["ended"].as_str().unwrap();
    assert!(
        katabatic::events::parse_rfc3339(ended).is_some(),
        "{ended:?}"
    );
    // Stopped first: at a 1s interval the next sweep's live output file could be listed.
    run.signal_program("TERM");
    run.wait_for_exit(Duration::from_secs(10));
    let kept: Vec<String> = fs::read_dir(run.state_root.join("projects").join("demo"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("katabatic-late-merge-sweep"))
        .collect();
    assert!(kept.is_empty(), "kept: {kept:?}");
}

#[test]
fn a_sweep_that_skipped_an_unreadable_log_names_it_in_the_status_file() {
    let skipped = json!({
        "STAND_IN_STDERR": "    ?? skipping unreadable log: open /state/logs/run-123.log: permission denied\n",
    });
    let run = Build {
        sweep_interval: Some(1),
        sweep_runs: Some(json!([skipped])),
        ..Build::default()
    }
    .start("sweep-skipped-log");
    let status = run.wait_for_status("a sweep that ended", |s| {
        !s["projects"][0]["lastSweep"].is_null()
    });
    assert_eq!(
        status["projects"][0]["lastSweep"]["skippedLogs"],
        json!(["open /state/logs/run-123.log: permission denied"]),
    );
}

#[test]
fn a_project_whose_code_forge_has_no_pull_requests_starts_no_recover_child_for_its_stranded_claim()
{
    let stranded = r#"{"v":1,"kinds":{"work":{"ready":1,"in_progress":{"marked_free":["1"]}},"research":{"ready":0},"recover":{"ready":1}},"error":null}"#;
    let mut run = Build {
        probe: Some(json!({ "STAND_IN_STDOUT": format!("{stranded}\n") })),
        no_pull_requests: true,
        ..Build::default()
    }
    .start("no-pull-requests");

    let log = run.wait_for("a work Child start", |log| {
        count(log, "start dispatch") >= 1
    });
    // The core picks recover first, so a work Child starting with no recover start before it
    // shows the gate held.
    assert_eq!(count(&log, "start recover"), 0, "{log:?}");
}

/// Three Projects: `demo` and `other` on one Model account and `third` on another. Only `demo`'s
/// Child waits out a limit, and only once the file `resume` exists does it run its Box again.
fn two_projects_on_a_limited_acct_and_a_third(label: &str) -> Run {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let limit_wait = r#"{"v":1,"event":"limit_wait","reset_at":"2026-03-14T12:30:00Z"}"#;
    Build {
        pool: 8,
        work_demand: 1,
        model_acct: Some("team-a"),
        dispatch: Some(json!({
            "STAND_IN_REPORT": format!("{claim}\n{limit_wait}\n"),
            "STAND_IN_WAIT_FOR": "@ROOT@/resume",
            "STAND_IN_REPORT_AFTER": format!("{claim}\n"),
            "STAND_IN_HANG": "1",
        })),
        second_project: Some("other"),
        second_acct: Some("team-a"),
        second_probe_gated: true,
        third_project: Some("third"),
        third_acct: Some("team-b"),
        ..Build::default()
    }
    .start(label)
}

#[test]
fn nothing_starts_on_a_limited_model_account_while_a_child_waits_and_the_others_carry_on() {
    let run = two_projects_on_a_limited_acct_and_a_third("limited-account");
    run.wait_for_event("waiting-out-a-limit");
    // The second Project's Demand arrives only now, so any start of its Children is after the wait.
    fs::write(run.root.join("other-gate"), "").unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    while count(&run.log_of("third-log"), "start dispatch") < 2 {
        assert!(
            Instant::now() < deadline,
            "the third Project did not keep starting Children: {:?}",
            run.log_of("third-log")
        );
        thread::sleep(Duration::from_millis(20));
    }
    // Past two probe intervals, so a Project that was not Held would have started a Child by now.
    thread::sleep(Duration::from_millis(PROBE_BASE_INTERVAL_SECS * 2500));
    let other = run.log_of("other-log");
    assert_eq!(count(&other, "start dispatch"), 0, "{other:?}");
    assert_eq!(count(&run.log(), "start dispatch"), 1, "{:?}", run.log());

    fs::write(run.root.join("resume"), "").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while count(&run.log_of("other-log"), "start dispatch") < 1 {
        assert!(
            Instant::now() < deadline,
            "the second Project started nothing after the wait ended: {:?}",
            run.log_of("other-log")
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_waiting_child_still_holds_its_model_account_across_a_replacement_that_moves_its_project() {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let limit_wait = r#"{"v":1,"event":"limit_wait","reset_at":"2026-03-14T12:30:00Z"}"#;
    let name = "limited-account-replaced";
    // Laid down first so its guard drops after `run`, which kills the program that writes into it.
    let next = Build {
        check_interval: Some(1),
        pool: 8,
        work_demand: 1,
        model_acct: Some("team-b"),
        second_project: Some("other"),
        second_acct: Some("team-a"),
        second_probe_gated: true,
        ..Build::default()
    }
    .lay_down(&format!("{name}-next"));
    let _guard = AppliedBuild(next.clone());
    let run = Build {
        check_interval: Some(1),
        pool: 8,
        work_demand: 1,
        model_acct: Some("team-a"),
        dispatch: Some(json!({
            "STAND_IN_REPORT": format!("{claim}\n{limit_wait}\n"),
            "STAND_IN_WAIT_FOR": "@ROOT@/resume",
            "STAND_IN_REPORT_AFTER": format!("{claim}\n"),
            "STAND_IN_HANG": "1",
        })),
        second_project: Some("other"),
        second_acct: Some("team-a"),
        second_probe_gated: true,
        ..Build::default()
    }
    .start(name);
    run.wait_for_event("waiting-out-a-limit");
    // Only the Child's record says it waits on `team-a`: its Project is on `team-b` from now on.
    apply(&run.state_root, &next);
    run.wait_for_event("replaced");
    // The new build's second Project's Demand arrives only now.
    fs::write(next.join("other-gate"), "").unwrap();

    // Past two probe intervals, so a Project that was not Held would have started a Child by now.
    thread::sleep(Duration::from_millis(PROBE_BASE_INTERVAL_SECS * 2500));
    let other = next.join("other-log");
    let started = || {
        fs::read_to_string(&other)
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with("start dispatch"))
            .count()
    };
    assert_eq!(started(), 0, "{:?}", fs::read_to_string(&other));

    fs::write(run.root.join("resume"), "").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while started() < 1 {
        assert!(
            Instant::now() < deadline,
            "the second Project started nothing after the wait ended: {:?}",
            fs::read_to_string(&other)
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_model_account_limited_and_released_is_one_event_each_naming_the_account() {
    let run = two_projects_on_a_limited_acct_and_a_third("account-events");
    let limited = run.wait_for_event("model-account-limited");
    assert_eq!(limited.len(), 1, "{limited:?}");
    assert_eq!(limited[0]["account"], "team-a", "{limited:?}");
    assert!(run.events_named("model-account-released").is_empty());

    fs::write(run.root.join("resume"), "").unwrap();
    let released = run.wait_for_event("model-account-released");
    assert_eq!(released.len(), 1, "{released:?}");
    assert_eq!(released[0]["account"], "team-a", "{released:?}");
    assert_eq!(run.events_named("model-account-limited").len(), 1);
}

#[test]
fn the_status_shows_a_waiting_child_with_its_reset_and_every_project_on_its_account_as_held() {
    let run = two_projects_on_a_limited_acct_and_a_third("account-status");
    let status = run.wait_for_status("a waiting Child", |s| {
        s["children"]
            .as_array()
            .is_some_and(|c| c.iter().any(|c| !c["waiting"].is_null()))
    });

    let waiting: Vec<&Value> = status["children"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| !c["waiting"].is_null())
        .collect();
    assert_eq!(waiting.len(), 1, "{status:?}");
    assert_eq!(waiting[0]["project"], "demo", "{status:?}");
    assert_eq!(
        waiting[0]["waiting"],
        json!({ "reset": "2026-03-14T12:30:00Z" }),
        "{status:?}"
    );
    let held = |name: &str| -> Value {
        status["projects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == name)
            .unwrap_or_else(|| panic!("no project {name}: {status:?}"))["held"]
            .clone()
    };
    assert_eq!(held("demo"), json!([{ "cause": "model-account" }]));
    assert_eq!(held("other"), json!([{ "cause": "model-account" }]));
    assert_eq!(held("third"), json!([]));
}

#[test]
fn a_project_whose_awake_window_is_closed_is_started_nothing_while_an_awake_one_is() {
    let run = Build {
        work_demand: 4,
        first_asleep: true,
        second_project: Some("other"),
        ..Build::default()
    }
    .start("asleep-project");

    run.wait_for_event("project-asleep");
    let deadline = Instant::now() + Duration::from_secs(10);
    while count(&run.log_of("other-log"), "start dispatch") < 1 {
        assert!(
            Instant::now() < deadline,
            "the awake Project never started: {:?}",
            run.log_of("other-log")
        );
        thread::sleep(Duration::from_millis(20));
    }

    let asleep = run.events_named("project-asleep");
    assert_eq!(asleep.len(), 1, "{asleep:?}");
    assert_eq!(asleep[0]["project"], "demo", "{asleep:?}");
    assert!(run.events_named("project-awake").is_empty());
    assert_eq!(
        run.log().iter().filter(|l| l.starts_with("start ")).count(),
        0,
        "{:?}",
        run.log()
    );
    run.release();
}

/// The verbs of the stand-in starts in `log`, in order, the probes left out.
fn verbs(log: &[String]) -> Vec<&str> {
    log.iter()
        .filter_map(|l| l.strip_prefix("start "))
        .map(|l| l.split(' ').next().unwrap())
        .filter(|verb| *verb != "demand")
        .collect()
}

#[test]
fn a_project_whose_runtime_check_fails_is_held_and_gets_no_build_or_child_while_the_other_is_built_and_started()
 {
    let mut run = Build {
        pool: 4,
        second_project: Some("other"),
        doctor_runs: Some(json!([failing_check()])),
        ..Build::default()
    }
    .start("runtime-held");

    let held = run.wait_for_event_where("held", |e| e["cause"] == "runtime");
    assert_eq!(held[0]["project"], "demo", "{held:?}");
    let reason = held[0]["reason"].as_str().unwrap();
    assert!(reason.contains("bwrap not found on PATH"), "{reason}");
    assert!(reason.contains("install bubblewrap"), "{reason}");

    let deadline = Instant::now() + Duration::from_secs(10);
    while count(&run.log_of("other-log"), "start dispatch") < 1 {
        assert!(
            Instant::now() < deadline,
            "the other Project did not start a Child: {:?}",
            run.log_of("other-log")
        );
        thread::sleep(Duration::from_millis(20));
    }
    let other_log = run.log_of("other-log");
    assert_eq!(
        &verbs(&other_log)[..3],
        ["doctor", "build", "dispatch"],
        "{other_log:?}"
    );
    // Past a probe interval, so a Held Project that still built or started would have by now.
    thread::sleep(Duration::from_millis(2500));
    let log = run.log();
    assert_eq!(verbs(&log), ["doctor"], "{log:?}");

    run.release();
    run.signal_program("TERM");
    run.wait_for_exit(Duration::from_secs(10));
}

#[test]
fn a_held_project_is_built_then_started_for_once_its_runtime_check_passes_at_the_next_interval() {
    let mut run = Build {
        pool: 1,
        work_demand: 1,
        host_check_interval: Some(1),
        doctor_runs: Some(json!([failing_check(), passing_check()])),
        ..Build::default()
    }
    .start("runtime-passes-later");

    let log = run.wait_for("a Child start", |log| started(log).next().is_some());
    let verbs = verbs(&log);
    let first_start = verbs.iter().position(|verb| *verb == "dispatch").unwrap();
    assert_eq!(
        verbs[..=first_start],
        ["doctor", "doctor", "build", "dispatch"],
        "{log:?}"
    );

    let held = run.events_named("held");
    let runtime_held: Vec<&Value> = held.iter().filter(|e| e["cause"] == "runtime").collect();
    assert_eq!(runtime_held.len(), 1, "{held:?}");
    let ended = run.wait_for_event_where("hold-ended", |e| e["cause"] == "runtime");
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0]["reason"], runtime_held[0]["reason"], "{ended:?}");

    run.release();
    run.signal_program("TERM");
    run.wait_for_exit(Duration::from_secs(10));
}

#[test]
fn a_program_asked_to_stop_waits_for_a_runtime_check_still_running() {
    let mut run = Build {
        pool: 1,
        work_demand: 1,
        doctor_runs: Some(json!([{
            "STAND_IN_STDOUT": format!("{PASSING_CHECK}\n"),
            "STAND_IN_STDOUT_WAIT_FOR": "@ROOT@/check-gate",
        }])),
        ..Build::default()
    }
    .start("check-in-flight");

    run.wait_for("the check", |log| count(log, "start doctor") >= 1);
    run.signal_program("TERM");
    thread::sleep(Duration::from_millis(1500));
    assert!(run.program.try_wait().unwrap().is_none(), "{:?}", run.log());

    fs::write(run.root.join("check-gate"), "").unwrap();
    let status = run.wait_for_exit(Duration::from_secs(10));
    assert!(status.success(), "{status}");
    let log = run.log();
    assert_eq!(started(&log).count(), 0, "{log:?}");
    assert_eq!(count(&log, "start build"), 0, "{log:?}");
}

/// The command line a run of the stand-in as a Runtime check was given, from its record.
fn doctor_args(run: &Run, record: &str) -> Vec<String> {
    let record: Value = serde_json::from_slice(&fs::read(run.root.join(record)).unwrap()).unwrap();
    serde_json::from_value(record["args"].clone()).unwrap()
}

#[test]
fn the_runtime_check_asks_for_cgroup_delegation_only_for_the_project_that_requires_it() {
    let mut run = Build {
        pool: 4,
        second_project: Some("other"),
        requires_delegation: true,
        doctor_runs: Some(json!([{
            "STAND_IN_STDOUT": format!("{PASSING_CHECK}\n"),
            "STAND_IN_RECORD": "@ROOT@/demo-doctor.json",
        }])),
        second_doctor: Some(json!({
            "STAND_IN_STDOUT": format!("{PASSING_CHECK}\n"),
            "STAND_IN_RECORD": "@ROOT@/other-doctor.json",
        })),
        ..Build::default()
    }
    .start("runtime-delegation");

    run.wait_for("the first Project's Runtime check", |log| {
        count(log, "start doctor") == 1
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while count(&run.log_of("other-log"), "start doctor") < 1 {
        assert!(
            Instant::now() < deadline,
            "the other Project was not checked"
        );
        thread::sleep(Duration::from_millis(20));
    }

    let demo = doctor_args(&run, "demo-doctor.json");
    let other = doctor_args(&run, "other-doctor.json");
    assert!(
        demo.contains(&"--require-cgroup-delegation".to_string()),
        "{demo:?}"
    );
    assert!(
        !other.contains(&"--require-cgroup-delegation".to_string()),
        "{other:?}"
    );

    run.release();
    run.signal_program("TERM");
    run.wait_for_exit(Duration::from_secs(10));
}

#[test]
fn a_project_that_requires_cgroup_delegation_is_held_with_the_failing_rows_output_while_the_other_is_built_and_started()
 {
    let failing = r#"{"v":1,"pass":false,"rows":[{"name":"cgroup delegation","outcome":"fail","output":"no cgroup v2 subtree delegated to this user","remedy":"enable Delegate=yes"}]}"#;
    let mut run = Build {
        pool: 4,
        second_project: Some("other"),
        requires_delegation: true,
        doctor_runs: Some(json!([{
            "STAND_IN_STDOUT": format!("{failing}\n"),
            "STAND_IN_EXIT": "1",
            "STAND_IN_RECORD": "@ROOT@/demo-doctor.json",
        }])),
        ..Build::default()
    }
    .start("runtime-delegation-held");

    let held = run.wait_for_event_where("held", |e| e["cause"] == "runtime");
    assert_eq!(held[0]["project"], "demo", "{held:?}");
    let reason = held[0]["reason"].as_str().unwrap();
    assert!(
        reason.contains("no cgroup v2 subtree delegated to this user"),
        "{reason}"
    );
    assert!(reason.contains("enable Delegate=yes"), "{reason}");
    let demo = doctor_args(&run, "demo-doctor.json");
    assert!(
        demo.contains(&"--require-cgroup-delegation".to_string()),
        "{demo:?}"
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    while count(&run.log_of("other-log"), "start dispatch") < 1 {
        assert!(
            Instant::now() < deadline,
            "the other Project did not start a Child: {:?}",
            run.log_of("other-log")
        );
        thread::sleep(Duration::from_millis(20));
    }
    let other_held: Vec<Value> = run
        .events_named("held")
        .into_iter()
        .filter(|e| e["project"] == "other" && e["cause"] == "runtime")
        .collect();
    assert!(other_held.is_empty(), "{other_held:?}");
    let log = run.log();
    assert_eq!(verbs(&log), ["doctor"], "{log:?}");

    run.release();
    run.signal_program("TERM");
    run.wait_for_exit(Duration::from_secs(10));
}

fn settled_line(extra: &str) -> String {
    format!(
        r#"{{"v":1,"event":"settled","issue":"1","state":"complete","pr_url":"https://example.test/pr/9"{extra}}}"#
    )
}

fn run_report(name: &str, settled_lines: &[String]) -> Run {
    let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial","pass_log":"pass-1.log"}"#;
    let report = format!("{claim}\n{}\n", settled_lines.join("\n"));
    let run = Build {
        pool: 1,
        work_demand: 1,
        dispatch: Some(json!({ "STAND_IN_REPORT": report })),
        ..Build::default()
    }
    .start(name);
    run.wait_for_event("child-ended");
    run
}

fn run_settled_with(name: &str, extra: &str) -> Run {
    run_report(name, &[settled_line(extra)])
}

#[test]
fn a_settled_record_with_reason_merged_writes_one_pr_merged_event() {
    let run = run_settled_with("pr-merged", r#","reason":"merged""#);

    let merged = run.events_named("pr-merged");
    assert_eq!(merged.len(), 1, "{merged:?}");
    let merged = &merged[0];
    let started = &run.events_named("child-started")[0];
    assert_eq!(merged["project"], "demo", "{merged:?}");
    assert_eq!(merged["slot"], started["slot"], "{merged:?}");
    assert_eq!(merged["child"], started["child"], "{merged:?}");
    assert_eq!(merged["issue"], "1", "{merged:?}");
    assert_eq!(merged["prUrl"], "https://example.test/pr/9", "{merged:?}");
    assert_eq!(merged["late"], false, "{merged:?}");
    let names: Vec<String> = run
        .events()
        .iter()
        .map(|e| e["event"].as_str().unwrap().to_owned())
        .collect();
    let at = |name: &str| names.iter().position(|n| n == name).unwrap();
    assert!(at("pr-merged") < at("child-ended"), "{names:?}");
}

#[test]
fn a_pr_merged_event_carries_the_identity_of_its_child() {
    let run = run_settled_with("pr-merged-identity", r#","reason":"merged""#);

    let merged = &run.events_named("pr-merged")[0];
    let started = &run.events_named("child-started")[0];
    assert!(started["childId"].is_string(), "{started:?}");
    assert_eq!(merged["childId"], started["childId"], "{merged:?}");
}

#[test]
fn a_settled_record_with_another_reason_or_none_writes_no_pr_merged_event() {
    for (name, extra) in [
        ("pr-merged-manual", r#","reason":"manual""#),
        ("pr-merged-guard", r#","reason":"merge-guard-hit""#),
        ("pr-merged-enqueued", r#","reason":"auto-merge-enqueued""#),
        ("pr-merged-no-reason", ""),
    ] {
        let run = run_settled_with(name, extra);

        // The reader sends `pr-merged` ahead of `Ended`, so the end event being there settles it.
        assert!(run.events_named("pr-merged").is_empty(), "{name}");
        let ended = &run.events_named("child-ended")[0];
        assert_eq!(ended["outcome"], "complete", "{name}: {ended:?}");
        assert_eq!(
            ended["prUrl"], "https://example.test/pr/9",
            "{name}: {ended:?}"
        );
    }
}

#[test]
fn a_repeated_merged_settled_record_writes_one_pr_merged_event() {
    let line = settled_line(r#","reason":"merged""#);
    let run = run_report("pr-merged-repeated", &[line.clone(), line]);

    let merged = run.events_named("pr-merged");
    assert_eq!(merged.len(), 1, "{merged:?}");
}

#[test]
fn the_events_database_is_not_open_in_the_program_that_replaces_katabatic() {
    let mut run = Build {
        check_interval: Some(1),
        ..Build::default()
    }
    .start("replace-database-fds");
    run.wait_for("a first probe", |log| count(log, "start demand") >= 1);
    let next = Build::default().lay_down("replace-database-fds-next");
    // The program runs the wrapper with an empty environment, so the tool is named by its path.
    // macOS has no /proc and its /dev/fd entries are not links, so lsof names the open files there.
    let on_path = |name: &str| {
        std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|dir| dir.join(name))
            .find(|tool| tool.is_file())
    };
    let list = if cfg!(target_os = "macos") {
        // macOS ships lsof in /usr/sbin, which a test's own PATH may leave out.
        let lsof = on_path("lsof").unwrap_or_else(|| PathBuf::from("/usr/sbin/lsof"));
        format!("'{}' -a -p $$ -Fn", lsof.display())
    } else {
        let readlink = on_path("readlink").unwrap();
        format!(
            "for fd in /proc/$$/fd/*; do '{}' \"$fd\"; done",
            readlink.display()
        )
    };
    let open = next.join("open-descriptors");
    let wrapper = next.join("bin").join("katabatic");
    // The marker comes after the list, so the test never reads half of it.
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\ncase \"$*\" in *--handoff*) ;; *) exit 0;; esac\n{list} > '{open}'\n: > '{open}.done'\n",
            open = open.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    apply(&run.state_root, &next);

    let done = next.join("open-descriptors.done");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done.exists() {
        assert!(
            Instant::now() < deadline,
            "the replacement never listed its descriptors"
        );
        thread::sleep(Duration::from_millis(20));
    }

    // The database was in use, so its descriptors were the program's to leak.
    assert!(!run.event_column().is_empty());
    let listed = fs::read_to_string(&open).unwrap();
    // lsof prints its `p<pid>` line even when it lists nothing, so only its name lines count.
    let names = listed
        .lines()
        .filter(|line| !cfg!(target_os = "macos") || line.starts_with('n'));
    assert!(names.count() > 0, "no descriptors listed: {listed}");
    assert!(!listed.contains("katabatic.db"), "{listed}");
    drop(run);
    remove_build(&next);
}

fn a_check_now_request(id: &str, made: SystemTime) -> katabatic::requests::Request {
    katabatic::requests::Request {
        id: id.to_string(),
        kind: katabatic::requests::Kind::CheckNow,
        target: "demo".to_string(),
        made,
        origin: katabatic::requests::Origin::Cli {
            user: "operator".to_string(),
        },
    }
}

#[test]
fn a_request_made_while_a_replacement_waits_is_answered_once_by_the_incoming_build() {
    let mut run = Build {
        check_interval: Some(1),
        pool: 2,
        work_demand: 2,
        claim_gated: true,
        ..Build::default()
    }
    .start("request-handoff");
    run.wait_for("a dispatch Child", |log| count(log, "start dispatch") == 1);
    let next = Build::default().lay_down("request-handoff-next");
    apply(&run.state_root, &next);
    run.wait_for_event("began-waiting-to-replace-itself");

    katabatic::requests::write(
        &run.state_root,
        &a_check_now_request("handoff-1", SystemTime::now()),
    )
    .unwrap();
    // Several ticks, each a second: the outgoing build would have answered by now.
    thread::sleep(Duration::from_millis(3500));
    let answers = |run: &Run| -> Vec<Value> {
        let mut events = run.events();
        events.retain(|e| {
            (e["event"] == "request-accepted" || e["event"] == "request-refused")
                && e["request"] == "handoff-1"
        });
        events
    };
    assert!(answers(&run).is_empty(), "{:?}", run.event_lines());
    assert!(run.events_named("replaced").is_empty());
    assert!(
        katabatic::requests::path(&run.state_root)
            .join("handoff-1.json")
            .exists(),
        "the outgoing build took the Request up"
    );

    fs::write(run.root.join("claim-gate"), "").unwrap();
    run.wait_for_event("replaced");
    run.wait_for_event_where("request-accepted", |e| e["request"] == "handoff-1");
    thread::sleep(Duration::from_millis(3000));

    let events = run.events();
    let replaced_at = events
        .iter()
        .position(|e| e["event"] == "replaced")
        .unwrap();
    let answered = answers(&run);
    assert_eq!(answered.len(), 1, "{:?}", run.event_lines());
    assert_eq!(answered[0]["event"], "request-accepted", "{answered:?}");
    let answer_at = events
        .iter()
        .position(|e| e["request"] == "handoff-1")
        .unwrap();
    assert!(replaced_at < answer_at, "{:?}", run.event_lines());
    assert!(
        katabatic::requests::path(&run.state_root)
            .read_dir()
            .unwrap()
            .next()
            .is_none(),
        "the Request file was left"
    );
    drop(run);
    remove_build(&next);
}

#[test]
fn a_request_file_that_is_not_a_request_or_has_an_unknown_schema_is_refused_as_unreadable_and_scheduling_carries_on()
 {
    let run = Build::default().start("request-unreadable");
    let directory = katabatic::requests::path(&run.state_root);
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join("garbage-1.json"), "not a request").unwrap();
    fs::write(
        directory.join("future-1.json"),
        r#"{"schema":2,"id":"future-1","kind":"check-now","target":"demo","made":"2026-01-01T00:00:00Z","origin":{"via":"cli","user":"operator"}}"#,
    )
    .unwrap();

    for stem in ["garbage-1", "future-1"] {
        let refused = run.wait_for_stdout_event_where("request-refused", |e| e["request"] == stem);
        assert_eq!(refused[0]["reason"], "unreadable", "{refused:?}");
        assert!(refused[0].get("target").is_none(), "{refused:?}");
    }
    assert!(
        directory.read_dir().unwrap().next().is_none(),
        "an unreadable file was left"
    );

    katabatic::requests::write(
        &run.state_root,
        &a_check_now_request("fresh-1", SystemTime::now()),
    )
    .unwrap();
    run.wait_for_stdout_event_where("request-accepted", |e| e["request"] == "fresh-1");
}

/// Writes the Project's pause, as the command will, ending `from_now` after now.
fn pause_for(state_root: &Path, project: &str, from_now: Duration) -> SystemTime {
    // The file holds whole seconds.
    let ends = UNIX_EPOCH
        + Duration::from_secs(
            (SystemTime::now() + from_now)
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs(),
        );
    pause_until(state_root, project, ends);
    ends
}

fn pause_until(state_root: &Path, project: &str, ends: SystemTime) {
    katabatic::pauses::write(
        state_root,
        project,
        &katabatic::pauses::Pause {
            made: SystemTime::now(),
            origin: katabatic::requests::Origin::Cli {
                user: "tester".into(),
            },
            ends,
        },
    )
    .unwrap();
}

/// Runs `pause` or `resume` with `args` against `state_root`, as a user would.
fn pause_command(state_root: &Path, command: &str, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_katabatic"))
        .arg(command)
        .args(args)
        .arg("--state-root")
        .arg(state_root)
        .env_clear()
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn the_pause_and_resume_commands_work_while_katabatic_is_running_and_it_notices_both() {
    let run = Build {
        work_demand: 1,
        ..Build::default()
    }
    .start("pause-command-running");
    run.wait_for_event("demand-changed");

    let output = pause_command(&run.state_root, "pause", &["demo", "2h"]);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let paused = run.wait_for_event("paused");
    assert_eq!(paused[0]["project"], "demo", "{paused:?}");
    assert_eq!(paused[0]["origin"]["via"], "cli", "{paused:?}");

    let output = pause_command(&run.state_root, "resume", &["demo"]);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let resumed = run.wait_for_event("resumed");
    assert_eq!(resumed[0]["project"], "demo", "{resumed:?}");
}

/// Puts `text` where the Project's pause file goes, as a build with another format would have.
fn write_pause_text(state_root: &Path, project: &str, text: &str) {
    let path = katabatic::pauses::path(state_root, project);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

#[test]
fn a_pause_file_with_an_unknown_schema_is_honoured_until_its_readable_end() {
    let state_root = scratch_dir("pause-unknown-schema").join("state");
    let ends = katabatic::events::rfc3339(SystemTime::now() + Duration::from_secs(3600)).unwrap();
    write_pause_text(
        &state_root,
        "demo",
        &format!(r#"{{"schema":99,"until":"someday","ends":"{ends}"}}"#),
    );

    let run = Build {
        work_demand: 4,
        second_project: Some("other"),
        state_root: Some(state_root),
        ..Build::default()
    }
    .start("pause-unknown-schema");

    run.wait_for_stdout_event_where("child-started", |e| e["project"] == "other");
    assert_eq!(count(&run.log(), "start demand"), 0, "{:?}", run.log());
    run.release();
}

#[test]
fn a_pause_reaching_its_end_while_katabatic_runs_is_removed_recorded_and_the_project_starts() {
    let state_root = scratch_dir("pause-expires").join("state");
    let ends = pause_for(&state_root, "demo", Duration::from_secs(2));

    let run = Build {
        work_demand: 1,
        state_root: Some(state_root.clone()),
        ..Build::default()
    }
    .start("pause-expires");

    let expired = run.wait_for_event("pause-expired");
    assert_eq!(expired.len(), 1, "{expired:?}");
    assert_eq!(
        expired[0]["ends"],
        katabatic::events::rfc3339(ends).unwrap(),
        "{expired:?}"
    );
    assert!(!katabatic::pauses::path(&state_root, "demo").exists());
    run.wait_for_event("child-started");
    assert!(SystemTime::now() >= ends);
    run.release();
}

#[test]
fn a_pause_made_over_the_one_that_ends_is_not_removed_at_the_old_end_but_taken_as_found() {
    let state_root = scratch_dir("pause-replaced-at-end").join("state");
    let ends = pause_for(&state_root, "demo", Duration::from_secs(8));
    // The link watcher, which also looks at the pause files, ticks only once an hour, so nothing
    // but the end timer reaches the core after the file is read at start.
    let run = Build {
        work_demand: 1,
        check_interval: Some(3600),
        state_root: Some(state_root.clone()),
        ..Build::default()
    }
    .start("pause-replaced-at-end");
    // The Box build's hold ends once the core is up; `demand-changed` waits for the pause to end.
    run.wait_for_event("hold-ended");
    let later = ends + Duration::from_secs(3600);
    pause_until(&state_root, "demo", later);

    // Recorded only once the end timer has asked for the old pause's removal and found it replaced.
    let paused = run.wait_for_event("paused");

    assert_eq!(paused.len(), 1, "{paused:?}");
    assert_eq!(
        paused[0]["ends"],
        katabatic::events::rfc3339(later).unwrap(),
        "{paused:?}"
    );
    assert!(SystemTime::now() >= ends);
    assert!(run.events_named("pause-expired").is_empty());
    assert_eq!(
        katabatic::pauses::read(&state_root, "demo").map(|p| p.ends()),
        Some(later)
    );
    assert_eq!(count(&run.log(), "start demand"), 0, "{:?}", run.log());
    run.release();
}

/// Makes `build`'s wrapper copy `pause` to `to` when it is started to take over from another
/// program, so the file is there for the incoming program's first read and no running program has
/// seen it before.
fn plant_a_pause_on_handoff(build: &Path, pause: &Path, to: &Path) {
    let cp = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("cp"))
        .find(|cp| cp.is_file())
        .unwrap();
    let wrapper = build.join("bin").join("katabatic");
    let script = fs::read_to_string(&wrapper).unwrap();
    let plant = format!(
        "case \"$*\" in *--handoff*) '{}' '{}' '{}';; esac\n",
        cp.display(),
        pause.display(),
        to.display()
    );
    let (shebang, rest) = script.split_once('\n').unwrap();
    assert!(
        shebang.starts_with("#!"),
        "{} does not start with a shebang: {shebang:?}",
        wrapper.display()
    );
    fs::write(&wrapper, format!("{shebang}\n{plant}{rest}")).unwrap();
}

#[test]
fn a_pause_that_ended_before_a_program_that_replaces_itself_at_start_is_still_recorded_as_expired()
{
    let state_root = scratch_dir("pause-expired-at-start").join("state");
    let run = Build {
        check_interval: Some(1),
        state_root: Some(state_root.clone()),
        ..Build::default()
    }
    .start("pause-expired-at-start");
    run.wait_for_event("demand-changed");
    let ended = UNIX_EPOCH
        + Duration::from_secs(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs()
                - 60,
        );
    let source = scratch_dir("pause-expired-at-start-source").join("state");
    pause_until(&source, "demo", ended);
    // Its link watcher looks only once an hour, so only the link read on start can move it on.
    let newer = Build {
        check_interval: Some(3600),
        state_root: Some(state_root.clone()),
        ..Build::default()
    }
    .lay_down("pause-expired-at-start-newer");
    let older = Build {
        takes_up_no_children: true,
        state_root: Some(state_root.clone()),
        ..Build::default()
    }
    .lay_down("pause-expired-at-start-older");
    repoint_the_link_on_handoff(&newer, &state_root, &older);
    plant_a_pause_on_handoff(
        &newer,
        &katabatic::pauses::path(&source, "demo"),
        &katabatic::pauses::path(&state_root, "demo"),
    );
    apply(&state_root, &newer);

    // Two replacements: this program to the newer build, which replaces itself at once.
    wait_for_replacements(&run, 2);
    let expired = run.events_named("pause-expired");
    assert_eq!(expired.len(), 1, "{expired:?}");
    assert_eq!(
        expired[0]["ends"],
        katabatic::events::rfc3339(ended).unwrap(),
        "{expired:?}"
    );
    assert!(!katabatic::pauses::path(&state_root, "demo").exists());
    drop(run);
    remove_build(&newer);
    remove_build(&older);
}

#[test]
fn an_apply_removing_a_project_removes_its_pause() {
    let state_root = scratch_dir("pause-removed").join("state");
    let run = Build {
        work_demand: 4,
        second_project: Some("other"),
        state_root: Some(state_root.clone()),
        ..Build::default()
    }
    .start("pause-removed");
    run.wait_for_event("demand-changed");
    pause_for(&state_root, "demo", Duration::from_secs(3600));
    run.wait_for_event("paused");

    let without = Build {
        project: "other",
        work_demand: 4,
        state_root: Some(state_root.clone()),
        ..Build::default()
    }
    .lay_down("pause-removed-without");
    apply(&state_root, &without);
    wait_for_replacements(&run, 1);
    // `replaced` is recorded before the incoming build removes undeclared pauses.
    let deadline = Instant::now() + Duration::from_secs(20);
    while katabatic::pauses::path(&state_root, "demo").exists() {
        assert!(
            Instant::now() < deadline,
            "the removed Project's pause was left"
        );
        thread::sleep(Duration::from_millis(20));
    }
    drop(run);
    remove_build(&without);
}

fn wait_for_replacements(run: &Run, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while run.events_named("replaced").len() < count {
        assert!(Instant::now() < deadline, "{:?}", run.stderr());
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_disabled_projects_pause_is_kept_for_when_it_is_enabled_again() {
    let state_root = scratch_dir("pause-disabled").join("state");
    let ends = pause_for(&state_root, "demo", Duration::from_secs(3600));
    let mut run = Build {
        disabled: true,
        state_root: Some(state_root.clone()),
        ..Build::default()
    }
    .start("pause-disabled");
    // Nothing is started for a disabled Project, so there is no output to wait for; the program
    // exiting after it took in its configuration shows it has had its chance to remove the pause.
    run.wait_for_stop_handler();
    run.signal_program("TERM");
    run.wait_for_exit(Duration::from_secs(10));

    assert_eq!(
        katabatic::pauses::read(&state_root, "demo").map(|p| p.ends()),
        Some(ends)
    );
}

#[test]
fn a_project_with_due_sources_starts_one_security_child_that_claims_and_settles_a_source() {
    let run = Build {
        pool: 2,
        security_sources: vec!["osv", "audit"],
        ..Build::default()
    }
    .start("security-sweep");

    let started = run.wait_for_event("child-started");
    assert_eq!(started[0]["kind"], "security", "{started:?}");
    let demand = run.wait_for_event_where("demand-changed", |e| e["security"] == 2);
    assert_eq!(demand[0]["project"], "demo", "{demand:?}");
    for name in ["child-claimed", "box-started"] {
        let events = run.wait_for_event(name);
        assert_eq!(events[0]["source"], "osv", "{name}: {events:?}");
    }
    let status = run.wait_for_status("the claimed source", |s| {
        s["children"][0]["source"] == "osv"
    });
    assert_eq!(status["children"][0]["kind"], "security", "{status}");
    assert_eq!(
        status["projects"][0]["demand"]["security"]["count"], 2,
        "{status}"
    );
    let log = run.log();
    assert_eq!(count(&log, "start security"), 1, "{log:?}");

    run.release();
    let ended = &run.wait_for_event("child-ended")[0];
    assert_eq!(ended["source"], "osv", "{ended:?}");
    assert_eq!(ended["outcome"], "complete", "{ended:?}");
}

#[test]
fn a_settled_security_child_carries_the_sweeps_note_and_its_source_into_the_events_database() {
    let claim = r#"{"v":1,"event":"box","chore":"osv","key_kind":"security","phase":"initial"}"#;
    let settled = r#"{"v":1,"event":"settled","chore":"osv","key_kind":"security","state":"complete","reason":"findings-filed","note":"2 filed, 1 promoted, 1 dropped"}"#;
    let run = Build {
        pool: 1,
        security_sources: vec!["osv"],
        security: Some(json!({
            "STAND_IN_REPORT": format!("{claim}\n"),
            "STAND_IN_WAIT_FOR": "@ROOT@/release",
            "STAND_IN_REPORT_AFTER": format!("{settled}\n"),
        })),
        ..Build::default()
    }
    .start("security-note");
    let child_id = run.wait_for_event("child-started")[0]["childId"]
        .as_str()
        .unwrap()
        .to_string();
    run.wait_for_event("child-claimed");

    run.release();
    let ended = &run.wait_for_event("child-ended")[0];

    assert_eq!(ended["source"], "osv", "{ended:?}");
    assert_eq!(ended["outcome"], "complete", "{ended:?}");
    assert_eq!(ended["why"], "2 filed, 1 promoted, 1 dropped", "{ended:?}");
    let column = |name| run.child_v2_column(&child_id, name);
    assert_eq!(column("kind").as_deref(), Some("security"));
    assert_eq!(column("source").as_deref(), Some("osv"));
    assert_eq!(column("outcome").as_deref(), Some("complete"));
    assert_eq!(
        column("why").as_deref(),
        Some("2 filed, 1 promoted, 1 dropped")
    );
}

#[test]
fn an_abort_ends_a_running_security_child_as_stopped_on_request() {
    let claim = r#"{"v":1,"event":"box","chore":"osv","key_kind":"security","phase":"initial"}"#;
    let released = r#"{"v":1,"event":"settled","chore":"osv","key_kind":"security"}"#;
    let run = Build {
        pool: 1,
        security_sources: vec!["osv"],
        security: Some(json!({
            "STAND_IN_REPORT": format!("{claim}\n"),
            "STAND_IN_SIGNALS": "@ROOT@/signals",
            "STAND_IN_EXIT_ON_SIGNAL": "2",
            "STAND_IN_REPORT_ON_STOP": format!("{released}\n"),
            "STAND_IN_EXIT": "7",
            "STAND_IN_HANG": "1",
        })),
        ..Build::default()
    }
    .start("security-abort");
    let child_id = run.wait_for_event("child-started")[0]["childId"]
        .as_str()
        .unwrap()
        .to_string();
    run.wait_for_event("child-claimed");

    let output = abort(&run.state_root, &child_id);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let ended = &run.wait_for_event("child-ended")[0];
    assert_eq!(ended["stoppedOnRequest"], true, "{ended:?}");
    assert_eq!(ended["code"], 7, "{ended:?}");
    assert_eq!(ended["source"], "osv", "{ended:?}");
}

#[test]
fn an_apply_during_a_sweep_hands_the_security_child_to_the_new_build_with_its_kind_and_source() {
    let run = Build {
        check_interval: Some(1),
        pool: 1,
        security_sources: vec!["osv"],
        ..Build::default()
    }
    .start("security-handoff");
    run.wait_for_event("child-claimed");
    let before = run.events_named("child-started")[0]["childId"].clone();
    let next = Build::default().lay_down("security-handoff-next");
    apply(&run.state_root, &next);
    run.wait_for_event("replaced");

    let status = run.wait_for_status("the handed Child", |s| s["children"][0]["source"] == "osv");
    let child = &status["children"][0];
    assert_eq!(child["kind"], "security", "{status}");
    assert_eq!(child["issue"], Value::Null, "{status}");
    assert_eq!(status["children"].as_array().unwrap().len(), 1, "{status}");

    run.release();
    let ended = &run.wait_for_event("child-ended")[0];
    assert_eq!(ended["childId"], before, "{ended:?}");
    assert_eq!(ended["source"], "osv", "{ended:?}");
    assert!(run.events_named("child-adopted").is_empty());
    drop(run);
    remove_build(&next);
}
