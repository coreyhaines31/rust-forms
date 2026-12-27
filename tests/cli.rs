//! Runs the built `rust-forms` binary on a loopback port and checks its exit codes, its startup
//! line, and that it stops cleanly on SIGTERM and SIGINT.

mod common;

use std::io::{BufRead, BufReader};
use std::net::{SocketAddr, TcpListener};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::{get, post_form, send, TempDir};

const VARS: [&str; 9] = [
    "FORMS_TOKEN",
    "FORMS_DATA",
    "FORMS_REDIRECT_URL",
    "FORMS_MAX_BODY",
    "FORMS_PORT",
    "FORMS_HOST",
    "FORMS_POSTSHIBA_KEY",
    "FORMS_NOTIFY_TO",
    "FORMS_NOTIFY_FROM",
];

/// The binary in `dir`, with only the given `FORMS_*` variables set.
fn command(dir: &TempDir, env: &[(&str, &str)]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rust-forms"));
    cmd.current_dir(dir.path());
    for name in VARS {
        cmd.env_remove(name);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd
}

/// A loopback port that was free a moment ago.
fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// Starts the binary and waits for its `listening on` line, which it returns.
fn start(cmd: &mut Command) -> (Child, String) {
    let mut child = cmd.stderr(Stdio::piped()).spawn().unwrap();
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    stderr.read_line(&mut line).unwrap();
    (child, line)
}

fn signal(child: &Child, name: &str) {
    let status = Command::new("kill")
        .args([&format!("-{name}"), &child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
}

fn wait(child: &mut Child) -> i32 {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code().expect("exited, not killed by a signal");
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("rust-forms did not stop");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_bad_setting_exits_2_and_names_it() {
    let dir = TempDir::new("cli");
    for (name, value, want) in [
        (
            "FORMS_PORT",
            "0",
            "rust-forms: FORMS_PORT must be 1 to 65535\n",
        ),
        (
            "FORMS_REDIRECT_URL",
            "javascript:alert(1)",
            "rust-forms: FORMS_REDIRECT_URL must start with https://, http:// or /\n",
        ),
        (
            "FORMS_POSTSHIBA_KEY",
            "k",
            "rust-forms: FORMS_NOTIFY_TO must be set too, to send the email notice\n",
        ),
        (
            "FORMS_HOST",
            "::",
            "rust-forms: FORMS_HOST must be 127.0.0.1 or 0.0.0.0\n",
        ),
    ] {
        let out = command(&dir, &[(name, value)]).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{name}={value}");
        assert_eq!(String::from_utf8_lossy(&out.stderr), want);
    }
}

#[test]
fn a_port_in_use_exits_1() {
    let dir = TempDir::new("cli");
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port().to_string();
    let out = command(&dir, &[("FORMS_PORT", &port)]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        format!("rust-forms: could not serve on 127.0.0.1:{port}\n")
    );
}

#[test]
fn it_serves_on_loopback_and_stops_cleanly_on_sigterm() {
    let dir = TempDir::new("cli");
    let port = free_port();
    let data = dir.file("s.jsonl");
    let (mut child, line) = start(&mut command(
        &dir,
        &[
            ("FORMS_PORT", &port.to_string()),
            ("FORMS_TOKEN", "t0k"),
            ("FORMS_DATA", &data),
        ],
    ));
    assert_eq!(
        line,
        format!(
            "rust-forms: listening on http://127.0.0.1:{port} (data: {data}, listing: on, email: off)\n"
        )
    );
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    assert_eq!(
        send(addr, &post_form("email=ada%40example.com")).status,
        201
    );
    let list = send(addr, &get("/submissions", Some("t0k")));
    assert!(list
        .body
        .contains(r#""fields":{"email":"ada@example.com"}"#));
    assert!(std::fs::read_to_string(&data).unwrap().ends_with("}\n"));

    signal(&child, "TERM");
    assert_eq!(wait(&mut child), 0);
}

#[test]
fn it_writes_to_submissions_jsonl_by_default_and_stops_on_sigint() {
    let dir = TempDir::new("cli");
    let port = free_port();
    let (mut child, line) = start(&mut command(&dir, &[("FORMS_PORT", &port.to_string())]));
    assert!(
        line.contains("(data: submissions.jsonl, listing: off, email: off)"),
        "{line}"
    );
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    assert_eq!(send(addr, &post_form("a=1")).status, 201);
    assert_eq!(send(addr, &get("/submissions", Some("x"))).status, 403);
    assert!(dir.path().join("submissions.jsonl").exists());

    signal(&child, "INT");
    assert_eq!(wait(&mut child), 0);
}
