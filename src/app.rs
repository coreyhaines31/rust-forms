//! The HTTP routes of the form endpoint, over a data file, a clock, and a notifier for the
//! optional email notice.

use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::sync::Mutex;
use std::time::SystemTime;

use crate::forms::{self, Kind, Settings};
use crate::http::{Handler, Request, Response};
use crate::json;
use crate::notify::{self, HttpNotifier, Notifier};

/// Which listing a `GET` asked for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Export {
    List,
    Json,
    Csv,
}

/// The form endpoint's routes:
///
/// - `POST /submit` stores a submission.
/// - `GET /submissions` lists them, and `GET /submissions.json` and `/submissions.csv` export them.
/// - `GET /` answers a health check.
pub struct App {
    settings: Settings,
    clock: Box<dyn Fn() -> SystemTime + Send + Sync>,
    notifier: Box<dyn Notifier>,
    log: Box<dyn Fn(&str) + Send + Sync>,
    /// Keeps appends from two requests from interleaving in the data file.
    store: Mutex<()>,
}

impl App {
    /// The app with the system clock, PostShiba for the email notice, and stderr for its log.
    pub fn new(settings: Settings) -> Self {
        App {
            settings,
            clock: Box::new(SystemTime::now),
            notifier: Box::new(HttpNotifier::postshiba()),
            log: Box::new(|line| eprintln!("{line}")),
            store: Mutex::new(()),
        }
    }

    /// Uses `clock` for each submission's time.
    pub fn with_clock(mut self, clock: impl Fn() -> SystemTime + Send + Sync + 'static) -> Self {
        self.clock = Box::new(clock);
        self
    }

    /// Sends email notices through `notifier`.
    pub fn with_notifier(mut self, notifier: impl Notifier + 'static) -> Self {
        self.notifier = Box::new(notifier);
        self
    }

    /// Writes log lines to `log` instead of stderr.
    pub fn with_log(mut self, log: impl Fn(&str) + Send + Sync + 'static) -> Self {
        self.log = Box::new(log);
        self
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// The answer to `req`. Every answer carries `X-Content-Type-Options: nosniff`.
    pub fn handle(&self, req: &Request) -> Response {
        let get = req.method == "GET" || req.method == "HEAD";
        let res = match (req.path.as_str(), get, req.method == "POST") {
            ("/submit", _, true) => self.submit(req),
            ("/submissions", true, _) => self.list(req, Export::List),
            ("/submissions.json", true, _) => self.list(req, Export::Json),
            ("/submissions.csv", true, _) => self.list(req, Export::Csv),
            ("/", true, _) => Response::new(200, "text/plain; charset=utf-8", "rust-forms ok\n"),
            ("/submit", _, _) => {
                Response::error(405, "method not allowed").with_header("Allow", "POST")
            }
            ("/submissions" | "/submissions.json" | "/submissions.csv" | "/", _, _) => {
                Response::error(405, "method not allowed").with_header("Allow", "GET, HEAD")
            }
            _ => Response::error(404, "not found"),
        };
        res.with_header("X-Content-Type-Options", "nosniff")
    }

    fn submit(&self, req: &Request) -> Response {
        let settings = &self.settings;
        if req.body.len() as u64 > settings.max_body {
            return Response::error(
                413,
                &format!("body is larger than {} bytes", settings.max_body),
            );
        }
        let content_type = req.header("content-type").unwrap_or_default();
        let sub = match forms::parse_fields(content_type, &req.body) {
            Ok(sub) => sub,
            Err(r) => return Response::error(r.status, r.message),
        };
        let at = (self.clock)();
        // A filled-in honeypot gets the same answer as a real submission, so a bot can't tell it
        // was caught.
        if !sub.trapped {
            let mut line = forms::record_line(at, sub.kind, &sub.fields);
            line.push('\n');
            if self.append(&line).is_err() {
                return Response::error(500, "could not store the submission");
            }
            let failure =
                notify::send_notice(settings, self.notifier.as_ref(), at, sub.kind, &sub.fields);
            if let Some(line) = failure {
                (self.log)(&line);
            }
        }
        if sub.kind == Kind::Form && !settings.redirect_url.is_empty() {
            return Response::empty(303).with_header("Location", &settings.redirect_url);
        }
        let body = format!(
            "{{\"ok\":true,\"received_at\":{}}}",
            json::quote(&forms::format_rfc3339(at))
        );
        Response::new(201, "application/json", body)
    }

    /// The stored submissions for the owner: a JSON array, or a download of them as JSON or CSV.
    fn list(&self, req: &Request, export: Export) -> Response {
        let settings = &self.settings;
        if settings.token.is_empty() {
            return Response::error(403, "listing is off; set FORMS_TOKEN to turn it on");
        }
        if !forms::token_matches(&settings.token, req.bearer().unwrap_or_default()) {
            return Response::error(401, "missing or wrong bearer token")
                .with_header("WWW-Authenticate", "Bearer");
        }
        let text = match std::fs::read_to_string(&settings.data_path) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
            Err(_) => return Response::error(500, "could not read submissions"),
        };
        match export {
            Export::List => Response::new(200, "application/json", forms::list_json(&text)),
            Export::Json => Response::new(200, "application/json", forms::list_json(&text))
                .with_header(
                    "Content-Disposition",
                    "attachment; filename=\"submissions.json\"",
                ),
            Export::Csv => Response::new(200, "text/csv; charset=utf-8", forms::list_csv(&text))
                .with_header(
                    "Content-Disposition",
                    "attachment; filename=\"submissions.csv\"",
                ),
        }
    }

    fn append(&self, line: &str) -> std::io::Result<()> {
        let _guard = self.store.lock().unwrap_or_else(|e| e.into_inner());
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.settings.data_path)?
            .write_all(line.as_bytes())
    }
}

impl Handler for App {
    fn handle(&self, req: &Request) -> Response {
        App::handle(self, req)
    }
}

#[cfg(test)]
mod tests;
