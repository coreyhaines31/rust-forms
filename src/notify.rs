//! The optional email notice for each stored submission, sent through PostShiba's REST API. It is
//! off unless both a PostShiba API key and a recipient are set.

use std::time::{Duration, SystemTime};

use crate::forms::{format_rfc3339, Kind, Settings};
use crate::json;

/// PostShiba's endpoint that composes and queues one email.
pub const POSTSHIBA_EMAILS_URL: &str = "https://app.postshiba.com/api/v1/emails";

/// Sends a notice body to PostShiba. The app takes one, so tests can stand in for the API.
pub trait Notifier: Send + Sync {
    /// Posts `body`, a JSON object, with `key` as the bearer token. On failure, says why in a few
    /// words that hold neither the key nor the body.
    fn send(&self, key: &str, body: &str) -> Result<(), String>;
}

/// The real notifier: an HTTPS `POST` to [`POSTSHIBA_EMAILS_URL`], or to another URL in tests.
pub struct HttpNotifier {
    url: String,
    agent: ureq::Agent,
}

impl HttpNotifier {
    /// A notifier that posts to `url`, waiting at most 10 seconds in all.
    pub fn new(url: &str) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            .redirects(0)
            .build();
        HttpNotifier {
            url: url.to_string(),
            agent,
        }
    }

    /// A notifier that posts to PostShiba.
    pub fn postshiba() -> Self {
        Self::new(POSTSHIBA_EMAILS_URL)
    }
}

impl Notifier for HttpNotifier {
    fn send(&self, key: &str, body: &str) -> Result<(), String> {
        let answer = self
            .agent
            .post(&self.url)
            .set("Authorization", &format!("Bearer {key}"))
            .set("Content-Type", "application/json")
            .send_string(body);
        match answer {
            Ok(_) => Ok(()),
            Err(ureq::Error::Status(status, _)) => Err(format!("PostShiba answered {status}")),
            Err(ureq::Error::Transport(t)) => Err(match t.message() {
                Some(message) => format!("{}: {message}", t.kind()),
                None => t.kind().to_string(),
            }),
        }
    }
}

/// Whether `settings` turn the email notice on.
pub fn notice_on(settings: &Settings) -> bool {
    !settings.postshiba_key.is_empty() && !settings.notify_to.is_empty()
}

/// The JSON body for PostShiba's `POST /api/v1/emails`: a plain-text email that lists each field
/// of the submission received `at`, one `name: value` per line.
pub fn notice_json(settings: &Settings, at: SystemTime, kind: Kind, fields_json: &str) -> String {
    let label = match kind {
        Kind::Form => "form",
        Kind::Json => "JSON",
    };
    let mut text = format!(
        "A new {label} submission arrived at {}.\n\n",
        format_rfc3339(at)
    );
    if let Some(fields) = json::parse(fields_json)
        .as_ref()
        .and_then(json::Value::as_object)
    {
        for (name, value) in fields {
            text.push_str(name);
            text.push_str(": ");
            match value.as_str() {
                Some(s) => text.push_str(s),
                None => value.encode_into(&mut text),
            }
            text.push('\n');
        }
    }
    let mut out = String::with_capacity(text.len() + 128);
    out.push_str("{\"to\":");
    json::push_str(&mut out, &settings.notify_to);
    if !settings.notify_from.is_empty() {
        out.push_str(",\"from\":");
        json::push_str(&mut out, &settings.notify_from);
    }
    out.push_str(",\"subject\":\"New form submission\",\"text\":");
    json::push_str(&mut out, &text);
    out.push('}');
    out
}

/// Sends the email notice for a stored submission when `settings` turn it on. The submission is
/// already stored, so a failed send changes nothing for the sender: the returned line is logged to
/// stderr, without the key or the submission, and not retried.
pub fn send_notice(
    settings: &Settings,
    notifier: &dyn Notifier,
    at: SystemTime,
    kind: Kind,
    fields_json: &str,
) -> Option<String> {
    if !notice_on(settings) {
        return None;
    }
    let valid_header = settings
        .postshiba_key
        .bytes()
        .all(|b| b == b'\t' || (0x20..0x7f).contains(&b));
    if !valid_header {
        return Some(
            "rust-forms: email notice not sent: FORMS_POSTSHIBA_KEY is not a valid header value"
                .to_string(),
        );
    }
    let body = notice_json(settings, at, kind, fields_json);
    match notifier.send(&settings.postshiba_key, &body) {
        Ok(()) => None,
        Err(why) => Some(format!("rust-forms: email notice not sent: {why}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    #[test]
    fn the_notice_is_a_plain_text_email_listing_each_field() {
        let settings = Settings {
            notify_to: "owner@example.com".into(),
            ..Settings::default()
        };
        let fields = r#"{"email":"ada@example.com","msg":"say \"hi\"\nbye","n":3,"tags":["a"]}"#;
        let want = r#"{"to":"owner@example.com","subject":"New form submission","text":"A new JSON submission arrived at 1970-01-01T00:00:00Z.\n\nemail: ada@example.com\nmsg: say \"hi\"\nbye\nn: 3\ntags: [\"a\"]\n"}"#;
        assert_eq!(notice_json(&settings, UNIX_EPOCH, Kind::Json, fields), want);

        let from = Settings {
            notify_to: "a@x.co, b@x.co".into(),
            notify_from: "forms@mail.example.com".into(),
            ..Settings::default()
        };
        let want = r#"{"to":"a@x.co, b@x.co","from":"forms@mail.example.com","subject":"New form submission","text":"A new form submission arrived at 1970-01-01T00:00:00Z.\n\na: 1\n"}"#;
        assert_eq!(
            notice_json(&from, UNIX_EPOCH, Kind::Form, r#"{"a":"1"}"#),
            want
        );
    }

    #[test]
    fn a_key_that_cannot_be_a_header_is_reported_without_sending() {
        struct Never;
        impl Notifier for Never {
            fn send(&self, _: &str, _: &str) -> Result<(), String> {
                panic!("must not send");
            }
        }
        let settings = Settings {
            postshiba_key: "bad\nkey".into(),
            notify_to: "a@x.co".into(),
            ..Settings::default()
        };
        let logged = send_notice(&settings, &Never, UNIX_EPOCH, Kind::Form, "{}").unwrap();
        assert_eq!(
            logged,
            "rust-forms: email notice not sent: FORMS_POSTSHIBA_KEY is not a valid header value"
        );
        assert!(!logged.contains("bad"));
    }
}
