//! Turns a request body into the stored JSON line, and stored lines back into listings. Submitted
//! content is only ever parsed as data and re-encoded as JSON text; it is never run, rendered as
//! HTML, or used as a file path.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::json::{self, Value};

/// How the endpoint behaves. `main` fills it from `FORMS_*` environment variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// The bearer token that unlocks `GET /submissions`. Empty turns listing off.
    pub token: String,
    /// Where a browser form post is sent after it is stored (`303 See Other`). Empty answers JSON.
    pub redirect_url: String,
    /// The JSON Lines file that holds submissions, one per line.
    pub data_path: String,
    /// The largest request body accepted, in bytes; a larger one gets `413`.
    pub max_body: u64,
    /// The PostShiba API key that sends the email notice. Empty, or no `notify_to`, turns it off.
    pub postshiba_key: String,
    /// Who gets the email notice: one address, or several separated by commas.
    pub notify_to: String,
    /// The notice's sender, on a domain verified in PostShiba. Empty lets PostShiba pick `hello@`.
    pub notify_from: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            token: String::new(),
            redirect_url: String::new(),
            data_path: "submissions.jsonl".to_string(),
            max_body: 65536,
            postshiba_key: String::new(),
            notify_to: String::new(),
            notify_from: String::new(),
        }
    }
}

/// What a submission's body was sent as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Form,
    Json,
}

impl Kind {
    /// The name stored in each line's `kind` field.
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Form => "form",
            Kind::Json => "json",
        }
    }
}

/// The hidden spam-trap field. People never see it, so a submission that fills it in came from a
/// bot: it is answered as usual but not stored. It is never stored, even when empty.
pub const HONEYPOT_FIELD: &str = "_honeypot";

/// A parsed submission: what it was sent as, its `fields` object as compact JSON text, and whether
/// it filled in [`HONEYPOT_FIELD`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submission {
    pub kind: Kind,
    pub fields: String,
    pub trapped: bool,
}

/// Why a submission was refused, with the status it answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub status: u16,
    pub message: &'static str,
}

const fn refused(status: u16, message: &'static str) -> Refused {
    Refused { status, message }
}

/// The submission in `body` sent with `content_type`. Form fields become strings; a JSON body must
/// be an object and is re-encoded from its parsed tree, so its text is never passed through as
/// sent. [`HONEYPOT_FIELD`] is left out of `fields`; a value in it other than blanks or `null`
/// sets `trapped`.
pub fn parse_fields(content_type: &str, body: &[u8]) -> Result<Submission, Refused> {
    let kind = match media_type(content_type).as_str() {
        "application/x-www-form-urlencoded" => Kind::Form,
        "application/json" => Kind::Json,
        _ => {
            return Err(refused(
                415,
                "send application/x-www-form-urlencoded or application/json",
            ))
        }
    };
    let text = std::str::from_utf8(body).map_err(|_| refused(400, "body is not UTF-8"))?;
    match kind {
        Kind::Form => form_submission(text),
        Kind::Json => json_submission(text),
    }
}

/// One stored line: `{"received_at":"...","kind":"form","fields":{...}}`, without the newline.
pub fn record_line(at: SystemTime, kind: Kind, fields_json: &str) -> String {
    let mut out = String::with_capacity(fields_json.len() + 64);
    out.push_str("{\"received_at\":");
    json::push_str(&mut out, &format_rfc3339(at));
    out.push_str(",\"kind\":");
    json::push_str(&mut out, kind.as_str());
    out.push_str(",\"fields\":");
    out.push_str(fields_json);
    out.push('}');
    out
}

/// The stored lines of `text` as one JSON array, skipping blank lines.
pub fn list_json(text: &str) -> String {
    let rows: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|row| !row.is_empty())
        .collect();
    format!("[{}]", rows.join(","))
}

/// The stored lines of `text` as CSV (RFC 4180, CRLF line ends, every cell quoted). The columns are
/// `received_at`, `kind`, then each field name in the order it first appears. A string value is
/// written as is and any other value as its JSON text; a repeated form field's values share one
/// cell, one per line. A field name or string value that starts with `=`, `+`, `-`, `@`, tab or
/// carriage return gets a leading `'`, so a spreadsheet shows it instead of running it as a
/// formula. Blank lines and lines that are not a stored submission are skipped.
pub fn list_csv(text: &str) -> String {
    let mut columns: Vec<String> = Vec::new();
    let mut rows: Vec<Vec<String>> = Vec::new();
    for line in text.lines() {
        let Some(root) = json::parse(line.trim()) else {
            continue;
        };
        let (Some(at), Some(kind), Some(fields)) = (
            root.get("received_at"),
            root.get("kind"),
            root.get("fields"),
        ) else {
            continue;
        };
        let Some(fields) = fields.as_object() else {
            continue;
        };
        let mut row = vec![
            at.as_str().unwrap_or_default().to_string(),
            kind.as_str().unwrap_or_default().to_string(),
        ];
        for (key, value) in fields {
            let key = csv_text(key);
            let col = match columns.iter().position(|c| *c == key) {
                Some(i) => i,
                None => {
                    columns.push(key);
                    columns.len() - 1
                }
            };
            if row.len() < col + 3 {
                row.resize(col + 3, String::new());
            }
            let value = match value.as_str() {
                Some(s) => csv_text(s),
                None => value.encode(),
            };
            let cell = &mut row[col + 2];
            if !cell.is_empty() {
                cell.push('\n');
            }
            cell.push_str(&value);
        }
        rows.push(row);
    }
    let mut out = String::from("\"received_at\",\"kind\"");
    for name in &columns {
        out.push(',');
        push_csv_cell(&mut out, name);
    }
    out.push_str("\r\n");
    for row in &rows {
        for i in 0..columns.len() + 2 {
            if i > 0 {
                out.push(',');
            }
            push_csv_cell(&mut out, row.get(i).map(String::as_str).unwrap_or_default());
        }
        out.push_str("\r\n");
    }
    out
}

/// Whether `given` is the configured token, compared in constant time. An empty token never matches.
pub fn token_matches(expected: &str, given: &str) -> bool {
    let (a, b) = (expected.as_bytes(), given.as_bytes());
    if a.is_empty() || a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |diff, (x, y)| diff | (x ^ y)) == 0
}

/// `at` in UTC as RFC 3339, with nanoseconds when there are any:
/// `2026-12-26T18:31:55.275465427Z` or `1970-01-01T00:00:00Z`.
pub fn format_rfc3339(at: SystemTime) -> String {
    let since = at.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = since.as_secs();
    let (days, rem) = (secs / 86_400, secs % 86_400);
    let (y, m, d) = civil_from_days(days as i64);
    let mut out = format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    );
    if since.subsec_nanos() != 0 {
        out.push_str(&format!(".{:09}", since.subsec_nanos()));
    }
    out.push('Z');
    out
}

/// The proleptic Gregorian date of a day count since 1970-01-01 (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// The media type of a `Content-Type` value: lowercase, without parameters such as `charset`.
fn media_type(content_type: &str) -> String {
    let end = content_type.find(';').unwrap_or(content_type.len());
    content_type[..end].trim().to_ascii_lowercase()
}

fn push_csv_cell(out: &mut String, cell: &str) {
    out.push('"');
    out.push_str(&cell.replace('"', "\"\""));
    out.push('"');
}

/// Submitted `text` with a leading `'` when a spreadsheet would read it as a formula.
fn csv_text(text: &str) -> String {
    match text.as_bytes().first() {
        Some(b'=' | b'+' | b'-' | b'@' | b'\t' | b'\r') => format!("'{text}"),
        _ => text.to_string(),
    }
}

/// The `name=value` pairs of a URL-encoded form, in order. `+` is a space, `%XX` is a byte, and a
/// bad escape is kept as written. Empty pieces between `&`s are skipped. Fails when a decoded
/// name or value is not UTF-8.
fn parse_form(text: &str) -> Option<Vec<(String, String)>> {
    text.split('&')
        .filter(|piece| !piece.is_empty())
        .map(|piece| {
            let (key, value) = piece.split_once('=').unwrap_or((piece, ""));
            Some((form_decode(key)?, form_decode(value)?))
        })
        .collect()
}

fn form_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' => {
                let hex = bytes
                    .get(i + 1..i + 3)
                    .and_then(|h| std::str::from_utf8(h).ok())
                    .filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))
                    .and_then(|h| u8::from_str_radix(h, 16).ok());
                match hex {
                    Some(b) => {
                        out.push(b);
                        i += 2;
                    }
                    None => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8(out).ok()
}

fn form_submission(text: &str) -> Result<Submission, Refused> {
    let pairs = parse_form(text).ok_or(refused(400, "submission is not UTF-8"))?;
    let mut out = String::with_capacity(text.len() + 16);
    out.push('{');
    let mut count = 0;
    let mut trapped = false;
    for (key, value) in &pairs {
        if key == HONEYPOT_FIELD {
            trapped |= !value.trim().is_empty();
            continue;
        }
        if count > 0 {
            out.push(',');
        }
        json::push_str(&mut out, key);
        out.push(':');
        json::push_str(&mut out, value);
        count += 1;
    }
    out.push('}');
    if count == 0 && !trapped {
        return Err(refused(400, "submission has no fields"));
    }
    Ok(Submission {
        kind: Kind::Form,
        fields: out,
        trapped,
    })
}

fn json_submission(text: &str) -> Result<Submission, Refused> {
    let root = json::parse(text).ok_or(refused(400, "body is not valid JSON"))?;
    let Value::Object(fields) = root else {
        return Err(refused(400, "JSON body must be an object"));
    };
    let mut out = String::with_capacity(text.len() + 16);
    out.push('{');
    let mut count = 0;
    let mut trapped = false;
    for (key, value) in &fields {
        if key == HONEYPOT_FIELD {
            let blank = match value {
                Value::String(s) => s.trim().is_empty(),
                Value::Null => true,
                _ => false,
            };
            trapped |= !blank;
            continue;
        }
        if count > 0 {
            out.push(',');
        }
        json::push_str(&mut out, key);
        out.push(':');
        value.encode_into(&mut out);
        count += 1;
    }
    out.push('}');
    if count == 0 && !trapped {
        return Err(refused(400, "submission has no fields"));
    }
    Ok(Submission {
        kind: Kind::Json,
        fields: out,
        trapped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const FORM: &str = "application/x-www-form-urlencoded";
    const JSON: &str = "application/json";

    fn sub(kind: Kind, fields: &str, trapped: bool) -> Submission {
        Submission {
            kind,
            fields: fields.to_string(),
            trapped,
        }
    }

    #[test]
    fn content_type_parameters_and_case_do_not_change_how_a_body_is_read() {
        let json = parse_fields(
            "Application/JSON; charset=utf-8",
            b"{\"a\": [1, {\"b\": null}]}",
        );
        assert_eq!(json, Ok(sub(Kind::Json, r#"{"a":[1,{"b":null}]}"#, false)));
        let form = parse_fields(
            "application/x-www-form-urlencoded;charset=UTF-8",
            b"q=a%26b&q=c&empty",
        );
        assert_eq!(
            form,
            Ok(sub(Kind::Form, r#"{"q":"a&b","q":"c","empty":""}"#, false))
        );
    }

    #[test]
    fn form_decoding_handles_plus_bad_escapes_and_empty_pieces() {
        let form = parse_fields(FORM, b"a=1+2%2B3&&b=100%&c=%zz%4&=v");
        assert_eq!(
            form,
            Ok(sub(
                Kind::Form,
                r#"{"a":"1 2+3","b":"100%","c":"%zz%4","":"v"}"#,
                false
            ))
        );
        let bad = parse_fields(FORM, b"a=%ff");
        assert_eq!(bad, Err(refused(400, "submission is not UTF-8")));
    }

    #[test]
    fn a_filled_honeypot_traps_the_submission_and_is_never_kept_in_its_fields() {
        let bot = parse_fields(FORM, b"email=x%40y.co&_honeypot=http%3A%2F%2Fspam");
        assert_eq!(bot, Ok(sub(Kind::Form, r#"{"email":"x@y.co"}"#, true)));
        let person = parse_fields(FORM, b"_honeypot=&email=x%40y.co&_honeypot=+");
        assert_eq!(person, Ok(sub(Kind::Form, r#"{"email":"x@y.co"}"#, false)));
        let only_trap = parse_fields(FORM, b"_honeypot=1");
        assert_eq!(only_trap, Ok(sub(Kind::Form, "{}", true)));
        let empty_trap = parse_fields(FORM, b"_honeypot=");
        assert_eq!(empty_trap, Err(refused(400, "submission has no fields")));
        assert!(
            !parse_fields(FORM, b"honeypot=1&_Honeypot=1")
                .unwrap()
                .trapped
        );
    }

    #[test]
    fn a_json_honeypot_traps_any_value_but_null_or_a_blank_string() {
        for body in [
            r#"{"_honeypot": "x", "a": 1}"#,
            r#"{"a": 1, "_honeypot": 0}"#,
            r#"{"a": 1, "_honeypot": false}"#,
            r#"{"a": 1, "_honeypot": [] }"#,
        ] {
            assert_eq!(
                parse_fields(JSON, body.as_bytes()),
                Ok(sub(Kind::Json, r#"{"a":1}"#, true))
            );
        }
        for body in [
            r#"{"_honeypot": " ", "a": 1}"#,
            r#"{"a": 1, "_honeypot": null}"#,
        ] {
            assert_eq!(
                parse_fields(JSON, body.as_bytes()),
                Ok(sub(Kind::Json, r#"{"a":1}"#, false))
            );
        }
        let nested = parse_fields(JSON, br#"{"a": {"_honeypot": "x"}}"#);
        assert_eq!(
            nested,
            Ok(sub(Kind::Json, r#"{"a":{"_honeypot":"x"}}"#, false))
        );
    }

    #[test]
    fn bad_bodies_are_refused_with_their_status() {
        assert_eq!(
            parse_fields(FORM, &[0x61, 0x3d, 0xff]),
            Err(refused(400, "body is not UTF-8"))
        );
        assert_eq!(
            parse_fields(JSON, b"{\"email\": "),
            Err(refused(400, "body is not valid JSON"))
        );
        assert_eq!(
            parse_fields(JSON, b"[\"a\"]"),
            Err(refused(400, "JSON body must be an object"))
        );
        assert_eq!(
            parse_fields(JSON, b"{}"),
            Err(refused(400, "submission has no fields"))
        );
        assert_eq!(parse_fields(FORM, b"").unwrap_err().status, 400);
        for ct in [
            "text/html",
            "",
            "multipart/form-data; boundary=x",
            "application/jsonx",
        ] {
            assert_eq!(parse_fields(ct, b"a=1").unwrap_err().status, 415, "{ct:?}");
        }
    }

    #[test]
    fn record_line_holds_the_time_kind_and_fields() {
        let at = UNIX_EPOCH + Duration::new(1_798_309_915, 275_465_427);
        assert_eq!(
            record_line(at, Kind::Form, r#"{"a":"1"}"#),
            r#"{"received_at":"2026-12-26T18:31:55.275465427Z","kind":"form","fields":{"a":"1"}}"#
        );
    }

    #[test]
    fn timestamps_are_utc_rfc3339() {
        assert_eq!(format_rfc3339(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        let leap = UNIX_EPOCH + Duration::from_secs(951_782_400);
        assert_eq!(format_rfc3339(leap), "2000-02-29T00:00:00Z");
        let nanos = UNIX_EPOCH + Duration::new(1_798_329_599, 1);
        assert_eq!(format_rfc3339(nanos), "2026-12-26T23:59:59.000000001Z");
    }

    #[test]
    fn listing_skips_blank_lines() {
        assert_eq!(list_json(""), "[]");
        assert_eq!(
            list_json("{\"a\":1}\n\n{\"b\":2}\r\n"),
            "[{\"a\":1},{\"b\":2}]"
        );
    }

    #[test]
    fn csv_has_a_column_per_field_name_in_first_seen_order_and_quotes_every_cell() {
        assert_eq!(list_csv(""), "\"received_at\",\"kind\"\r\n");
        let stored = r#"{"received_at":"T1","kind":"form","fields":{"email":"a@b.co","msg":"say \"hi\",\nthen go","tag":"x","tag":"y"}}

not a stored line
{"received_at":"T2","kind":"json","fields":{"plan":"pro","email":"c@d.co","n":-5,"meta":{"k":[1,null]}}}
{"received_at":"T3","kind":"form","fields":{"name":"é","msg":""}}
"#;
        let want = concat!(
            "\"received_at\",\"kind\",\"email\",\"msg\",\"tag\",\"plan\",\"n\",\"meta\",\"name\"\r\n",
            "\"T1\",\"form\",\"a@b.co\",\"say \"\"hi\"\",\nthen go\",\"x\ny\",\"\",\"\",\"\",\"\"\r\n",
            "\"T2\",\"json\",\"c@d.co\",\"\",\"\",\"pro\",\"-5\",\"{\"\"k\"\":[1,null]}\",\"\"\r\n",
            "\"T3\",\"form\",\"\",\"\",\"\",\"\",\"\",\"\",\"é\"\r\n",
        );
        assert_eq!(list_csv(stored), want);
    }

    #[test]
    fn csv_keeps_submitted_text_from_running_as_a_spreadsheet_formula() {
        let stored = r#"{"received_at":"T1","kind":"form","fields":{"=k":"=HYPERLINK(\"x\")","a":"+1","b":"-x","c":"@SUM(1)","d":"\tq","e":"\rq","f":"a=b"}}"#;
        let want = concat!(
            "\"received_at\",\"kind\",\"'=k\",\"a\",\"b\",\"c\",\"d\",\"e\",\"f\"\r\n",
            "\"T1\",\"form\",\"'=HYPERLINK(\"\"x\"\")\",\"'+1\",\"'-x\",\"'@SUM(1)\",\"'\tq\",\"'\rq\",\"a=b\"\r\n",
        );
        assert_eq!(list_csv(stored), want);
    }

    #[test]
    fn an_empty_token_never_matches() {
        assert!(!token_matches("", ""));
        assert!(token_matches("abc", "abc"));
        assert!(!token_matches("abc", "ab"));
        assert!(!token_matches("abc", "abd"));
        assert!(!token_matches("abc", "abcd"));
    }
}
