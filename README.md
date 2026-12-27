# rust-forms

A single-binary form endpoint, like a tiny [Endpoint Forms](https://endpointforms.com). Point an HTML form or a `fetch` call at it, and it stores each submission on your own disk with a timestamp. You read them back as JSON or CSV with a token only you know.

This is the Rust version of [blood-forms](https://github.com/coreyhaines31/blood-forms), with the same routes, settings, answers and exit codes. There is also a Go version, [`go-forms`](https://github.com/coreyhaines31/go-forms). It builds to one native binary of about 3 MB.

## What it does

- `POST /submit` accepts `application/x-www-form-urlencoded` (a plain HTML form) or `application/json` (a JSON object).
- Each submission is appended as one line of JSON to a local file, with the time it arrived. A submission that fills the hidden `_honeypot` field gets the normal answer but is not stored (see [Spam trap](#spam-trap)).
- It answers `201` with `{"ok":true,"received_at":"..."}`. If you set a thank-you URL, browser form posts get a `303` redirect to it instead. JSON posts always get JSON.
- `GET /submissions` returns every stored submission as a JSON array, but only with `Authorization: Bearer <FORMS_TOKEN>`.
- `GET /submissions.json` and `GET /submissions.csv` download them as a JSON or CSV file, with the same token.
- If you turn it on, each stored submission also sends you an email through [PostShiba](https://postshiba.com). It's off by default.
- `GET /` answers `rust-forms ok` for health checks.

What it does not do: no accounts, no hosted service, no analytics, and no tracking pixels. It contacts no other server unless you turn on the email notice, and then only PostShiba's API.

## Safety

- Bodies larger than `FORMS_MAX_BODY` (64 KiB by default) are refused with `413` before they are read, based on `Content-Length` or the running size of a chunked body.
- Submitted content is only ever parsed as data and written back out as escaped JSON strings. It is never run, never rendered as HTML, and never used as a file path. JSON bodies are re-encoded from their parsed form, so the raw text you were sent is not passed through.
- Every response carries `X-Content-Type-Options: nosniff`. Listings are served as `application/json`, and CSV exports as `text/csv` with spreadsheet formulas neutralized.
- The listing token is compared in constant time. With no token set, listing is off (`403`).
- The redirect target comes only from your configuration, never from the submission, so the endpoint can't be used as an open redirect.
- By default it listens on `127.0.0.1` only.

Bad requests get a JSON error such as `{"ok":false,"error":"body is not valid JSON"}`: `400` for malformed JSON, a non-object JSON body, an empty submission or a body that isn't UTF-8; `415` for other content types; `405` for the wrong method; `404` for an unknown path; `401` for a missing or wrong token.

## Build

You need Rust 1.85 or newer ([rustup](https://rustup.rs)) and a C compiler, which the TLS library uses.

```sh
git clone https://github.com/coreyhaines31/rust-forms && cd rust-forms
cargo test                      # run the tests
cargo build --release           # build target/release/rust-forms
```

## Run

```sh
FORMS_TOKEN="$(openssl rand -hex 24)" \
FORMS_REDIRECT_URL="https://example.com/thanks" \
./target/release/rust-forms
```

```text
rust-forms: listening on http://127.0.0.1:8080 (data: submissions.jsonl, listing: on, email: off)
```

| Variable | Default | Meaning |
|---|---|---|
| `FORMS_TOKEN` | unset (listing off) | Bearer token for `GET /submissions` and the exports |
| `FORMS_DATA` | `submissions.jsonl` | File that stores submissions, one JSON object per line |
| `FORMS_REDIRECT_URL` | unset (answer JSON) | Where form posts go after they're stored; must start with `https://`, `http://` or `/` |
| `FORMS_MAX_BODY` | `65536` | Largest accepted body, in bytes |
| `FORMS_PORT` | `8080` | Port to listen on |
| `FORMS_HOST` | `127.0.0.1` | `127.0.0.1`, or `0.0.0.0` to listen on every interface (for a container or behind a proxy) |
| `FORMS_POSTSHIBA_KEY` | unset (email off) | PostShiba API key for the email notice; needs `FORMS_NOTIFY_TO` |
| `FORMS_NOTIFY_TO` | unset (email off) | Who gets the email notice; one address or several separated by commas |
| `FORMS_NOTIFY_FROM` | unset (PostShiba picks `hello@` your domain) | Sender of the email notice, on a domain verified in PostShiba |

It stops cleanly on Ctrl-C or `SIGTERM`, letting requests in progress finish. It speaks plain HTTP, so put it behind a proxy that terminates TLS if it's reachable from the internet.

| Exit code | Meaning |
|---|---|
| `0` | Stopped by Ctrl-C or `SIGTERM` |
| `1` | Could not listen, for example because the port is in use |
| `2` | A `FORMS_*` setting is invalid; stderr names it, as in `rust-forms: FORMS_PORT must be 1 to 65535` |

### Send it a form

```html
<form action="http://127.0.0.1:8080/submit" method="post">
  <input name="email" type="email" required>
  <textarea name="message"></textarea>
  <button>Send</button>
</form>
```

Or from a script:

```sh
curl -X POST http://127.0.0.1:8080/submit -d 'email=ada@example.com' -d 'message=hello'
curl -X POST http://127.0.0.1:8080/submit -H 'Content-Type: application/json' \
  -d '{"email":"bob@example.com","plan":"pro"}'
```

### Read your submissions

```sh
curl -H "Authorization: Bearer $FORMS_TOKEN" http://127.0.0.1:8080/submissions
```

```json
[
  {"received_at":"2026-12-26T18:31:55.275465427Z","kind":"form","fields":{"email":"ada@example.com","message":"hello"}},
  {"received_at":"2026-12-26T18:31:55.282397871Z","kind":"json","fields":{"email":"bob@example.com","plan":"pro"}}
]
```

Times are UTC in RFC 3339, with nanoseconds. Form fields are always strings. A repeated form field appears as a repeated key, in the order it was sent. JSON values keep their types, and their keys keep their order.

### Export them

Two more routes download the same submissions as a file, with the same token:

```sh
curl -OJ -H "Authorization: Bearer $FORMS_TOKEN" http://127.0.0.1:8080/submissions.json
curl -OJ -H "Authorization: Bearer $FORMS_TOKEN" http://127.0.0.1:8080/submissions.csv
```

`submissions.json` is the JSON array above. `submissions.csv` has the columns `received_at`, `kind`, then one per field name in the order it first appears:

```csv
"received_at","kind","email","message","plan"
"2026-12-26T18:31:55.275465427Z","form","ada@example.com","hello",""
"2026-12-26T18:31:55.282397871Z","json","bob@example.com","","pro"
```

Every cell is quoted, and lines end in CRLF. A repeated form field's values share one cell, one per line. Non-string JSON values are written as JSON text. A field name or string value that starts with `=`, `+`, `-`, `@`, a tab or a carriage return gets a leading `'`, so a spreadsheet shows it as text instead of running it as a formula.

### Spam trap

Add a hidden field named `_honeypot` to your form. People don't see it, so they leave it empty, but many bots fill in every field:

```html
<input name="_honeypot" type="text" tabindex="-1" autocomplete="off"
       style="position:absolute;left:-9999px" aria-hidden="true">
```

If `_honeypot` has a value (anything other than blanks, or `null` in JSON), rust-forms answers with the usual success (`201`, or the `303` redirect) but stores nothing, so a bot can't tell it was caught. The `_honeypot` field itself is never stored, even when empty. Only a top-level field counts.

### Email notice

rust-forms can email you each stored submission through [PostShiba's HTTP API](https://postshiba.com/docs/send-with-http). It is off unless you set both `FORMS_POSTSHIBA_KEY` and `FORMS_NOTIFY_TO`; setting only one of them stops it at startup with exit code `2`. You need a PostShiba account with a verified sending domain. A **Send only** API key is enough.

```sh
FORMS_TOKEN="$(openssl rand -hex 24)" \
FORMS_POSTSHIBA_KEY="your Send only key" \
FORMS_NOTIFY_TO="you@example.com" \
FORMS_NOTIFY_FROM="forms@mail.example.com" \
./target/release/rust-forms
```

The email is plain text with the subject "New form submission", the time it arrived, and one `name: value` line per field. It is sent after the submission is stored, and never for a submission caught by the spam trap. The sender's answer waits for PostShiba, for up to 10 seconds. If the send fails, the submission is still stored and answered as usual, and rust-forms prints one line to stderr (without the key or the submission). It doesn't retry.

## Dependencies

The HTTP server, the JSON reader and writer, form decoding, CSV and timestamps are written with the standard library. The JSON code is hand-written because stored submissions keep repeated keys, which common JSON map types merge. Two crates cover what `std` can't, and `Cargo.lock` pins every version:

- [`ureq`](https://crates.io/crates/ureq) 2, with `rustls` and the Mozilla root certificates, sends the optional PostShiba email over HTTPS. It is never used unless the email notice is on.
- [`ctrlc`](https://crates.io/crates/ctrlc) 3 catches Ctrl-C and `SIGTERM` for a clean stop.

## Limits of v1

- One request per connection: every answer carries `Connection: close`. There is no HTTP/2 and no TLS on the listening side.
- One thread per connection, with no cap on how many run at once. Put it behind a proxy if it faces heavy or hostile traffic.
- Submissions live in one append-only file. There is no delete, edit, paging or rotation; listing reads the whole file.
- No `multipart/form-data`, so no file uploads.
- No rate limiting, CAPTCHA or CORS headers. A browser `fetch` from another origin needs a proxy that adds CORS headers.
- `FORMS_HOST` takes only `127.0.0.1` (or `localhost`) and `0.0.0.0`; there is no IPv6 listener.

## Code

- `src/forms.rs` turns a request body into the stored JSON line, and stored lines into the JSON and CSV listings.
- `src/json.rs` reads and writes JSON, keeping keys in order, repeats included.
- `src/app.rs` holds the routes, over a data file, a clock and a notifier.
- `src/notify.rs` builds and sends the optional PostShiba email notice.
- `src/http.rs` is the small HTTP/1.1 server.
- `src/config.rs` reads the `FORMS_*` settings, and `src/main.rs` runs the server.
- The unit tests run every route in memory with a fixed clock and a stub notifier. The tests in `tests/` run the real server and the built binary on `127.0.0.1`, with a fake PostShiba on loopback, so `cargo test` needs no internet access and no API key.

## License

MIT. See [LICENSE](LICENSE).

## See also

This is a tiny self-hosted form endpoint, like [Endpoint Forms](https://endpointforms.com). It is not the hosted Endpoint Forms service.

## Other Rust primitives

Other small open-source tools in the same set of Rust primitives:

- [rust-analytics](https://github.com/coreyhaines31/rust-analytics): a small self-hosted collector for pageviews and custom events
- [rust-seo-crawler](https://github.com/coreyhaines31/rust-seo-crawler): crawls a site and reports SEO problems
- [rust-links](https://github.com/coreyhaines31/rust-links): a short-link and UTM redirector with click reports
- [rust-email-verifier](https://github.com/coreyhaines31/rust-email-verifier): checks whether an email address can receive mail
- [rust-sitemap](https://github.com/coreyhaines31/rust-sitemap): checks sitemaps and robots.txt, and generates sitemaps
- [rust-structured-data](https://github.com/coreyhaines31/rust-structured-data): checks a page's JSON-LD structured data
- [rust-og-image](https://github.com/coreyhaines31/rust-og-image): writes 1200x630 Open Graph PNG images
- [rust-link-preview](https://github.com/coreyhaines31/rust-link-preview): reads a page's title, description, and Open Graph and Twitter tags
- [rust-uptime](https://github.com/coreyhaines31/rust-uptime): checks a site's status, response time, and TLS certificate expiry
- [rust-webhooks](https://github.com/coreyhaines31/rust-webhooks): stores incoming webhooks and forwards them with retries
- [rust-invoice](https://github.com/coreyhaines31/rust-invoice): renders an invoice PDF from JSON
- [rust-email-auth](https://github.com/coreyhaines31/rust-email-auth): checks a domain's SPF, DMARC, and DKIM records
- [rust-llms-txt](https://github.com/coreyhaines31/rust-llms-txt): checks that a site's llms.txt exists and has the usual shape
