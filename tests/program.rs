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
}

impl Drop for Run {
    fn drop(&mut self) {
        let _ = self.program.kill();
        let _ = self.program.wait();
        let _ = fs::write(self.release_path(), "");
    }
}

struct Build {
    pool: u64,
    work_demand: u64,
    turn_bound: u64,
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
            r#"{{"v":1,"kinds":{{"work":{{"ready":{}}},"research":{{"ready":0}},"recover":{{"ready":0}}}},"error":null}}"#,
            self.work_demand
        );
        let claim = r#"{"v":1,"event":"box","issue":"1","phase":"initial"}"#;
        let script = json!({
            "env": { "STAND_IN_RECORD": root.join("record.json") },
            "log": root.join("log"),
            "runs": {
                "demand": [{ "STAND_IN_STDOUT": demand }],
                "dispatch": [{
                    "STAND_IN_REPORT": format!("{claim}\n"),
                    "STAND_IN_WAIT_FOR": root.join("release"),
                }],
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

fn pid(line: &str) -> &str {
    line.rsplit(' ').next().unwrap()
}

#[test]
fn the_pool_fills_to_its_size_and_a_released_slot_is_refilled() {
    let mut run = Build {
        pool: 2,
        work_demand: 4,
        turn_bound: 30,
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
