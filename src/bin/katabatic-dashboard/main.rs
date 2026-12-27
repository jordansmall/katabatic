//! The Dashboard: a web view over a State root's status file and Events database, which can ask
//! Katabatic to abort a Child when actions are on. A separate program from Katabatic, so the
//! unattended loop never holds a network listener.

mod actions;
mod events;
mod follow;
mod history;
mod http;
mod ledger;
mod logs;
mod pages;
// PROTOTYPE: a throwaway terminal Dashboard; see the module. Debug builds only.
#[cfg(debug_assertions)]
mod prototype_tui;
mod query;
mod read_model;
mod readable;
mod settings;
mod status;
mod usage;

use std::io::Write;
use std::net::{SocketAddr, TcpListener};
use std::os::unix::io::RawFd;
use std::path::PathBuf;
use std::process::ExitCode;

use query::Look;

const USAGE: &str = "usage: katabatic-dashboard [--description <path>] --state-root <dir> \
                     [--listen <ip:port>] [--listener <fd>]";

struct Flags {
    description: Option<PathBuf>,
    state_root: PathBuf,
    listen: Option<String>,
    /// A listening socket a previous build left open; set only by that build's `exec`.
    listener: Option<RawFd>,
}

fn flags(mut args: impl Iterator<Item = String>) -> Option<Flags> {
    let mut state_root = None;
    let mut description = None;
    let mut listen = None;
    let mut listener = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--state-root" => state_root = Some(PathBuf::from(args.next()?)),
            "--description" => description = Some(PathBuf::from(args.next()?)),
            "--listen" => listen = Some(args.next()?),
            "--listener" => listener = Some(args.next()?.parse().ok()?),
            _ => return None,
        }
    }
    Some(Flags {
        description,
        state_root: state_root?,
        listen,
        listener,
    })
}

fn main() -> ExitCode {
    #[cfg(debug_assertions)]
    if std::env::args().nth(1).as_deref() == Some("--prototype-tui") {
        return prototype_tui::main(std::env::args().skip(2));
    }
    let Some(Flags {
        description: description_path,
        state_root,
        listen,
        listener: inherited,
    }) = flags(std::env::args().skip(1))
    else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    // Read even when `--listen` makes its address moot, so a wrong `--description` is never
    // silently ignored.
    let description = match description_path
        .as_deref()
        .map(katabatic::description::read)
    {
        Some(Ok(description)) => Some(description),
        Some(Err(error)) => {
            eprintln!("katabatic-dashboard: {error}");
            return ExitCode::from(1);
        }
        None => None,
    };
    // Read once, like the listen address: serving reads only status, Events and logs.
    let default_look = match description
        .as_ref()
        .and_then(|description| description.dashboard_look.as_deref())
    {
        None => Look::Ledger,
        Some(value) => match Look::from_value(value) {
            Some(look) => look,
            None => {
                eprintln!("katabatic-dashboard: dashboard.look is not a look: {value}");
                return ExitCode::from(1);
            }
        },
    };
    let explicit = listen.clone();
    let listen = listen
        .or(description
            .as_ref()
            .map(|description| description.dashboard_listen_address.clone()))
        .unwrap_or_else(|| String::from("127.0.0.1:8098"));
    let Ok(address) = listen.parse::<SocketAddr>() else {
        eprintln!(
            "katabatic-dashboard: --listen (dashboard.listenAddress) is not an address: {listen}"
        );
        return ExitCode::from(1);
    };
    let inherited = match inherited.map(follow::adopt) {
        Some(Ok(listener)) => Some(listener),
        Some(Err(error)) => {
            eprintln!("katabatic-dashboard: cannot use the inherited listener: {error}");
            return ExitCode::from(1);
        }
        None => None,
    };
    // A new build may have changed `dashboard.listenAddress`; the old socket then does not serve.
    // A request for port 0 asks for any port, which the handed-over socket already is on.
    let listener = match inherited.filter(|socket| {
        socket.local_addr().ok().is_some_and(|bound| {
            bound == address || (address.port() == 0 && bound.ip() == address.ip())
        })
    }) {
        Some(listener) => listener,
        None => match TcpListener::bind(address) {
            Ok(listener) => listener,
            Err(error) => {
                eprintln!("katabatic-dashboard: cannot listen on {address}: {error}");
                return ExitCode::from(1);
            }
        },
    };
    let bound = listener.local_addr().unwrap();
    let actions_enabled = description
        .as_ref()
        .is_some_and(|description| description.dashboard_actions_enable);
    let behind_proxy = description
        .as_ref()
        .is_some_and(|description| description.dashboard_actions_behind_authenticating_proxy);
    // Checked on the bound address, which an inherited listener may make differ from the request.
    if actions_enabled && !bound.ip().is_loopback() && !behind_proxy {
        eprintln!(
            "katabatic-dashboard: dashboard.actions.enable is on at {bound}, which is not a \
             loopback address, and dashboard.actions.behindAuthenticatingProxy is false: that \
             would offer unauthenticated write access to anyone who can reach the address; \
             set dashboard.actions.behindAuthenticatingProxy only if an authenticating proxy \
             fronts the Dashboard"
        );
        return ExitCode::from(1);
    }
    if !bound.ip().is_loopback() {
        eprintln!("katabatic-dashboard: serving every Project's logs unauthenticated on {bound}");
    }
    let actions = if actions_enabled {
        match http::Actions::on(behind_proxy) {
            Ok(actions) => actions,
            Err(error) => {
                eprintln!("katabatic-dashboard: {error}");
                return ExitCode::from(1);
            }
        }
    } else {
        http::Actions::off()
    };
    // `println!` would panic on a closed stdout; serving does not need anyone to read this.
    let mut stdout = std::io::stdout();
    let _ = writeln!(stdout, "katabatic-dashboard: serving {bound}").and_then(|()| stdout.flush());
    if let (Some(path), Some(description)) = (description_path, description) {
        let build = path.parent().unwrap_or(&path).to_path_buf();
        follow::watch(
            follow::Follow {
                state_root: state_root.clone(),
                build: build.canonicalize().unwrap_or(build),
                interval: description.host_settings.applied_build_check_interval,
                listen: explicit,
            },
            &listener,
        );
    }
    http::serve(listener, state_root.into(), default_look, actions);
    ExitCode::SUCCESS
}
