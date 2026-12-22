//! The Dashboard: a read-only web view over a State root's status file and Events files. A
//! separate program from Katabatic, so the unattended loop never holds a network listener.

mod events;
mod http;
mod logs;
mod pages;
mod status;

use std::io::Write;
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str =
    "usage: katabatic-dashboard [--description <path>] --state-root <dir> [--listen <ip:port>]";

struct Flags {
    description: Option<PathBuf>,
    state_root: PathBuf,
    listen: Option<String>,
}

fn flags(mut args: impl Iterator<Item = String>) -> Option<Flags> {
    let mut state_root = None;
    let mut description = None;
    let mut listen = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--state-root" => state_root = Some(PathBuf::from(args.next()?)),
            "--description" => description = Some(PathBuf::from(args.next()?)),
            "--listen" => listen = Some(args.next()?),
            _ => return None,
        }
    }
    Some(Flags {
        description,
        state_root: state_root?,
        listen,
    })
}

fn main() -> ExitCode {
    let Some(Flags {
        description,
        state_root,
        listen,
    }) = flags(std::env::args().skip(1))
    else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    // Read even when `--listen` makes its address moot, so a wrong `--description` is never
    // silently ignored.
    let described = match description.as_deref().map(katabatic::description::read) {
        Some(Ok(description)) => Some(description.dashboard_listen_address),
        Some(Err(error)) => {
            eprintln!("katabatic-dashboard: {error}");
            return ExitCode::from(1);
        }
        None => None,
    };
    let listen = listen
        .or(described)
        .unwrap_or_else(|| String::from("127.0.0.1:8098"));
    let Ok(address) = listen.parse::<SocketAddr>() else {
        eprintln!(
            "katabatic-dashboard: --listen (dashboard.listenAddress) is not an address: {listen}"
        );
        return ExitCode::from(1);
    };
    let listener = match TcpListener::bind(address) {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("katabatic-dashboard: cannot listen on {address}: {error}");
            return ExitCode::from(1);
        }
    };
    let bound = listener.local_addr().unwrap();
    if !bound.ip().is_loopback() {
        eprintln!("katabatic-dashboard: serving every Project's logs unauthenticated on {bound}");
    }
    // `println!` would panic on a closed stdout; serving does not need anyone to read this.
    let mut stdout = std::io::stdout();
    let _ = writeln!(stdout, "katabatic-dashboard: serving {bound}").and_then(|()| stdout.flush());
    http::serve(listener, state_root.into());
    ExitCode::SUCCESS
}
