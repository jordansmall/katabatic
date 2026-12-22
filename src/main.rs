use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::SystemTime;

use katabatic::{description, lock, program, status_command};

const USAGE: &str = "usage: katabatic --description <path> [--state-root <dir>]\n       \
                     katabatic status [--json] --state-root <dir>";

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    // Without a State root the program only reads its description.
    let (path, state_root) = match args.as_slice() {
        [command, rest @ ..] if command == "status" => match status_flags(rest) {
            Some((root, json)) => return status(Path::new(root), json),
            None => {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        },
        [flag, path] if flag == "--description" => (PathBuf::from(path), None),
        [flag, path, root_flag, root] if flag == "--description" && root_flag == "--state-root" => {
            (PathBuf::from(path), Some(PathBuf::from(root)))
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match description::read(&path) {
        Ok(description) => {
            let Some(state_root) = state_root else {
                return ExitCode::SUCCESS;
            };
            match program::run(&description, state_root) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("katabatic: {e}");
                    ExitCode::from(1)
                }
            }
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
