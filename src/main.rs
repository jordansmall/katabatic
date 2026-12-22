use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::SystemTime;

use katabatic::{description, lock, program, state_root, status_command};

const USAGE: &str = "usage: katabatic --description <path>\n       \
                     katabatic --description <path> run [--state-root <dir>]\n       \
                     katabatic status [--json] --state-root <dir>";

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let (path, setting) = match args.as_slice() {
        [command, rest @ ..] if command == "status" => match status_flags(rest) {
            Some((root, json)) => return status(Path::new(root), json),
            None => {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        },
        // Only reads the description: never touches the State root or what is Applied.
        [flag, path] if flag == "--description" => return read_only(Path::new(path)),
        [flag, path, command, rest @ ..] if flag == "--description" && command == "run" => {
            match rest {
                [] => (PathBuf::from(path), None),
                [root_flag, root] if root_flag == "--state-root" => {
                    (PathBuf::from(path), Some(PathBuf::from(root)))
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
    match run(&path, setting.as_deref()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("katabatic: {message}");
            ExitCode::from(1)
        }
    }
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

/// Runs the build whose description is at `path` against the State root, once a build is Applied
/// there. Nothing is locked or started before that is known.
fn run(path: &Path, setting: Option<&Path>) -> Result<(), String> {
    let root = state_root::from_env(setting).map_err(|e| e.to_string())?;
    // A first run needs no preparation, so the root is made before looking for what is Applied.
    std::fs::create_dir_all(&root)
        .map_err(|e| format!("cannot create the State root {}: {e}", root.display()))?;
    let applied = state_root::applied(&root)
        .map_err(|e| format!("cannot read what is Applied at {}: {e}", root.display()))?;
    if applied.is_none() {
        return Err(format!(
            "nothing is Applied at {}: a build must be Applied first",
            root.display()
        ));
    }
    let description = description::read(path).map_err(|e| e.to_string())?;
    program::run(&description, root).map_err(|e| e.to_string())
}

/// Reports the status file; never takes the State root lock, only looks at who holds it.
fn status(state_root: &Path, json: bool) -> ExitCode {
    let report = status_command::read(state_root).and_then(|document| {
        let holder = lock::holder(state_root).map_err(status_command::Error::Probe)?;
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
