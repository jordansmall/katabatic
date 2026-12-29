//! `katabatic stats <project>` run as a separate process against a State root whose Applied build
//! names a stand-in launcher, asserting only on its exit code, stdout, and what the stand-in records.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn scratch(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "katabatic-stats-command-{label}-{}-{}-{nanos}",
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
    dir: PathBuf,
    root: PathBuf,
}

impl Fixture {
    /// A State root with a build Applied whose Project `demo` launches a stand-in, which gets
    /// `script_env` as its variables and records itself in `record.json` under the fixture.
    fn new(label: &str, script_env: Value) -> Fixture {
        let dir = scratch(label);
        let root = dir.join("root");
        let build = dir.join("build");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&build).unwrap();
        fs::create_dir_all(root.join("projects/demo")).unwrap();

        let launcher = dir.join("launcher");
        symlink(stand_in(), &launcher).unwrap();
        let mut env = script_env;
        env["STAND_IN_RECORD"] = json!(dir.join("record.json"));
        fs::write(
            dir.join("launcher.script.json"),
            json!({ "env": env }).to_string(),
        )
        .unwrap();

        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/description.json");
        let mut description: Value = serde_json::from_slice(&fs::read(fixture).unwrap()).unwrap();
        description["projects"]["demo"]["launcher"] = json!(launcher);
        fs::write(build.join("description.json"), description.to_string()).unwrap();
        symlink(&build, root.join("applied")).unwrap();
        Fixture { dir, root }
    }

    /// Rewrites the Applied build's description through `change`.
    fn edit_description(&self, change: impl FnOnce(&mut Value)) {
        let path = self.dir.join("build/description.json");
        let mut description: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        change(&mut description);
        fs::write(path, description.to_string()).unwrap();
    }

    fn stats(&self, project: &str) -> Output {
        Command::new(env!("CARGO_BIN_EXE_katabatic"))
            .env_clear()
            .arg("stats")
            .arg(project)
            .arg("--state-root")
            .arg(&self.root)
            .output()
            .unwrap()
    }

    fn record(&self) -> Value {
        serde_json::from_slice(&fs::read(self.dir.join("record.json")).unwrap()).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn the_launchers_stdout_is_printed_byte_for_byte_and_it_is_asked_for_stats_json() {
    let answer = "{\"a\":1}\r\n\n  é tab\there\n\nno final newline";
    let fx = Fixture::new("passthrough", json!({ "STAND_IN_STDOUT": answer }));

    let output = fx.stats("demo");

    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, answer.as_bytes());
    assert_eq!(fx.record()["args"], json!(["stats", "--json"]));
}

#[test]
fn the_launchers_stderr_passes_through_byte_for_byte() {
    let noise = "warn: first\r\n\n  é tab\there\nno final newline";
    let fx = Fixture::new("stderr", json!({ "STAND_IN_STDERR": noise }));

    let output = fx.stats("demo");

    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stderr, noise.as_bytes());
}

#[test]
fn the_command_exits_with_the_launchers_exit_code() {
    let fx = Fixture::new("exit-code", json!({ "STAND_IN_EXIT": "7" }));

    let output = fx.stats("demo");

    assert_eq!(output.status.code(), Some(7), "{output:?}");
}

#[test]
fn the_launcher_runs_in_the_projects_state_directory_with_the_probe_environment_and_no_credentials()
{
    const VALUE: &str = "tok-5f1c0de-do-not-leak";
    let fx = Fixture::new("environment", json!({}));
    let secrets = |file: &str, body: String| {
        let path = fx.dir.join(file);
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        path
    };
    let host_file = secrets("host.secrets", format!("GH_TOKEN={VALUE}\n"));
    let project_file = secrets("demo.secrets", format!("ANTHROPIC_API_KEY={VALUE}\n"));
    fx.edit_description(|d| {
        d["host"]["secretsFile"] = json!(host_file);
        d["host"]["extraVars"]["STATS_PROBE_MARKER"] = json!("from-extra-vars");
        d["projects"]["demo"]["secretsFile"] = json!(project_file);
    });

    let output = fx.stats("demo");

    assert!(output.status.success(), "{output:?}");
    let record = fx.record();
    let state_dir = fx.root.join("projects/demo").canonicalize().unwrap();
    assert_eq!(Path::new(record["cwd"].as_str().unwrap()), state_dir);
    let env = record["env"].as_object().unwrap();
    for base in ["PATH", "HOME", "USER", "GIT_CONFIG_GLOBAL"] {
        assert!(env.contains_key(base), "{base} missing from {env:?}");
    }
    assert_eq!(
        env.contains_key("XDG_RUNTIME_DIR"),
        !cfg!(target_os = "macos"),
        "{env:?}"
    );
    assert_eq!(env["TMPDIR"], "/tmp");
    assert_eq!(env["LANG"], "C.UTF-8");
    assert_eq!(env["GIT_CONFIG_NOSYSTEM"], "1");
    assert_eq!(env["STATS_PROBE_MARKER"], "from-extra-vars");
    let everything = record["env"].to_string();
    for secret in [
        "GH_TOKEN",
        "ANTHROPIC_API_KEY",
        "CLAUDE_CODE_OAUTH_TOKEN",
        VALUE,
    ] {
        // Never the credential itself in the message: CodeQL reads that as logging it in cleartext.
        assert!(
            !everything.contains(secret),
            "a credential reached the launcher: {everything}"
        );
    }
}

#[test]
fn an_unknown_project_is_refused_by_name_on_one_line_and_nothing_starts() {
    let fx = Fixture::new("unknown", json!({}));
    let build = fx.dir.join("build").canonicalize().unwrap();

    for name in ["ghost", "two\nlines\u{1b}[0m"] {
        let output = fx.stats(name);

        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert_eq!(
            String::from_utf8(output.stderr).unwrap(),
            format!(
                "katabatic: no Project named {name:?} in the Applied build {}\n",
                build.display()
            )
        );
        assert!(!fx.dir.join("record.json").exists(), "the launcher started");
        assert!(!fx.root.join("projects").join(name).exists());
    }
}

#[test]
fn a_project_with_no_state_directory_is_refused_by_name_and_nothing_is_created() {
    let fx = Fixture::new("never-started", json!({}));
    fs::remove_dir_all(fx.root.join("projects")).unwrap();

    let output = fx.stats("demo");

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.starts_with("katabatic: ") && stderr.contains("\"demo\""),
        "{stderr:?}"
    );
    assert_eq!(stderr.matches('\n').count(), 1, "{stderr:?}");
    assert!(!fx.dir.join("record.json").exists(), "the launcher started");
    assert!(!fx.root.join("projects").exists());
}

#[test]
fn a_launcher_ended_by_a_signal_makes_the_command_exit_with_128_plus_the_signal() {
    let fx = Fixture::new("signalled", json!({ "STAND_IN_KILL": "9" }));

    let output = fx.stats("demo");

    assert_eq!(output.status.code(), Some(137), "{output:?}");
}

#[test]
fn the_description_prefix_is_skipped_unread_and_the_command_behaves_as_plain_stats() {
    let fx = Fixture::new(
        "description-prefix",
        json!({ "STAND_IN_STDOUT": "{\"a\":1}\n", "STAND_IN_EXIT": "7" }),
    );
    let missing = fx.dir.join("no-such-description.json");

    let output = Command::new(env!("CARGO_BIN_EXE_katabatic"))
        .env_clear()
        .arg("--description")
        .arg(&missing)
        .args(["stats", "demo", "--state-root"])
        .arg(&fx.root)
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(7), "{output:?}");
    assert_eq!(output.stdout, b"{\"a\":1}\n");
    assert_eq!(fx.record()["args"], json!(["stats", "--json"]));
}

#[test]
fn a_disabled_project_is_refused_by_name_and_nothing_starts_or_is_created() {
    let fx = Fixture::new("disabled", json!({}));
    fx.edit_description(|d| d["projects"]["demo"] = json!({ "enabled": false }));
    fs::remove_dir_all(fx.root.join("projects")).unwrap();
    let build = fx.dir.join("build").canonicalize().unwrap();

    let output = fx.stats("demo");

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        format!(
            "katabatic: no Project named \"demo\" in the Applied build {}\n",
            build.display()
        )
    );
    assert!(!fx.dir.join("record.json").exists(), "the launcher started");
    assert!(!fx.root.join("projects").exists());
}

#[test]
fn when_nothing_is_applied_the_command_is_refused_with_nothing_on_stdout() {
    let fx = Fixture::new("nothing-applied", json!({}));
    fs::remove_file(fx.root.join("applied")).unwrap();

    let output = fx.stats("demo");

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.starts_with("katabatic: nothing is Applied at "),
        "{stderr:?}"
    );
    assert!(!fx.dir.join("record.json").exists(), "the launcher started");
}
