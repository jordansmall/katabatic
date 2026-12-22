use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use katabatic::{description, program};

const USAGE: &str = "usage: katabatic --description <path> [--state-root <dir>]";

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    // Without a State root the program only reads its description.
    let (path, state_root) = match args.as_slice() {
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
