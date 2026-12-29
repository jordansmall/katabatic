use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use katabatic::secret_command::{CommandProblem, run};

const LIMIT: Duration = Duration::from_secs(10);

fn no_env() -> BTreeMap<String, String> {
    BTreeMap::new()
}

#[test]
fn trailing_newlines_are_trimmed() {
    assert_eq!(
        run("printf 'hunter2\\n\\n'", &no_env(), LIMIT),
        Ok("hunter2".to_string())
    );
}

#[test]
fn crlf_endings_are_trimmed() {
    assert_eq!(
        run("printf 'hunter2\\r\\n'", &no_env(), LIMIT),
        Ok("hunter2".to_string())
    );
}

#[test]
fn interior_newlines_are_kept() {
    assert_eq!(
        run("printf 'a\\nb\\n'", &no_env(), LIMIT),
        Ok("a\nb".to_string())
    );
}

#[test]
fn non_zero_exit_fails_even_with_output() {
    assert_eq!(
        run("printf 'partial'; exit 3", &no_env(), LIMIT),
        Err(CommandProblem::Failed)
    );
}

#[test]
fn empty_output_is_empty() {
    assert_eq!(run("true", &no_env(), LIMIT), Err(CommandProblem::Empty));
}

#[test]
fn newline_only_output_is_empty() {
    assert_eq!(
        run("printf '\\r\\n\\n'", &no_env(), LIMIT),
        Err(CommandProblem::Empty)
    );
}

#[test]
fn missing_program_fails() {
    assert_eq!(
        run("/nonexistent/vault read x", &no_env(), LIMIT),
        Err(CommandProblem::Failed)
    );
}

#[test]
fn non_utf8_output_fails() {
    assert_eq!(
        run("printf '\\377\\376'", &no_env(), LIMIT),
        Err(CommandProblem::Failed)
    );
}

#[test]
fn command_sees_exactly_the_env_passed() {
    let env = BTreeMap::from([("FOO".to_string(), "bar".to_string())]);
    assert_eq!(
        run("echo \"$FOO|${HOME-unset}\"", &env, LIMIT),
        Ok("bar|unset".to_string())
    );
}

#[test]
fn stdin_is_null() {
    assert_eq!(
        run("read x; echo \"[$x]\"", &no_env(), LIMIT),
        Ok("[]".to_string())
    );
}

#[test]
fn stderr_is_discarded() {
    assert_eq!(
        run("echo leaked >&2; echo value", &no_env(), LIMIT),
        Ok("value".to_string())
    );
}

fn run_timed(command: &str, limit: Duration) -> (Result<String, CommandProblem>, Duration) {
    let start = Instant::now();
    let result = run(command, &no_env(), limit);
    (result, start.elapsed())
}

#[test]
fn running_out_of_time_times_out() {
    let (result, elapsed) = run_timed("/bin/sleep 30", Duration::from_millis(300));
    assert_eq!(result, Err(CommandProblem::TimedOut));
    assert!(elapsed < Duration::from_secs(5), "took {elapsed:?}");
}

#[test]
fn grandchild_holding_stdout_cannot_outlast_the_limit() {
    let (result, elapsed) = run_timed("/bin/sleep 30 & echo x", Duration::from_millis(300));
    assert_eq!(result, Err(CommandProblem::TimedOut));
    assert!(elapsed < Duration::from_secs(5), "took {elapsed:?}");
}

#[test]
fn quick_command_returns_well_before_the_limit() {
    let (result, elapsed) = run_timed("echo ok", Duration::from_secs(30));
    assert_eq!(result, Ok("ok".to_string()));
    assert!(elapsed < Duration::from_secs(5), "took {elapsed:?}");
}

fn open_fd_count() -> usize {
    // /dev/fd lists the caller's descriptors on Linux and macOS alike; /proc exists only on Linux.
    std::fs::read_dir("/dev/fd").unwrap().count()
}

#[test]
fn escaped_grandchild_holding_stdout_does_not_leak_descriptors() {
    // `set -m` gives the background job its own process group, so killing the
    // shell's group cannot reach it and it keeps the pipe's write end open.
    let command = "set -m; /bin/sleep 10 & echo x";
    let before = open_fd_count();
    for _ in 0..20 {
        let (result, elapsed) = run_timed(command, Duration::from_millis(200));
        assert_eq!(result, Err(CommandProblem::TimedOut));
        assert!(elapsed < Duration::from_secs(5), "took {elapsed:?}");
    }
    // Other tests in this binary hold descriptors briefly, so let those drain;
    // a leak is one per call and never does.
    let give_up = Instant::now() + Duration::from_secs(2);
    while open_fd_count() > before + 5 && Instant::now() < give_up {
        std::thread::sleep(Duration::from_millis(20));
    }
    let after = open_fd_count();
    assert!(
        after <= before + 5,
        "descriptors grew from {before} to {after}"
    );
}
