//! Reads the `FORMS_*` settings.

use std::fmt;

use crate::forms::Settings;

/// Why a setting from the environment was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadSetting {
    pub name: &'static str,
    pub reason: &'static str,
}

impl fmt::Display for BadSetting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.name, self.reason)
    }
}

impl std::error::Error for BadSetting {}

/// Where to listen: `FORMS_HOST` (`127.0.0.1` or `0.0.0.0`) and `FORMS_PORT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Listen {
    pub all_interfaces: bool,
    pub port: u16,
}

impl Default for Listen {
    fn default() -> Self {
        Listen {
            all_interfaces: false,
            port: 8080,
        }
    }
}

impl Listen {
    /// The address to bind, `127.0.0.1` or `0.0.0.0`.
    pub fn host(&self) -> &'static str {
        if self.all_interfaces {
            "0.0.0.0"
        } else {
            "127.0.0.1"
        }
    }
}

fn bad(name: &'static str, reason: &'static str) -> BadSetting {
    BadSetting { name, reason }
}

/// The settings named by `var`, a lookup such as `std::env::var`.
pub fn settings_from(
    var: impl Fn(&str) -> Option<String>,
) -> Result<(Settings, Listen), BadSetting> {
    let mut settings = Settings::default();
    let mut listen = Listen::default();
    if let Some(v) = var("FORMS_TOKEN") {
        settings.token = v;
    }
    if let Some(v) = var("FORMS_DATA") {
        if v.is_empty() {
            return Err(bad("FORMS_DATA", "must not be empty"));
        }
        settings.data_path = v;
    }
    if let Some(v) = var("FORMS_REDIRECT_URL") {
        let web = v.starts_with("https://") || v.starts_with("http://") || v.starts_with('/');
        if !v.is_empty() && (!web || v.contains(['\r', '\n'])) {
            return Err(bad(
                "FORMS_REDIRECT_URL",
                "must start with https://, http:// or /",
            ));
        }
        settings.redirect_url = v;
    }
    if let Some(v) = var("FORMS_MAX_BODY") {
        match v.parse::<u64>() {
            Ok(n) if n > 0 => settings.max_body = n,
            _ => return Err(bad("FORMS_MAX_BODY", "must be a positive number of bytes")),
        }
    }
    if let Some(v) = var("FORMS_POSTSHIBA_KEY") {
        settings.postshiba_key = v.trim().to_string();
    }
    if let Some(v) = var("FORMS_NOTIFY_TO") {
        settings.notify_to = v.trim().to_string();
    }
    if let Some(v) = var("FORMS_NOTIFY_FROM") {
        settings.notify_from = v.trim().to_string();
    }
    let must_be_set_too = "must be set too, to send the email notice";
    if settings.postshiba_key.is_empty() != settings.notify_to.is_empty() {
        let missing = if settings.notify_to.is_empty() {
            "FORMS_NOTIFY_TO"
        } else {
            "FORMS_POSTSHIBA_KEY"
        };
        return Err(bad(missing, must_be_set_too));
    }
    if !settings.notify_from.is_empty() && settings.notify_to.is_empty() {
        return Err(bad("FORMS_NOTIFY_TO", must_be_set_too));
    }
    if let Some(v) = var("FORMS_PORT") {
        match v.parse::<u16>() {
            Ok(n) if n > 0 => listen.port = n,
            _ => return Err(bad("FORMS_PORT", "must be 1 to 65535")),
        }
    }
    if let Some(v) = var("FORMS_HOST") {
        listen.all_interfaces = match v.as_str() {
            "127.0.0.1" | "localhost" => false,
            "0.0.0.0" => true,
            _ => return Err(bad("FORMS_HOST", "must be 127.0.0.1 or 0.0.0.0")),
        };
    }
    Ok((settings, listen))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::notice_on;

    fn env_of<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn settings_default_to_loopback_port_8080_64_kib_and_no_listing() {
        let (settings, listen) = settings_from(|_| None).unwrap();
        assert_eq!(settings.token, "");
        assert_eq!(settings.max_body, 65536);
        assert_eq!(settings.data_path, "submissions.jsonl");
        assert_eq!(
            listen,
            Listen {
                all_interfaces: false,
                port: 8080
            }
        );
        assert!(!notice_on(&settings));
    }

    #[test]
    fn settings_are_read_from_forms_variables() {
        let env = [
            ("FORMS_TOKEN", "t"),
            ("FORMS_DATA", "/data/s.jsonl"),
            ("FORMS_REDIRECT_URL", "/thanks"),
            ("FORMS_MAX_BODY", "1024"),
            ("FORMS_PORT", "9000"),
            ("FORMS_HOST", "0.0.0.0"),
        ];
        let (settings, listen) = settings_from(env_of(&env)).unwrap();
        assert_eq!(settings.token, "t");
        assert_eq!(settings.data_path, "/data/s.jsonl");
        assert_eq!(settings.redirect_url, "/thanks");
        assert_eq!(settings.max_body, 1024);
        assert_eq!(
            listen,
            Listen {
                all_interfaces: true,
                port: 9000
            }
        );
        let (_, local) = settings_from(env_of(&[("FORMS_HOST", "localhost")])).unwrap();
        assert!(!local.all_interfaces);
        let (none, _) = settings_from(env_of(&[("FORMS_REDIRECT_URL", "")])).unwrap();
        assert_eq!(none.redirect_url, "");
    }

    #[test]
    fn unsafe_or_malformed_settings_are_refused() {
        let bad = [
            ("FORMS_REDIRECT_URL", "javascript:alert(1)"),
            ("FORMS_REDIRECT_URL", "https://a.co/\r\nSet-Cookie: x"),
            ("FORMS_REDIRECT_URL", "example.com/thanks"),
            ("FORMS_PORT", "0"),
            ("FORMS_PORT", "65536"),
            ("FORMS_PORT", "http"),
            ("FORMS_MAX_BODY", "lots"),
            ("FORMS_MAX_BODY", "0"),
            ("FORMS_MAX_BODY", "-1"),
            ("FORMS_HOST", "10.0.0.1"),
            ("FORMS_DATA", ""),
            ("FORMS_POSTSHIBA_KEY", "k"),
            ("FORMS_NOTIFY_TO", "a@x.co"),
            ("FORMS_NOTIFY_FROM", "forms@x.co"),
        ];
        for (name, value) in bad {
            let one = [(name, value)];
            let refused = settings_from(env_of(&one));
            assert!(refused.is_err(), "{name}={value:?} should be refused");
        }
        let half = settings_from(env_of(&[("FORMS_POSTSHIBA_KEY", "k")])).unwrap_err();
        assert_eq!(
            half.to_string(),
            "FORMS_NOTIFY_TO must be set too, to send the email notice"
        );
    }

    #[test]
    fn the_email_notice_is_read_from_postshiba_and_notify_variables() {
        let env = [
            ("FORMS_POSTSHIBA_KEY", " ps-key\n"),
            ("FORMS_NOTIFY_TO", "a@x.co, b@x.co"),
            ("FORMS_NOTIFY_FROM", "forms@x.co"),
        ];
        let (settings, _) = settings_from(env_of(&env)).unwrap();
        assert_eq!(settings.postshiba_key, "ps-key");
        assert_eq!(settings.notify_to, "a@x.co, b@x.co");
        assert_eq!(settings.notify_from, "forms@x.co");
        assert!(notice_on(&settings));
        let blank = [("FORMS_POSTSHIBA_KEY", ""), ("FORMS_NOTIFY_TO", " ")];
        let (off, _) = settings_from(env_of(&blank)).unwrap();
        assert!(!notice_on(&off));
    }
}
