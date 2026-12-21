use std::path::PathBuf;
use std::process::ExitCode;

use katabatic::description;

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let path = match (args.next(), args.next(), args.next()) {
        (Some(flag), Some(path), None) if flag == "--description" => PathBuf::from(path),
        _ => {
            eprintln!("usage: katabatic --description <path>");
            return ExitCode::from(2);
        }
    };
    match description::read(&path) {
        Ok(_) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("katabatic: {e}");
            ExitCode::from(1)
        }
    }
}
