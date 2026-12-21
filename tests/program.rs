//! The Katabatic program run against a fixture build and stand-in launchers. It asserts only on
//! what the stand-ins log about how and in what order they were started, and on what the program
//! prints; the scheduling rules themselves are the core's tests.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::json;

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
    work_demand: u64,
    turn_bound: u64,
    hang_first_dispatch: bool,
}

impl Default for Build {
    fn default() -> Self {
        Build {
            pool: 2,
            research_demand: 0,
            work_demand: 0,
            turn_bound: 30,
            hang_first_dispatch: false,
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
            r#"{{"v":1,"kinds":{{"work":{{"ready":{}}},"research":{{"ready":{}}},"recover":{{"ready":0}}}},"error":null}}"#,
            self.work_demand, self.research_demand
        );
        let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial"}"#;
        let child = json!({
            "STAND_IN_REPORT": format!("{claim}\n"),
            "STAND_IN_WAIT_FOR": root.join("release"),
        });
        let dispatch = if self.hang_first_dispatch {
            json!([{ "STAND_IN_HANG": "1" }, child])
        } else {
            json!([child])
        };
        let script = json!({
            "env": { "STAND_IN_RECORD": root.join("record.json") },
            "log": root.join("log"),
            "runs": {
                "demand": [{ "STAND_IN_STDOUT": demand }],
                "research": [child],
                "dispatch": dispatch,
            },
        });
        fs::write(
            bin.join("demo.script.json"),
            serde_json::to_vec(&script).unwrap(),
        )
        .unwrap();

        let program = launcher.to_str().unwrap();
        let description = json!({
            "host": {
                "backingOff": { "ceiling": 3601, "firstWait": 301, "threshold": 4 },
                "child": { "abortWait": 5, "turnBound": self.turn_bound },
                "lateMergeSweep": { "interval": 602, "timeLimit": 302 },
                "pool": { "size": self.pool },
                "probe": { "baseInterval": 1, "idleCeiling": 601, "timeLimit": 30 },
                "runtime": "bwrap",
                "secretsFile": null,
            },
            "katabatic": program,
            "projects": { "demo": {
                "credentialNames": [],
                "driver": "claude",
                "enabled": true,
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
        let description_path = root.join("description.json");
        fs::write(&description_path, serde_json::to_vec(&description).unwrap()).unwrap();

        let stdout = fs::File::create(root.join("stdout")).unwrap();
        let program = Command::new(env!("CARGO_BIN_EXE_katabatic"))
            .arg("--description")
            .arg(&description_path)
            .arg("--state-root")
            .arg(root.join("state"))
            .env_clear()
            .stdin(Stdio::null())
            .stdout(stdout)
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
