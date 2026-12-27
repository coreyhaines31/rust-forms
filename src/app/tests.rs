use super::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

/// A data file in its own temporary directory, removed when dropped.
struct TempData {
    dir: PathBuf,
}

impl TempData {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rust-forms-app-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        TempData { dir }
    }

    fn path(&self) -> String {
        self.dir.join("subs.jsonl").to_string_lossy().into_owned()
    }

    fn exists(&self) -> bool {
        self.dir.join("subs.jsonl").exists()
    }

    fn read(&self) -> String {
        std::fs::read_to_string(self.dir.join("subs.jsonl")).unwrap()
    }
}

impl Drop for TempData {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A stand-in for PostShiba that records what it was sent and answers `answer`.
#[derive(Clone, Default)]
struct Stub {
    sent: Arc<Mutex<Vec<(String, String)>>>,
    answer: Option<String>,
}

impl Stub {
    fn failing(why: &str) -> Self {
        Stub {
            answer: Some(why.to_string()),
            ..Stub::default()
        }
    }

    fn sent(&self) -> Vec<(String, String)> {
        self.sent.lock().unwrap().clone()
    }
}

impl Notifier for Stub {
    fn send(&self, key: &str, body: &str) -> Result<(), String> {
        self.sent
            .lock()
            .unwrap()
            .push((key.to_string(), body.to_string()));
        match &self.answer {
            None => Ok(()),
            Some(why) => Err(why.clone()),
        }
    }
}

struct Harness {
    app: App,
    data: TempData,
    stub: Stub,
    log: Arc<Mutex<String>>,
}

impl Harness {
    fn new(settings: Settings) -> Self {
        Self::with_stub(settings, Stub::default())
    }

    fn with_stub(settings: Settings, stub: Stub) -> Self {
        let data = TempData::new();
        let settings = Settings {
            data_path: data.path(),
            ..settings
        };
        let log = Arc::new(Mutex::new(String::new()));
        let sink = Arc::clone(&log);
        let app = App::new(settings)
            .with_clock(|| UNIX_EPOCH)
            .with_notifier(stub.clone())
            .with_log(move |line| {
                let mut s = sink.lock().unwrap();
                s.push_str(line);
                s.push('\n');
            });
        Harness {
            app,
            data,
            stub,
            log,
        }
    }

    fn call(&self, req: Request) -> Response {
        self.app.handle(&req)
    }

    fn list_with(&self, token: &str) -> Response {
        self.call(get("/submissions").with_header("Authorization", &format!("Bearer {token}")))
    }

    fn logged(&self) -> String {
        self.log.lock().unwrap().clone()
    }
}

fn test_settings() -> Settings {
    Settings {
        token: "owner-token".into(),
        max_body: 256,
        ..Settings::default()
    }
}

fn email_settings() -> Settings {
    Settings {
        token: "owner-token".into(),
        postshiba_key: "ps-test-key".into(),
        notify_to: "owner@example.com".into(),
        ..Settings::default()
    }
}

fn post_form(body: &str) -> Request {
    Request::new("POST", "/submit")
        .with_header("Content-Type", "application/x-www-form-urlencoded")
        .with_body(body)
}

fn post_json(body: &str) -> Request {
    Request::new("POST", "/submit")
        .with_header("Content-Type", "application/json")
        .with_body(body)
}

fn get(path: &str) -> Request {
    Request::new("GET", path)
}

fn bearer(req: Request, token: &str) -> Request {
    req.with_header("Authorization", &format!("Bearer {token}"))
}

const OK_AT_EPOCH: &str = r#"{"ok":true,"received_at":"1970-01-01T00:00:00Z"}"#;

#[test]
fn a_form_post_is_accepted_with_201_and_its_timestamp() {
    let h = Harness::new(test_settings());
    let res = h.call(post_form("email=ada%40example.com&name=Ada+L"));
    assert_eq!(res.status, 201);
    assert_eq!(res.header("content-type"), Some("application/json"));
    assert_eq!(res.body_text(), OK_AT_EPOCH);
}

#[test]
fn form_and_json_submissions_are_stored_one_per_line_with_a_timestamp() {
    let h = Harness::new(test_settings());
    assert_eq!(
        h.call(post_form("email=ada%40example.com&name=Ada+L"))
            .status,
        201
    );
    let json = post_json("{ \"email\": \"bob@example.com\", \"n\": 3 }");
    assert_eq!(h.call(json).status, 201);
    assert_eq!(
        h.data.read(),
        concat!(
            r#"{"received_at":"1970-01-01T00:00:00Z","kind":"form","fields":{"email":"ada@example.com","name":"Ada L"}}"#,
            "\n",
            r#"{"received_at":"1970-01-01T00:00:00Z","kind":"json","fields":{"email":"bob@example.com","n":3}}"#,
            "\n",
        )
    );
}

#[test]
fn the_owner_lists_stored_submissions_as_a_json_array() {
    let h = Harness::new(test_settings());
    assert_eq!(h.list_with("owner-token").body_text(), "[]");
    assert_eq!(h.call(post_form("a=1")).status, 201);
    assert_eq!(h.call(post_form("b=2")).status, 201);
    let res = h.list_with("owner-token");
    assert_eq!(res.status, 200);
    assert_eq!(res.header("Content-Type"), Some("application/json"));
    assert_eq!(
        res.body_text(),
        r#"[{"received_at":"1970-01-01T00:00:00Z","kind":"form","fields":{"a":"1"}},{"received_at":"1970-01-01T00:00:00Z","kind":"form","fields":{"b":"2"}}]"#
    );
}

#[test]
fn listing_refuses_a_missing_or_wrong_token_and_is_off_without_one() {
    let h = Harness::new(test_settings());
    assert_eq!(h.call(get("/submissions")).status, 401);
    let wrong = h.list_with("owner-tokem");
    assert_eq!(wrong.status, 401);
    assert_eq!(wrong.header("WWW-Authenticate"), Some("Bearer"));
    assert_eq!(h.list_with("owner-token-and-more").status, 401);
    let basic = get("/submissions").with_header("Authorization", "Basic owner-token");
    assert_eq!(h.call(basic).status, 401);

    let off = Harness::new(Settings::default());
    assert_eq!(off.call(get("/submissions")).status, 403);
    assert_eq!(off.list_with("anything").status, 403);
    assert_eq!(off.list_with("").status, 403);
}

#[test]
fn the_owner_exports_stored_submissions_as_json_and_csv_downloads() {
    let h = Harness::new(test_settings());
    assert_eq!(
        h.call(post_form("email=ada%40example.com&name=Ada+L"))
            .status,
        201
    );
    assert_eq!(
        h.call(post_json(r#"{"email":"bob@example.com","n":3}"#))
            .status,
        201
    );

    let json = h.call(bearer(get("/submissions.json"), "owner-token"));
    assert_eq!(json.status, 200);
    assert_eq!(json.header("Content-Type"), Some("application/json"));
    assert_eq!(
        json.header("Content-Disposition"),
        Some("attachment; filename=\"submissions.json\"")
    );
    assert_eq!(json.body_text(), h.list_with("owner-token").body_text());

    let csv = h.call(bearer(get("/submissions.csv"), "owner-token"));
    assert_eq!(csv.status, 200);
    assert_eq!(csv.header("Content-Type"), Some("text/csv; charset=utf-8"));
    assert_eq!(
        csv.header("Content-Disposition"),
        Some("attachment; filename=\"submissions.csv\"")
    );
    assert_eq!(csv.header("X-Content-Type-Options"), Some("nosniff"));
    assert_eq!(
        csv.body_text(),
        concat!(
            "\"received_at\",\"kind\",\"email\",\"name\",\"n\"\r\n",
            "\"1970-01-01T00:00:00Z\",\"form\",\"ada@example.com\",\"Ada L\",\"\"\r\n",
            "\"1970-01-01T00:00:00Z\",\"json\",\"bob@example.com\",\"\",\"3\"\r\n",
        )
    );
    assert_eq!(
        h.list_with("owner-token").header("Content-Disposition"),
        None
    );
}

#[test]
fn exports_need_the_listing_token_and_are_off_without_one() {
    let h = Harness::new(test_settings());
    assert_eq!(h.call(post_form("a=1")).status, 201);
    for path in ["/submissions.json", "/submissions.csv"] {
        let missing = h.call(get(path));
        assert_eq!(missing.status, 401);
        assert!(!missing.body_text().contains("received_at"));
        assert_eq!(h.call(bearer(get(path), "owner-tokem")).status, 401);
    }
    let off = Harness::new(Settings::default());
    assert_eq!(off.call(get("/submissions.json")).status, 403);
    assert_eq!(
        off.call(bearer(get("/submissions.csv"), "anything")).status,
        403
    );
}

#[test]
fn bad_requests_are_rejected_and_nothing_is_stored() {
    let h = Harness::new(test_settings());
    let not_json = h.call(post_json("{\"email\": "));
    assert_eq!(not_json.status, 400);
    assert_eq!(
        not_json.body_text(),
        r#"{"ok":false,"error":"body is not valid JSON"}"#
    );
    assert_eq!(h.call(post_json("[\"a\"]")).status, 400);
    assert_eq!(h.call(post_form("")).status, 400);
    let wrong_type = Request::new("POST", "/submit")
        .with_header("Content-Type", "text/html")
        .with_body("<b>x</b>");
    assert_eq!(h.call(wrong_type).status, 415);
    assert_eq!(
        h.call(Request::new("POST", "/submit").with_body("a=1"))
            .status,
        415
    );
    let wrong_method = h.call(get("/submit"));
    assert_eq!(wrong_method.status, 405);
    assert_eq!(wrong_method.header("Allow"), Some("POST"));
    assert_eq!(h.call(Request::new("POST", "/submissions")).status, 405);
    assert_eq!(h.call(get("/nope")).status, 404);
    assert!(!h.data.exists());
}

#[test]
fn an_oversized_body_is_rejected_with_413_and_not_stored() {
    let h = Harness::new(test_settings());
    let at_limit = format!("a={}", "x".repeat(254));
    assert_eq!(h.call(post_form(&at_limit)).status, 201);
    let over = format!("{at_limit}x");
    let res = h.call(post_form(&over));
    assert_eq!(res.status, 413);
    assert_eq!(
        res.body_text(),
        r#"{"ok":false,"error":"body is larger than 256 bytes"}"#
    );
    assert_eq!(
        h.list_with("owner-token")
            .body_text()
            .matches("received_at")
            .count(),
        1
    );
}

#[test]
fn a_form_post_redirects_to_the_thank_you_url_and_a_json_post_does_not() {
    let h = Harness::new(Settings {
        redirect_url: "https://example.com/thanks".into(),
        ..Settings::default()
    });
    let res = h.call(post_form("email=ada%40example.com"));
    assert_eq!(res.status, 303);
    assert_eq!(res.header("Location"), Some("https://example.com/thanks"));
    assert_eq!(h.call(post_json(r#"{"a":1}"#)).status, 201);
    assert_eq!(h.data.read().lines().count(), 2);
}

#[test]
fn a_filled_honeypot_gets_the_normal_success_answer_but_nothing_is_stored() {
    let h = Harness::new(test_settings());
    let res = h.call(post_form("email=bot%40spam.co&_honeypot=http%3A%2F%2Fspam"));
    assert_eq!(res.status, 201);
    assert_eq!(res.body_text(), OK_AT_EPOCH);
    assert_eq!(
        h.call(post_json(r#"{"email":"bot@spam.co","_honeypot":"x"}"#))
            .status,
        201
    );
    assert!(!h.data.exists());
    assert_eq!(
        h.call(post_form("email=ada%40example.com&_honeypot="))
            .status,
        201
    );
    assert_eq!(
        h.list_with("owner-token").body_text(),
        r#"[{"received_at":"1970-01-01T00:00:00Z","kind":"form","fields":{"email":"ada@example.com"}}]"#
    );
}

#[test]
fn a_trapped_form_post_still_redirects_to_the_thank_you_url() {
    let h = Harness::new(Settings {
        redirect_url: "/thanks".into(),
        ..Settings::default()
    });
    let res = h.call(post_form("email=bot%40spam.co&_honeypot=1"));
    assert_eq!(res.status, 303);
    assert_eq!(res.header("Location"), Some("/thanks"));
    assert!(!h.data.exists());
}

#[test]
fn submitted_markup_is_stored_as_an_escaped_json_string_never_as_markup() {
    let h = Harness::new(test_settings());
    let res = h.call(post_form("msg=%3Cscript%3Ealert(%22x%22)%3C%2Fscript%3E"));
    assert_eq!(res.status, 201);
    assert_eq!(res.header("X-Content-Type-Options"), Some("nosniff"));
    let listed = h.list_with("owner-token");
    assert_eq!(listed.header("Content-Type"), Some("application/json"));
    assert!(listed
        .body_text()
        .contains(r#""msg":"<script>alert(\"x\")</script>""#));
}

#[test]
fn every_answer_says_nosniff_and_the_health_check_answers_ok() {
    let h = Harness::new(test_settings());
    let health = h.call(get("/"));
    assert_eq!(health.status, 200);
    assert_eq!(health.body_text(), "rust-forms ok\n");
    for res in [
        health,
        h.call(get("/nope")),
        h.call(get("/submissions")),
        h.call(post_form("")),
    ] {
        assert_eq!(res.header("X-Content-Type-Options"), Some("nosniff"));
    }
}

#[test]
fn a_data_file_that_cannot_be_written_or_read_answers_500() {
    let data = TempData::new();
    // A directory in the data file's place can be neither appended to nor read as text.
    std::fs::create_dir_all(data.path()).unwrap();
    let app = App::new(Settings {
        data_path: data.path(),
        ..test_settings()
    })
    .with_notifier(Stub::default());
    let stored = app.handle(&post_form("a=1"));
    assert_eq!(stored.status, 500);
    assert_eq!(
        stored.body_text(),
        r#"{"ok":false,"error":"could not store the submission"}"#
    );
    assert_eq!(
        app.handle(&bearer(get("/submissions"), "owner-token"))
            .status,
        500
    );
}

#[test]
fn a_stored_submission_sends_one_notice_to_postshiba_with_the_api_key() {
    let h = Harness::new(email_settings());
    assert_eq!(
        h.call(post_form("email=ada%40example.com&_honeypot="))
            .status,
        201
    );
    let sent = h.stub.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "ps-test-key");
    let want = notify::notice_json(
        &email_settings(),
        UNIX_EPOCH,
        Kind::Form,
        r#"{"email":"ada@example.com"}"#,
    );
    assert_eq!(sent[0].1, want);
    assert_eq!(h.logged(), "");
}

#[test]
fn no_notice_is_sent_when_email_is_off_for_a_trapped_submission_or_for_a_refused_one() {
    let off = Harness::new(test_settings());
    assert_eq!(off.call(post_form("email=ada%40example.com")).status, 201);
    assert!(off.stub.sent().is_empty());

    let key_only = Harness::new(Settings {
        postshiba_key: "ps-test-key".into(),
        ..Settings::default()
    });
    assert_eq!(
        key_only.call(post_form("email=ada%40example.com")).status,
        201
    );
    assert!(key_only.stub.sent().is_empty());

    let on = Harness::new(email_settings());
    assert_eq!(
        on.call(post_form("email=bot%40spam.co&_honeypot=x")).status,
        201
    );
    assert_eq!(on.call(post_form("")).status, 400);
    assert!(on.stub.sent().is_empty());
}

#[test]
fn a_failed_notice_does_not_change_the_answer_or_lose_the_submission() {
    let h = Harness::with_stub(email_settings(), Stub::failing("PostShiba answered 401"));
    let res = h.call(post_form("a=1"));
    assert_eq!(res.status, 201);
    assert_eq!(res.body_text(), OK_AT_EPOCH);
    assert_eq!(h.stub.sent().len(), 1);
    assert_eq!(
        h.logged(),
        "rust-forms: email notice not sent: PostShiba answered 401\n"
    );
    assert!(h.data.read().contains(r#""fields":{"a":"1"}"#));
    assert!(!h.logged().contains("ps-test-key"));
}
