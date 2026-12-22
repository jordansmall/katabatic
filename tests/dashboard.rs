//! The Dashboard as an outside reader sees it: a spawned program, its stdout and stderr, and
//! the HTTP it speaks. Nothing here reaches into the crate.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, ChildStderr, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn scratch(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "katabatic-dashboard-{label}-{}-{}-{nanos}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

struct Dashboard {
    child: Child,
    stdout: BufReader<ChildStdout>,
    stderr: Option<ChildStderr>,
    serving: String,
}

impl Dashboard {
    fn start(state_root: &PathBuf, listen: &[&str]) -> Dashboard {
        let mut child = Command::new(env!("CARGO_BIN_EXE_katabatic-dashboard"))
            .arg("--state-root")
            .arg(state_root)
            .args(listen)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let stderr = child.stderr.take();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        let serving = line
            .trim_end()
            .strip_prefix("katabatic-dashboard: serving ")
            .unwrap_or_else(|| panic!("no serving line, got {line:?}"))
            .to_string();
        Dashboard {
            child,
            stdout,
            stderr,
            serving,
        }
    }

    fn request(&self, raw: &str) -> String {
        let mut stream = TcpStream::connect(&self.serving).unwrap();
        stream.write_all(raw.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }

    fn get(&self, path: &str) -> String {
        self.request(&format!(
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
        ))
    }
}

impl Drop for Dashboard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = &self.stdout;
        let _ = &self.stderr;
    }
}

#[test]
fn root_answers_with_html_over_loopback() {
    let root = scratch("root");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.get("/");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("text/html"), "{response}");
    assert!(response.contains("<title>Katabatic"), "{response}");
}

#[test]
fn without_a_listen_address_it_binds_loopback_8098() {
    let root = scratch("default");
    let mut child = Command::new(env!("CARGO_BIN_EXE_katabatic-dashboard"))
        .arg("--state-root")
        .arg(&root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let _ = child.kill();
    let _ = child.wait();
    // 8098 may already be held by a running Dashboard or a parallel run; a refusal naming the
    // address still shows which one was chosen.
    if line.is_empty() {
        let mut stderr = String::new();
        child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        assert!(
            stderr.contains("cannot listen on 127.0.0.1:8098"),
            "{stderr:?}"
        );
    } else {
        assert_eq!(line, "katabatic-dashboard: serving 127.0.0.1:8098\n");
    }
}

fn stderr_of(dashboard: &mut Dashboard) -> String {
    // The warning precedes the serving line, so it is in the pipe once start returns; killing
    // the child lets the read reach end of file.
    let _ = dashboard.child.kill();
    let _ = dashboard.child.wait();
    let mut text = String::new();
    dashboard
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    text
}

#[test]
fn a_non_loopback_address_warns_that_logs_are_unauthenticated() {
    let root = scratch("warn");
    let mut dashboard = Dashboard::start(&root, &["--listen", "0.0.0.0:0"]);
    let stderr = stderr_of(&mut dashboard);
    assert!(stderr.contains("unauthenticated"), "{stderr:?}");
    assert!(stderr.contains("every Project's logs"), "{stderr:?}");
}

#[test]
fn a_non_loopback_ipv6_address_warns() {
    let root = scratch("warn6");
    let mut dashboard = Dashboard::start(&root, &["--listen", "[::]:0"]);
    let stderr = stderr_of(&mut dashboard);
    assert!(stderr.contains("unauthenticated"), "{stderr:?}");
}

#[test]
fn a_loopback_address_does_not_warn() {
    for listen in ["127.0.0.1:0", "[::1]:0"] {
        let root = scratch("quiet");
        let mut dashboard = Dashboard::start(&root, &["--listen", listen]);
        let stderr = stderr_of(&mut dashboard);
        assert_eq!(stderr, "", "{listen}");
    }
}

#[test]
fn a_malformed_listen_address_is_refused_naming_the_setting() {
    let root = scratch("malformed");
    let output = Command::new(env!("CARGO_BIN_EXE_katabatic-dashboard"))
        .arg("--state-root")
        .arg(&root)
        .args(["--listen", "nonsense"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("dashboard.listenAddress"), "{stderr}");
    assert!(stderr.contains("nonsense"), "{stderr}");
    assert!(output.stdout.is_empty());
}

#[test]
fn missing_or_unknown_arguments_print_usage_and_exit_2() {
    for args in [
        vec![],
        vec!["--listen", "127.0.0.1:0"],
        vec!["--state-root"],
        vec!["--state-root", "/nonexistent", "--bogus"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_katabatic-dashboard"))
            .args(&args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("usage: katabatic-dashboard"), "{stderr}");
        assert!(output.stdout.is_empty(), "{args:?}");
    }
}

#[test]
fn unknown_methods_and_paths_are_refused() {
    let root = scratch("refused");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let post = dashboard.request("POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\n\r\n");
    assert!(post.starts_with("HTTP/1.1 405"), "{post}");
    let unknown = dashboard.get("/nowhere");
    assert!(unknown.starts_with("HTTP/1.1 404"), "{unknown}");
}

#[test]
fn head_answers_with_headers_and_no_body() {
    let root = scratch("head");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.request("HEAD / HTTP/1.1\r\nHost: x\r\n\r\n");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.ends_with("\r\n\r\n"), "{response}");
}

fn tree(dir: &std::path::Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    fn walk(
        dir: &std::path::Path,
        base: &std::path::Path,
        out: &mut std::collections::BTreeMap<String, Vec<u8>>,
    ) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(base).unwrap().display().to_string();
            if path.is_dir() {
                out.insert(format!("{name}/"), Vec::new());
                walk(&path, base, out);
            } else {
                out.insert(name, fs::read(&path).unwrap());
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

#[test]
fn serving_writes_nothing_under_the_state_root() {
    let root = scratch("readonly");
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/status/status.json"
        ),
        root.join("status.json"),
    )
    .unwrap();
    let before = tree(&root);
    assert!(before.contains_key("status.json"));
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    for path in ["/", "/projects", "/events", "/nowhere"] {
        dashboard.get(path);
    }
    dashboard.request("POST / HTTP/1.1\r\nHost: x\r\n\r\n");
    assert_eq!(tree(&root), before);
}

#[test]
fn it_serves_with_no_status_file_at_all() {
    let root = scratch("empty");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    assert!(dashboard.get("/").starts_with("HTTP/1.1 200"));
    assert!(tree(&root).is_empty());
}
