//! Runs the app behind the real HTTP server on `127.0.0.1:0` and talks to it over TCP. The email
//! notice goes to a fake PostShiba, also on loopback.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::{get, post_form, post_json, send, TempDir};
use rust_forms::http::{self, Stopper};
use rust_forms::notify::HttpNotifier;
use rust_forms::{App, Settings};

struct Server {
    addr: SocketAddr,
    stopper: Stopper,
    done: Option<thread::JoinHandle<()>>,
    data: TempDir,
    log: Arc<Mutex<String>>,
}

impl Server {
    fn start(settings: Settings, notify_url: &str) -> Self {
        let data = TempDir::new("server");
        let settings = Settings {
            data_path: data.file("subs.jsonl"),
            ..settings
        };
        let log = Arc::new(Mutex::new(String::new()));
        let sink = Arc::clone(&log);
        let max_body = settings.max_body;
        let at = UNIX_EPOCH + Duration::from_secs(1_798_309_915);
        let app = App::new(settings)
            .with_clock(move || at)
            .with_notifier(HttpNotifier::new(notify_url))
            .with_log(move |line| sink.lock().unwrap().push_str(&format!("{line}\n")));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let stopper = http::stopper(&listener).unwrap();
        let s = stopper.clone();
        let done =
            thread::spawn(move || http::serve(listener, Arc::new(app), max_body, s).unwrap());
        Server {
            addr,
            stopper,
            done: Some(done),
            data,
            log,
        }
    }

    fn stored(&self) -> Option<String> {
        std::fs::read_to_string(self.data.file("subs.jsonl")).ok()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stopper.stop();
        if let Some(done) = self.done.take() {
            let _ = done.join();
        }
    }
}

fn owner() -> Settings {
    Settings {
        token: "owner-token".into(),
        max_body: 256,
        ..Settings::default()
    }
}

/// A notify URL nothing listens on; tests that leave email off never use it.
const NO_NOTIFY: &str = "http://127.0.0.1:9/never";

#[test]
fn a_form_and_a_json_post_are_stored_listed_and_exported_over_http() {
    let server = Server::start(owner(), NO_NOTIFY);
    let res = send(
        server.addr,
        &post_form("email=ada%40example.com&message=hello"),
    );
    assert_eq!(res.status, 201);
    assert_eq!(res.header("Content-Type"), Some("application/json"));
    assert_eq!(res.header("X-Content-Type-Options"), Some("nosniff"));
    assert_eq!(
        res.body,
        r#"{"ok":true,"received_at":"2026-12-26T18:31:55Z"}"#
    );
    let res = send(
        server.addr,
        &post_json(r#"{"email":"bob@example.com","plan":"pro"}"#),
    );
    assert_eq!(res.status, 201);

    let list = send(
        server.addr,
        &get("/submissions?page=1", Some("owner-token")),
    );
    assert_eq!(list.status, 200);
    assert_eq!(
        list.body,
        concat!(
            r#"[{"received_at":"2026-12-26T18:31:55Z","kind":"form","fields":{"email":"ada@example.com","message":"hello"}},"#,
            r#"{"received_at":"2026-12-26T18:31:55Z","kind":"json","fields":{"email":"bob@example.com","plan":"pro"}}]"#
        )
    );
    assert_eq!(
        list.header("Content-Length"),
        Some(list.body.len().to_string().as_str())
    );

    let csv = send(server.addr, &get("/submissions.csv", Some("owner-token")));
    assert_eq!(csv.status, 200);
    assert_eq!(
        csv.header("Content-Disposition"),
        Some("attachment; filename=\"submissions.csv\"")
    );
    assert_eq!(
        csv.body,
        concat!(
            "\"received_at\",\"kind\",\"email\",\"message\",\"plan\"\r\n",
            "\"2026-12-26T18:31:55Z\",\"form\",\"ada@example.com\",\"hello\",\"\"\r\n",
            "\"2026-12-26T18:31:55Z\",\"json\",\"bob@example.com\",\"\",\"pro\"\r\n",
        )
    );
    let json = send(server.addr, &get("/submissions.json", Some("owner-token")));
    assert_eq!(json.body, list.body);

    assert_eq!(send(server.addr, &get("/submissions", None)).status, 401);
    assert_eq!(
        send(server.addr, &get("/submissions", Some("nope"))).status,
        401
    );
}

#[test]
fn health_check_head_and_unknown_routes() {
    let server = Server::start(owner(), NO_NOTIFY);
    let health = send(server.addr, &get("/", None));
    assert_eq!(health.status, 200);
    assert_eq!(health.body, "rust-forms ok\n");
    let head = send(server.addr, b"HEAD / HTTP/1.1\r\nHost: x\r\n\r\n");
    assert_eq!(head.status, 200);
    assert_eq!(head.header("Content-Length"), Some("14"));
    assert_eq!(head.body, "");
    assert_eq!(send(server.addr, &get("/missing", None)).status, 404);
    assert_eq!(send(server.addr, &get("/submit", None)).status, 405);
    assert_eq!(send(server.addr, b"nonsense\r\n\r\n").status, 400);
}

#[test]
fn the_server_refuses_a_body_over_its_limit_before_the_app_sees_it() {
    let server = Server::start(owner(), NO_NOTIFY);
    // The length alone is enough: the answer comes without the body being sent.
    let raw = b"POST /submit HTTP/1.1\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: 300\r\n\r\n";
    let res = send(server.addr, raw);
    assert_eq!(res.status, 413);
    assert_eq!(
        res.body,
        r#"{"ok":false,"error":"body is larger than 256 bytes"}"#
    );
    // A body sent anyway is drained, so the client still reads the answer.
    let big = post_form(&format!("a={}", "x".repeat(400)));
    assert_eq!(send(server.addr, &big).status, 413);
    let chunked = format!(
        "POST /submit HTTP/1.1\r\nContent-Type: application/x-www-form-urlencoded\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\na={}\r\n0\r\n\r\n",
        300,
        "x".repeat(298)
    );
    assert_eq!(send(server.addr, chunked.as_bytes()).status, 413);
    assert_eq!(server.stored(), None);
    let at_limit = post_form(&format!("a={}", "x".repeat(254)));
    assert_eq!(send(server.addr, &at_limit).status, 201);
}

#[test]
fn a_chunked_body_and_expect_continue_are_accepted() {
    let server = Server::start(owner(), NO_NOTIFY);
    let chunked = b"POST /submit HTTP/1.1\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n5\r\n{\"a\":\r\n2\r\n1}\r\n0\r\n\r\n";
    assert_eq!(send(server.addr, chunked).status, 201);

    // Like curl with a large body: send the head, wait for `100 Continue`, then send the body.
    let mut stream = std::net::TcpStream::connect(server.addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .write_all(b"POST /submit HTTP/1.1\r\nContent-Type: application/x-www-form-urlencoded\r\nExpect: 100-continue\r\nContent-Length: 3\r\n\r\n")
        .unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert_eq!(line, "HTTP/1.1 100 Continue\r\n");
    stream.write_all(b"b=2").unwrap();
    let mut rest = String::new();
    reader.read_to_string(&mut rest).unwrap();
    assert!(rest.contains("HTTP/1.1 201 Created"), "{rest}");

    let stored = server.stored().unwrap();
    assert!(stored.contains(r#""kind":"json","fields":{"a":1}"#));
    assert!(stored.contains(r#""kind":"form","fields":{"b":"2"}"#));
}

#[test]
fn a_redirect_and_a_honeypot_over_http() {
    let server = Server::start(
        Settings {
            redirect_url: "https://example.com/thanks".into(),
            ..owner()
        },
        NO_NOTIFY,
    );
    let res = send(server.addr, &post_form("email=ada%40example.com"));
    assert_eq!(res.status, 303);
    assert_eq!(res.header("Location"), Some("https://example.com/thanks"));
    let bot = send(
        server.addr,
        &post_form("email=bot%40spam.co&_honeypot=http%3A%2F%2Fspam"),
    );
    assert_eq!(bot.status, 303);
    assert_eq!(server.stored().unwrap().lines().count(), 1);
}

/// One request the fake PostShiba received.
struct Seen {
    head: String,
    body: String,
}

/// A fake PostShiba on loopback that answers `status` to each `POST` and reports what it got.
fn fake_postshiba(status: u16) -> (String, mpsc::Receiver<Seen>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/api/v1/emails", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut head = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = n.trim().parse().unwrap();
                }
                head.push_str(&line);
                if line == "\r\n" {
                    break;
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let answer = r#"{"queued":true}"#;
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                answer.len()
            );
            let _ = tx.send(Seen {
                head,
                body: String::from_utf8(body).unwrap(),
            });
        }
    });
    (url, rx)
}

fn email() -> Settings {
    Settings {
        postshiba_key: "ps-test-key".into(),
        notify_to: "owner@example.com".into(),
        ..owner()
    }
}

#[test]
fn a_stored_submission_emails_a_notice_through_postshiba() {
    let (url, seen) = fake_postshiba(201);
    let server = Server::start(email(), &url);
    assert_eq!(
        send(
            server.addr,
            &post_form("email=ada%40example.com&_honeypot=")
        )
        .status,
        201
    );
    let got = seen.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(
        got.head.starts_with("POST /api/v1/emails HTTP/1.1\r\n"),
        "{}",
        got.head
    );
    let head = got.head.to_ascii_lowercase();
    assert!(
        head.contains("authorization: bearer ps-test-key\r\n"),
        "{head}"
    );
    assert!(
        head.contains("content-type: application/json\r\n"),
        "{head}"
    );
    assert_eq!(
        got.body,
        r#"{"to":"owner@example.com","subject":"New form submission","text":"A new form submission arrived at 2026-12-26T18:31:55Z.\n\nemail: ada@example.com\n"}"#
    );
    assert_eq!(*server.log.lock().unwrap(), "");

    // A trapped submission sends nothing.
    assert_eq!(send(server.addr, &post_form("a=1&_honeypot=x")).status, 201);
    assert!(seen.recv_timeout(Duration::from_millis(300)).is_err());
}

#[test]
fn a_failed_notice_is_logged_without_the_key_and_the_submission_is_kept() {
    let (url, seen) = fake_postshiba(401);
    let server = Server::start(email(), &url);
    let res = send(server.addr, &post_form("a=1"));
    assert_eq!(res.status, 201);
    seen.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(
        *server.log.lock().unwrap(),
        "rust-forms: email notice not sent: PostShiba answered 401\n"
    );

    // Nothing listening: the transport error is logged instead.
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_url = format!("http://{}/api/v1/emails", closed.local_addr().unwrap());
    drop(closed);
    let server = Server::start(email(), &dead_url);
    assert_eq!(send(server.addr, &post_form("b=2")).status, 201);
    let logged = server.log.lock().unwrap().clone();
    assert!(
        logged.starts_with("rust-forms: email notice not sent: "),
        "{logged}"
    );
    assert!(!logged.contains("ps-test-key") && !logged.contains("b=2"));
    assert!(server.stored().unwrap().contains(r#""fields":{"b":"2"}"#));
}

#[test]
fn concurrent_submissions_are_each_stored_on_their_own_line() {
    let server = Server::start(owner(), NO_NOTIFY);
    let addr = server.addr;
    let workers: Vec<_> = (0..8)
        .map(|w| {
            thread::spawn(move || {
                for i in 0..10 {
                    let body = format!("w={w}&i={i}&pad={}", "y".repeat(100));
                    assert_eq!(send(addr, &post_form(&body)).status, 201);
                }
            })
        })
        .collect();
    for w in workers {
        w.join().unwrap();
    }
    let stored = server.stored().unwrap();
    assert_eq!(stored.lines().count(), 80);
    assert!(stored.lines().all(|l| rust_forms::json::parse(l).is_some()));
}

#[test]
fn stopping_the_server_returns_from_serve() {
    let server = Server::start(owner(), NO_NOTIFY);
    assert_eq!(send(server.addr, &get("/", None)).status, 200);
    let started = SystemTime::now();
    drop(server);
    assert!(started.elapsed().unwrap() < Duration::from_secs(5));
}
