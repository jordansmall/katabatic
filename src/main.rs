use std::ffi::OsString;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime};

use katabatic::{
    child_record, comparison, description, disk, events, gc_root, identity::Generator, launch,
    lock, pauses, program, read_model, requests, state_root, status_command, status_reader,
};

const USAGE: &str = "usage: katabatic --description <path>\n       \
                     katabatic --description <path> run [--state-root <dir>]\n       \
                     katabatic --description <path> check --state-root <dir>\n       \
                     katabatic --description <path> disk [--json] --state-root <dir>\n       \
                     katabatic --description <path> takes-up-children\n       \
                     katabatic status [--json] --state-root <dir>\n       \
                     katabatic check-now <project> --state-root <dir>\n       \
                     katabatic try-again <project> --state-root <dir>\n       \
                     katabatic abort <child> --state-root <dir>\n       \
                     katabatic pause <project> [<length>] --state-root <dir>\n       \
                     katabatic resume <project> --state-root <dir>\n       \
                     katabatic stats <project> --state-root <dir>\n       \
                     katabatic compare [<old-build>] <new-build> [--json]\n       \
                     katabatic apply <build> [--state-root <dir>]";

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    // A build's own program always passes its description first; Apply and status don't read it,
    // and stats reads the Applied build's own instead.
    let args = match args.as_slice() {
        [flag, _, command, ..]
            if flag == "--description"
                && (command == "apply"
                    || command == "status"
                    || command == "check-now"
                    || command == "try-again"
                    || command == "abort"
                    || command == "pause"
                    || command == "resume"
                    || command == "stats"
                    || command == "compare") =>
        {
            &args[2..]
        }
        _ => &args[..],
    };
    let (path, setting, handoff) = match args {
        [command, build, rest @ ..] if command == "apply" => match apply_flags(rest) {
            Some(setting) => {
                return match apply(Path::new(build), setting.as_deref()) {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(message) => {
                        eprintln!("katabatic: {message}");
                        ExitCode::from(1)
                    }
                };
            }
            None => {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        },
        [command, rest @ ..] if command == "status" => match status_flags(rest) {
            Some((root, json)) => return status(Path::new(root), json),
            None => {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        },
        // One build is no earlier build: matched first so `compare <new> --json` is not two builds.
        [command, flag] if command == "compare" && flag.to_string_lossy().starts_with("--") => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
        [command, new] if command == "compare" => return compare(None, Path::new(new), false),
        [command, new, json] if command == "compare" && json == "--json" => {
            return compare(None, Path::new(new), true);
        }
        [command, _, flag, ..]
            if command == "compare" && flag.to_string_lossy().starts_with("--") =>
        {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
        [command, old, new, rest @ ..] if command == "compare" => match rest {
            [] => return compare(Some(Path::new(old)), Path::new(new), false),
            [json] if json == "--json" => {
                return compare(Some(Path::new(old)), Path::new(new), true);
            }
            _ => {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        },
        [command, project, root_flag, root]
            if command == "stats" && root_flag == "--state-root" =>
        {
            return stats(project, Path::new(root));
        }
        [command, project, root_flag, root]
            if command == "check-now" && root_flag == "--state-root" =>
        {
            return ask(
                requests::Kind::CheckNow,
                project,
                Path::new(root),
                |project| format!("Accepted: {project} was asked to check for work now."),
            );
        }
        [command, project, root_flag, root]
            if command == "try-again" && root_flag == "--state-root" =>
        {
            return ask(
                requests::Kind::TryAgain,
                project,
                Path::new(root),
                |project| format!("Accepted: {project} was asked to start its Trial Child now."),
            );
        }
        [command, child, root_flag, root] if command == "abort" && root_flag == "--state-root" => {
            return ask(requests::Kind::Abort, child, Path::new(root), |child| {
                format!("Accepted: Child {child} was asked to abort; its issue may be taken again.")
            });
        }
        [command, project, root_flag, root]
            if command == "pause" && root_flag == "--state-root" =>
        {
            return pause(project, None, Path::new(root));
        }
        [command, project, length, root_flag, root]
            if command == "pause" && root_flag == "--state-root" =>
        {
            return pause(project, Some(length), Path::new(root));
        }
        [command, project, root_flag, root]
            if command == "resume" && root_flag == "--state-root" =>
        {
            return resume(project, Path::new(root));
        }
        // Only reads the description: never touches the State root or what is Applied.
        [flag, path] if flag == "--description" => return read_only(Path::new(path)),
        // Answers before anything is read: an older build refuses it, and that refusal is the
        // answer "no".
        [flag, _, command] if flag == "--description" && command == "takes-up-children" => {
            return ExitCode::SUCCESS;
        }
        [flag, path, command, root_flag, root]
            if flag == "--description" && command == "check" && root_flag == "--state-root" =>
        {
            return check(Path::new(path), Path::new(root));
        }
        [flag, path, command, rest @ ..] if flag == "--description" && command == "disk" => {
            return match disk_flags(rest) {
                Some((root, json)) => disk(Path::new(path), Path::new(root), json),
                None => {
                    eprintln!("{USAGE}");
                    ExitCode::from(2)
                }
            };
        }
        [flag, path, command, rest @ ..] if flag == "--description" && command == "run" => {
            match rest {
                [] => (PathBuf::from(path), None, None),
                [root_flag, root] if root_flag == "--state-root" => {
                    (PathBuf::from(path), Some(PathBuf::from(root)), None)
                }
                [root_flag, root, handoff_flag, fd, old]
                    if root_flag == "--state-root" && handoff_flag == "--handoff" =>
                {
                    let Some(lock) = fd.to_str().and_then(|fd| fd.parse().ok()) else {
                        eprintln!("{USAGE}");
                        return ExitCode::from(2);
                    };
                    let handoff = program::Handoff {
                        lock,
                        old: PathBuf::from(old),
                        children: Vec::new(),
                    };
                    (
                        PathBuf::from(path),
                        Some(PathBuf::from(root)),
                        Some(handoff),
                    )
                }
                _ => {
                    eprintln!("{USAGE}");
                    return ExitCode::from(2);
                }
            }
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(&path, setting.as_deref(), handoff) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("katabatic: {message}");
            ExitCode::from(1)
        }
    }
}

/// Runs the Project's launcher as `stats --json` from the Applied build, printing what it prints
/// and exiting as it does. Katabatic never reads the output.
fn stats(project: &OsString, root: &Path) -> ExitCode {
    match run_stats(project, root) {
        Ok(status) => match (status.code(), status.signal()) {
            (Some(code), _) => ExitCode::from(code as u8),
            (None, Some(signal)) => ExitCode::from(128u8.saturating_add(signal as u8)),
            (None, None) => ExitCode::from(1),
        },
        Err(message) => {
            eprintln!("katabatic: {message}");
            ExitCode::from(1)
        }
    }
}

fn run_stats(project: &OsString, root: &Path) -> Result<std::process::ExitStatus, String> {
    let description = state_root::applied_description(root)?;
    let found = project
        .to_str()
        .and_then(|name| description.projects.iter().find(|p| p.name == name));
    let Some(project) = found else {
        // Named by the build it resolved to, which the description does not carry.
        let applied = root.join(state_root::APPLIED);
        let build = applied.canonicalize().unwrap_or(applied);
        return Err(format!(
            "no Project named {project:?} in the Applied build {}",
            build.display()
        ));
    };
    let host = description.launch_host(root.to_path_buf());
    launch::run_attached(
        &host,
        &project.launch_project(),
        &["stats".to_string(), "--json".to_string()],
    )
    .map_err(|e| e.to_string())
}

fn read_only(path: &Path) -> ExitCode {
    match description::read(path) {
        Ok(_) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("katabatic: {e}");
            ExitCode::from(1)
        }
    }
}

/// What Apply asks of the build it is about to make Applied: its description reads, and so does
/// every Child record under the State root. Read-only: no lock, no launcher, nothing created or
/// written, so it is safe beside a running Katabatic. One line per problem.
fn check(path: &Path, state_root: &Path) -> ExitCode {
    let mut problems = Vec::new();
    match description::read(path) {
        Ok(description) => {
            if let Some(file) = &description.time_zone_file
                && let Err(e) = katabatic::awake::Zone::load_named(file)
            {
                problems.push(e);
            }
        }
        Err(e) => problems.push(e.to_string()),
    }
    problems.extend(child_record::check(state_root));
    for problem in &problems {
        eprintln!("katabatic: {problem}");
    }
    if problems.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

/// What the State root takes up on disk, per Project of the build at `path`. Read-only like
/// `check`: no lock, nothing created or written.
fn disk(path: &Path, state_root: &Path, json: bool) -> ExitCode {
    let report = description::read(path)
        .map_err(|e| e.to_string())
        .and_then(|description| {
            if json {
                disk::machine(&description, state_root)
            } else {
                disk::human(&description, state_root)
            }
            .map_err(|e| e.to_string())
        });
    match report {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("katabatic: {message}");
            ExitCode::from(1)
        }
    }
}

/// `disk`'s arguments: `--state-root <dir>` and optionally `--json`, in either order. Returns the
/// State root and whether the machine-readable form was asked for.
fn disk_flags(args: &[OsString]) -> Option<(&OsString, bool)> {
    match args {
        [root_flag, root] if root_flag == "--state-root" => Some((root, false)),
        [json, root_flag, root] if json == "--json" && root_flag == "--state-root" => {
            Some((root, true))
        }
        [root_flag, root, json] if root_flag == "--state-root" && json == "--json" => {
            Some((root, true))
        }
        _ => None,
    }
}

/// Runs the build whose description is at `path` against the State root, once a build is Applied
/// there. Nothing is locked or started before that is known.
fn run(
    path: &Path,
    setting: Option<&Path>,
    handoff: Option<program::Handoff>,
) -> Result<(), String> {
    let root = state_root::from_env(setting).map_err(|e| e.to_string())?;
    // A first run needs no preparation, so the root is made before looking for what is Applied.
    std::fs::create_dir_all(&root)
        .map_err(|e| format!("cannot create the State root {}: {e}", root.display()))?;
    let applied = state_root::applied(&root)
        .map_err(|e| format!("cannot read what is Applied at {}: {e}", root.display()))?;
    let Some(applied) = applied else {
        return Err(format!(
            "nothing is Applied at {}: a build must be Applied first",
            root.display()
        ));
    };
    // Before this program's own description is read: the Applied build must run even when this
    // one's description is unreadable, and nothing is locked or started yet to undo. The exception
    // is a Handoff to a build that takes up no Children.
    // Through the link itself, so a relative target is taken from the State root, not the cwd.
    let applied_build = root.join(state_root::APPLIED).canonicalize().map_err(|e| {
        format!(
            "cannot find the Applied build at {}: {e}",
            applied.display()
        )
    })?;
    // A build that takes up no Children would lose the ones this Handoff carries, so it is not
    // handed to: this build runs instead, and its link watcher waits the Children out before
    // replacing it.
    let ours = belongs_to(path, &applied_build);
    let forward =
        !ours && (handoff.is_none() || state_root::takes_up_children(&applied_build) == Some(true));
    if forward {
        let mut command = std::process::Command::new(applied_build.join("bin").join("katabatic"));
        command.arg("run").arg("--state-root").arg(&root);
        // The lock is still open in this process, so the Applied build must receive the Handoff.
        if let Some(handoff) = &handoff {
            command
                .arg("--handoff")
                .arg(handoff.lock.to_string())
                .arg(&handoff.old);
        }
        let e = command.exec();
        return Err(format!(
            "cannot start the Applied build at {}: {e}",
            applied_build.display()
        ));
    }
    // Before the description is read, or anything else that can fail: a failure after this leaves
    // each Child's record a plain leftover for the next start, not a crossing whose pipe is gone.
    let handoff = handoff
        .map(|handoff| {
            Ok::<_, String>(program::Handoff {
                children: child_record::take_crossed(&root)
                    .map_err(|e| format!("cannot take up the Children handed over: {e}"))?,
                ..handoff
            })
        })
        .transpose()?;
    let description = description::read(path).map_err(|e| e.to_string())?;
    // What the link watcher compares the link with: not the Applied build when a Handoff was not
    // forwarded to it.
    let running = if ours {
        applied_build
    } else {
        build_of(path).unwrap_or(applied_build)
    };
    program::run(&description, root, running, handoff).map_err(|e| e.to_string())
}

/// Makes `build` the Applied build of the State root, once the build has vouched for itself.
/// Nothing is created or changed before the self-check passes.
fn apply(given: &Path, setting: Option<&Path>) -> Result<(), String> {
    let root = state_root::from_env(setting).map_err(|e| e.to_string())?;
    let build = given
        .canonicalize()
        .ok()
        .filter(|build| build.join("description.json").is_file());
    let Some(build) = build else {
        return Err(format!(
            "{} holds no build description (description.json)",
            given.display()
        ));
    };
    self_check(&build, &root)?;
    let wait = apply_wait(&build);
    std::fs::create_dir_all(&root)
        .map_err(|e| format!("cannot create the State root {}: {e}", root.display()))?;
    // Through the link itself: its target may be relative to the State root.
    let already_applied = root
        .join(state_root::APPLIED)
        .canonicalize()
        .ok()
        .as_deref()
        == Some(build.as_path());
    if !already_applied {
        move_link(&root, &build)?;
    }
    let link = root.join(state_root::APPLIED);
    // The link's own mtime, the same clock as `applied.at`: `now` may fall in an earlier second.
    let moved_since = whole_seconds(
        std::fs::symlink_metadata(&link)
            .and_then(|meta| meta.modified())
            .unwrap_or_else(|_| SystemTime::now()),
    );
    // Even when the link already names the build: an earlier Apply may have moved it and then
    // failed to register, and registering again is harmless.
    if gc_root::in_store(&build) {
        gc_root::register(&link, &build).map_err(|why| {
            let state = if already_applied {
                "already points to"
            } else {
                "now points to"
            };
            format!(
                "the Applied link at {} {state} {}, but could not be registered as a \
                 garbage-collector root: {why}",
                link.display(),
                build.display()
            )
        })?;
    }
    if already_applied {
        println!(
            "{} is already the Applied build at {}: nothing changed",
            build.display(),
            root.display()
        );
        return Ok(());
    }

    // Only asked, never locked: a running Katabatic keeps its lock and is told nothing.
    let running = lock::running(&root);
    let message = running.message(&root);
    match running {
        lock::Running::CannotTell(_) => return Err(message),
        lock::Running::Not => {
            println!(
                "Applied {}; {message}: the next start runs it",
                build.display()
            );
            return Ok(());
        }
        lock::Running::Process(_) | lock::Running::OutsideNamespace => {
            println!("Applied {}; {message}", build.display());
        }
    }
    wait_for_replacement(&root, &build, moved_since, wait)
}

fn whole_seconds(time: SystemTime) -> SystemTime {
    let since_epoch = time
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    SystemTime::UNIX_EPOCH + Duration::from_secs(since_epoch.as_secs())
}

/// The build's `appliedBuild.applyWait`, read from its description alone: the strict reader is
/// for a build's own run, and a build from before the option, which Apply must still be able to
/// go back to, has no such key.
fn apply_wait(build: &Path) -> Duration {
    const DEFAULT: Duration = Duration::from_secs(300);
    std::fs::read(build.join("description.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|description| {
            description
                .pointer("/host/appliedBuild/applyWait")?
                .as_u64()
        })
        .filter(|seconds| *seconds > 0)
        .map_or(DEFAULT, Duration::from_secs)
}

/// Reads the status file until the running Katabatic is `build`, its replacement has failed, or
/// `bound` has passed. Only a status whose `applied` names `build` since `moved_since` counts, so
/// a file left by an earlier program, or a failure of an earlier Apply of the same build, is not
/// taken for an answer to this move. The link has moved whichever way this ends.
fn wait_for_replacement(
    root: &Path,
    build: &Path,
    moved_since: SystemTime,
    bound: Duration,
) -> Result<(), String> {
    let deadline = Instant::now() + bound;
    let mut said_waiting = false;
    loop {
        // A file that is missing, unreadable or not JSON is only not there yet. Anything else is
        // read as far as it goes, whatever its schema: the build being applied may be a newer one.
        if let Some(status) = status_reader::read_tolerant(root)
            && about_this_move(&status.katabatic, build, moved_since)
        {
            let katabatic = &status.katabatic;
            if katabatic.build.as_deref().map(Path::new) == Some(build) {
                println!(
                    "Katabatic is now running {}: the replacement is confirmed",
                    build.display()
                );
                return Ok(());
            }
            let replacement = katabatic.replacement.as_ref();
            let state = replacement.map(|replacement| replacement.state.as_str());
            if state == Some("failed") {
                return Err(format!(
                    "the replacement failed ({}); the Applied link has moved and {} stays the \
                     Applied build",
                    replacement
                        .and_then(|replacement| replacement.why.as_deref())
                        .unwrap_or("no reason given"),
                    build.display()
                ));
            }
            if !said_waiting && state == Some("waiting-for-turn") {
                said_waiting = true;
                let holder = status
                    .pool
                    .starting_turn
                    .as_ref()
                    .and_then(|turn| turn.child)
                    .map(|child| format!(" held by Child {child}"))
                    .unwrap_or_default();
                println!(
                    "Katabatic is waiting for the starting turn{holder} before it replaces itself"
                );
            }
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "the Applied link has moved and {} stays the Applied build, but the replacement \
                 is not yet confirmed after {} seconds",
                build.display(),
                bound.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

fn about_this_move(
    katabatic: &status_reader::Katabatic,
    build: &Path,
    moved_since: SystemTime,
) -> bool {
    katabatic.applied.as_ref().is_some_and(|applied| {
        applied.build.as_deref().map(Path::new) == Some(build)
            && applied
                .at
                .as_deref()
                .and_then(events::parse_rfc3339)
                .is_some_and(|at| at >= moved_since)
    })
}

/// Points the State root's link at `build`. The new link is made beside the old one and renamed
/// over it, so a crash leaves the old build Applied or the new one, never neither.
fn move_link(root: &Path, build: &Path) -> Result<(), String> {
    let link = root.join(state_root::APPLIED);
    // Per process, so Applies running at once do not rename each other's new link into place.
    let beside = root.join(format!(
        "{}.new.{}",
        state_root::APPLIED,
        std::process::id()
    ));
    let _ = std::fs::remove_file(&beside);
    std::os::unix::fs::symlink(build, &beside)
        .and_then(|()| std::fs::rename(&beside, &link))
        .map_err(|e| {
            let _ = std::fs::remove_file(&beside);
            format!("cannot make {} the Applied build: {e}", build.display())
        })
}

/// Runs the build's own `check` against the State root: the build must read its description and
/// every Child record there. Each line it reports is one problem and one line of the error.
fn self_check(build: &Path, root: &Path) -> Result<(), String> {
    let program = build.join("bin").join("katabatic");
    let output = std::process::Command::new(&program)
        .args(["check", "--state-root"])
        .arg(root)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("cannot run the build's {}: {e}", program.display()))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut problems: Vec<&str> = stderr
        .lines()
        .map(|line| line.strip_prefix("katabatic: ").unwrap_or(line))
        .filter(|line| !line.trim().is_empty())
        .collect();
    if problems.is_empty() {
        problems.push("");
    }
    // The caller puts `katabatic: ` before the first line only.
    let lines: Vec<String> = problems
        .iter()
        .map(|problem| {
            format!(
                "{} failed its self-check ({}): {problem}",
                build.display(),
                output.status
            )
        })
        .collect();
    Err(lines.join("\nkatabatic: "))
}

/// The State root setting from `apply`'s arguments after the build: none, or `--state-root <dir>`.
fn apply_flags(args: &[OsString]) -> Option<Option<PathBuf>> {
    match args {
        [] => Some(None),
        [root_flag, root] if root_flag == "--state-root" => Some(Some(PathBuf::from(root))),
        _ => None,
    }
}

/// Whether the description at `path` is in `build`'s directory. The program's own executable is
/// no use for this: under Nix it is the shared store binary, not the build's result.
fn belongs_to(path: &Path, build: &Path) -> bool {
    build_of(path).is_some_and(|dir| dir == build)
}

/// The directory of the build whose description is at `path`.
fn build_of(path: &Path) -> Option<PathBuf> {
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty());
    dir.unwrap_or(Path::new(".")).canonicalize().ok()
}

fn compare(old: Option<&Path>, new: &Path, json: bool) -> ExitCode {
    match comparison::compare(old, new) {
        Ok(comparison) => {
            print!(
                "{}",
                if json {
                    comparison::machine(&comparison)
                } else {
                    comparison::human(&comparison)
                }
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("katabatic: {e}");
            ExitCode::from(1)
        }
    }
}

/// Reports the status file; never takes the State root lock, only looks at who holds it.
fn status(state_root: &Path, json: bool) -> ExitCode {
    let report = status_command::read(state_root).and_then(|document| {
        let running = lock::running(state_root);
        let holder = match running {
            lock::Running::Not => None,
            lock::Running::OutsideNamespace => Some(0),
            lock::Running::Process(pid) => Some(pid),
            lock::Running::CannotTell(_) => {
                return Err(status_command::Error::Probe(running.message(state_root)));
            }
        };
        let now = SystemTime::now();
        if json {
            status_command::machine(&document, now, holder.is_some())
        } else {
            status_command::human(&document, now, holder)
        }
    });
    match report {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("katabatic: {e}");
            ExitCode::from(1)
        }
    }
}

/// The State root and whether `--json` was given, from `status`'s arguments: `--json` (at most
/// once) and `--state-root <dir>` (required), in either order.
fn status_flags(args: &[OsString]) -> Option<(&OsString, bool)> {
    match args {
        [json, root_flag, root] if json == "--json" && root_flag == "--state-root" => {
            Some((root, true))
        }
        [root_flag, root, json] if root_flag == "--state-root" && json == "--json" => {
            Some((root, true))
        }
        [root_flag, root] if root_flag == "--state-root" => Some((root, false)),
        _ => None,
    }
}

/// Makes a Request of `kind` for `target` to the running Katabatic and says what it answered;
/// `accepted` words the acceptance. Refuses before writing anything when none is running, by the
/// test `status` uses.
fn ask(
    kind: requests::Kind,
    target: &OsString,
    state_root: &Path,
    accepted: impl FnOnce(&str) -> String,
) -> ExitCode {
    match run_request(kind, target, state_root, accepted) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("katabatic: {message}");
            ExitCode::from(1)
        }
    }
}

fn run_request(
    kind: requests::Kind,
    target: &OsString,
    state_root: &Path,
    accepted: impl FnOnce(&str) -> String,
) -> Result<(), String> {
    let running = lock::running(state_root);
    if matches!(running, lock::Running::Not | lock::Running::CannotTell(_)) {
        return Err(running.message(state_root));
    }
    let target = target.to_str().ok_or_else(|| match kind {
        requests::Kind::CheckNow | requests::Kind::TryAgain => {
            format!("{target:?} is not a Project name")
        }
        requests::Kind::Abort => format!("{target:?} is not a Child"),
    })?;
    // The bound is the Applied build's own: the running Katabatic answers by it too.
    let max_age = state_root::applied_description(state_root)?
        .host_settings
        .requests_max_age;

    let now = SystemTime::now();
    let request = requests::from_cli(&mut Generator::new(), now, kind, target)
        .map_err(|e| format!("cannot make the Request: {e}"))?;
    requests::write(state_root, &request).map_err(|e| {
        format!(
            "cannot write the Request under {}: {e}",
            state_root.display()
        )
    })?;

    let deadline = Instant::now() + max_age;
    let mut unreadable = None;
    loop {
        match read_model::open(state_root).and_then(|model| model.request_answer(&request.id)) {
            Ok(read_model::RequestAnswer::Answered {
                outcome: read_model::Outcome::Accepted,
                ..
            }) => {
                println!("{}", accepted(target));
                return Ok(());
            }
            Ok(read_model::RequestAnswer::Answered {
                outcome: read_model::Outcome::Refused(read_model::Reason::Known(reason)),
                ..
            }) => {
                return Err(format!("refused: {}", refusal_in_words(target, reason)));
            }
            // A refusal whose reason this build cannot name is no answer it can word.
            Ok(_) => {}
            // The database may not be there yet, or be busy: ask again until the bound.
            Err(e) => unreadable = Some(unavailable_in_words(state_root, e)),
        }
        if Instant::now() >= deadline {
            let why = unreadable
                .map(|e| format!(" (the Events database could not be read: {e})"))
                .unwrap_or_default();
            return Err(format!(
                "no answer from Katabatic within {} seconds{why}",
                max_age.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Pauses `project` for `length`, or for the longest pause when none is given. Works whether or
/// not Katabatic is running: a pause is a file the running one notices, not a Request.
fn pause(project: &OsString, length: Option<&OsString>, state_root: &Path) -> ExitCode {
    match run_pause(project, length, state_root) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("katabatic: {message}");
            ExitCode::from(1)
        }
    }
}

/// Removes `project`'s pause at once.
fn resume(project: &OsString, state_root: &Path) -> ExitCode {
    match run_resume(project, state_root) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("katabatic: {message}");
            ExitCode::from(1)
        }
    }
}

fn run_resume(project: &OsString, state_root: &Path) -> Result<(), String> {
    let project = project
        .to_str()
        .ok_or_else(|| format!("{project:?} is not a Project name"))?;
    let description = state_root::applied_description(state_root)?;
    if pauses::resume(state_root, &description, project).map_err(|e| e.to_string())? {
        println!("Resumed: {project} is no longer Paused.");
    } else {
        println!("{project} was not Paused.");
    }
    Ok(())
}

fn run_pause(
    project: &OsString,
    length: Option<&OsString>,
    state_root: &Path,
) -> Result<(), String> {
    let project = project
        .to_str()
        .ok_or_else(|| format!("{project:?} is not a Project name"))?;
    let length = length
        .map(|text| {
            text.to_str()
                .and_then(pauses::parse_length)
                .ok_or_else(|| pauses::not_a_length(text))
        })
        .transpose()?;
    let description = state_root::applied_description(state_root)?;
    let (_, user) =
        launch::current_account().map_err(|e| format!("cannot tell who you are: {e}"))?;
    let made = pauses::pause(
        state_root,
        &description,
        project,
        length,
        requests::Origin::Cli { user },
        SystemTime::now(),
    )
    .map_err(|e| e.to_string())?;
    let ends = events::rfc3339(made.ends).unwrap_or_default();
    println!("Paused: {project} until {ends}.");
    Ok(())
}

fn unavailable_in_words(state_root: &Path, why: read_model::Unavailable) -> String {
    match why {
        read_model::Unavailable::Missing => format!(
            "unable to open database file: {}",
            state_root
                .join(katabatic::events_database::FILE_NAME)
                .display()
        ),
        read_model::Unavailable::NoViews => "no such table: events_v1".to_string(),
        read_model::Unavailable::Unopenable(e) | read_model::Unavailable::Unreadable(e) => e,
    }
}

fn refusal_in_words(target: &str, reason: requests::Refusal) -> String {
    match reason {
        requests::Refusal::NoSuchProject => format!("there is no Project named {target}"),
        requests::Refusal::Disabled => format!("{target} is disabled"),
        requests::Refusal::Asleep => format!("{target} is outside its Awake window"),
        requests::Refusal::RateLimited => format!("{target}'s probe is rate limited"),
        requests::Refusal::Stale => format!("the request for {target} was too old"),
        requests::Refusal::Unreadable => format!("the request for {target} could not be read"),
        requests::Refusal::NotBackingOff => format!("{target} is not Backing off"),
        requests::Refusal::NoSuchChild => {
            format!("no running Child is {target}: it has ended or never ran")
        }
        requests::Refusal::Paused => format!("{target} is Paused"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stale_or_unreadable_request_is_refused_in_words() {
        assert_eq!(
            refusal_in_words("alpha", requests::Refusal::Stale),
            "the request for alpha was too old"
        );
        assert_eq!(
            refusal_in_words("alpha", requests::Refusal::Unreadable),
            "the request for alpha could not be read"
        );
    }

    fn katabatic(json: serde_json::Value) -> status_reader::Katabatic {
        serde_json::from_value(json).unwrap()
    }

    /// Waits on a State root whose status file holds `text` (none when `None`), moved at the epoch.
    fn wait_on(label: &str, text: Option<&str>) -> Result<(), String> {
        let root =
            std::env::temp_dir().join(format!("katabatic-apply-{label}-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        if let Some(text) = text {
            std::fs::write(root.join(katabatic::status::FILE), text).unwrap();
        }
        let waited = wait_for_replacement(
            &root,
            Path::new("/builds/new"),
            SystemTime::UNIX_EPOCH,
            Duration::ZERO,
        );
        std::fs::remove_dir_all(&root).unwrap();
        waited
    }

    fn status_text(running: &str, replacement: serde_json::Value) -> String {
        serde_json::json!({
            "schema": 1,
            "pool": {},
            "katabatic": {
                "build": running,
                "applied": {"build": "/builds/new", "at": "2026-01-01T00:00:10Z"},
                "replacement": replacement,
            },
        })
        .to_string()
    }

    #[test]
    fn a_status_naming_the_build_running_confirms_the_replacement() {
        let text = status_text("/builds/new", serde_json::Value::Null);
        assert_eq!(wait_on("confirmed", Some(&text)), Ok(()));
    }

    #[test]
    fn a_failed_replacement_is_reported_with_its_reason() {
        let failed = serde_json::json!({"state": "failed", "why": "no room"});
        let text = status_text("/builds/old", failed);
        assert_eq!(
            wait_on("failed", Some(&text)),
            Err(
                "the replacement failed (no room); the Applied link has moved and /builds/new \
                 stays the Applied build"
                    .to_string()
            )
        );
    }

    #[test]
    fn a_status_that_is_missing_or_not_json_is_only_not_there_yet() {
        let not_yet = "the Applied link has moved and /builds/new stays the Applied build, but \
                       the replacement is not yet confirmed after 0 seconds";
        for (label, text) in [("missing", None), ("garbled", Some("{"))] {
            assert_eq!(wait_on(label, text), Err(not_yet.to_string()), "{label}");
        }
    }

    #[test]
    fn a_status_the_reader_would_not_decode_still_confirms_or_fails_the_replacement() {
        let confirmed = status_text("/builds/new", serde_json::Value::Null);
        let failed = serde_json::json!({"state": "failed", "why": "no room"});
        let failed_text = status_text("/builds/old", failed);
        let failure = "the replacement failed (no room); the Applied link has moved and \
                       /builds/new stays the Applied build";
        let no_pool = |text: &str| {
            let mut document: serde_json::Value = serde_json::from_str(text).unwrap();
            document.as_object_mut().unwrap().remove("pool");
            document.to_string()
        };
        let schema_2 = |text: &str| text.replace("\"schema\":1", "\"schema\":2");
        let schema_absent = |text: &str| text.replace("\"schema\":1,", "");
        for (label, text, expected) in [
            ("schema-2", schema_2(&confirmed), Ok(())),
            ("schema-absent", schema_absent(&confirmed), Ok(())),
            ("no-pool", no_pool(&confirmed), Ok(())),
            ("failed-schema-2", schema_2(&failed_text), Err(failure)),
            ("failed-no-pool", no_pool(&failed_text), Err(failure)),
        ] {
            assert_eq!(
                wait_on(label, Some(&text)),
                expected.map_err(str::to_string),
                "{label}"
            );
        }
    }

    #[test]
    fn a_move_is_only_about_the_build_applied_since_it_was_made() {
        let build = Path::new("/builds/new");
        let moved_since = events::parse_rfc3339("2026-01-01T00:00:10Z").unwrap();
        let applied = |build: &str, at: &str| {
            katabatic(serde_json::json!({"applied": {"build": build, "at": at}}))
        };
        assert!(about_this_move(
            &applied("/builds/new", "2026-01-01T00:00:10Z"),
            build,
            moved_since
        ));
        assert!(!about_this_move(
            &applied("/builds/new", "2026-01-01T00:00:09Z"),
            build,
            moved_since
        ));
        assert!(!about_this_move(
            &applied("/builds/old", "2026-01-01T00:00:20Z"),
            build,
            moved_since
        ));
        assert!(!about_this_move(
            &katabatic(serde_json::json!({})),
            build,
            moved_since
        ));
    }
}
