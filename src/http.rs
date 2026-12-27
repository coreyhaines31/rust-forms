//! The request and response the app works with, and a small HTTP/1.1 server that speaks them over
//! TCP. The server closes each connection after one response.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

/// A request with its body read in full. `path` holds no query string.
#[derive(Debug, Clone, Default)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn new(method: &str, path: &str) -> Self {
        Request {
            method: method.to_string(),
            path: path.to_string(),
            ..Request::default()
        }
    }

    pub fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    pub fn with_body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = body.into();
        self
    }

    /// The first header named `name`, ignoring case.
    pub fn header(&self, name: &str) -> Option<&str> {
        find_header(&self.headers, name)
    }

    /// The token of an `Authorization: Bearer <token>` header.
    pub fn bearer(&self) -> Option<&str> {
        let (scheme, token) = self.header("authorization")?.trim().split_once(' ')?;
        scheme
            .eq_ignore_ascii_case("bearer")
            .then_some(token.trim())
    }
}

/// A response to write back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    /// A response with `body` and a `Content-Type` of `content_type`.
    pub fn new(status: u16, content_type: &str, body: impl Into<Vec<u8>>) -> Self {
        Response {
            status,
            headers: vec![("Content-Type".to_string(), content_type.to_string())],
            body: body.into(),
        }
    }

    /// A response with no body.
    pub fn empty(status: u16) -> Self {
        Response {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    /// A `{"ok":false,"error":"..."}` answer.
    pub fn error(status: u16, message: &str) -> Self {
        let body = format!("{{\"ok\":false,\"error\":{}}}", crate::json::quote(message));
        Response::new(status, "application/json", body)
    }

    pub fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    /// The first header named `name`, ignoring case.
    pub fn header(&self, name: &str) -> Option<&str> {
        find_header(&self.headers, name)
    }

    /// The body as text, or an empty string if it is not UTF-8.
    pub fn body_text(&self) -> &str {
        std::str::from_utf8(&self.body).unwrap_or_default()
    }
}

fn find_header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// The largest request line plus headers accepted; more gets `431`.
const MAX_HEAD: usize = 16 * 1024;
/// How long a client may take to send its request.
const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a stopping server waits for requests in progress to finish.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

/// What the server needs from the app.
pub trait Handler: Send + Sync + 'static {
    fn handle(&self, req: &Request) -> Response;
}

/// Asks a running [`serve`] to stop. Cloning shares the same server.
#[derive(Clone)]
pub struct Stopper {
    stop: Arc<AtomicBool>,
    addr: std::net::SocketAddr,
}

impl Stopper {
    /// Stops accepting connections; requests in progress still finish.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the blocked `accept` with a connection that is closed right away.
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_secs(1));
    }
}

/// A [`Stopper`] for a server about to run on `listener`.
pub fn stopper(listener: &TcpListener) -> io::Result<Stopper> {
    let mut addr = listener.local_addr()?;
    if addr.ip().is_unspecified() {
        addr.set_ip(std::net::Ipv4Addr::LOCALHOST.into());
    }
    Ok(Stopper {
        stop: Arc::new(AtomicBool::new(false)),
        addr,
    })
}

/// Serves `handler` on `listener`, one thread per connection, until `stopper` is stopped. Bodies
/// longer than `max_body` are refused with `413` before the handler sees them. Returns once the
/// requests in progress have finished, or after 10 seconds.
pub fn serve<H: Handler>(
    listener: TcpListener,
    handler: Arc<H>,
    max_body: u64,
    stopper: Stopper,
) -> io::Result<()> {
    let active = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        if stopper.stop.load(Ordering::SeqCst) {
            break;
        }
        let Ok(stream) = stream else { continue };
        let handler = Arc::clone(&handler);
        let active = Arc::clone(&active);
        active.fetch_add(1, Ordering::SeqCst);
        thread::spawn(move || {
            let _ = serve_connection(stream, handler.as_ref(), max_body);
            active.fetch_sub(1, Ordering::SeqCst);
        });
    }
    let deadline = Instant::now() + DRAIN_TIMEOUT;
    while active.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

/// Why a request could not be read, as the answer to give.
struct Bad(Response);

fn bad(status: u16, message: &str) -> Bad {
    Bad(Response::error(status, message))
}

fn serve_connection(stream: TcpStream, handler: &dyn Handler, max_body: u64) -> io::Result<()> {
    stream.set_read_timeout(Some(READ_TIMEOUT))?;
    stream.set_write_timeout(Some(READ_TIMEOUT))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = stream;
    let (head_only, res) = match read_request(&mut reader, &mut writer, max_body) {
        Ok(req) => {
            let head_only = req.method == "HEAD";
            (head_only, handler.handle(&req))
        }
        Err(Bad(res)) => {
            let res = res.with_header("X-Content-Type-Options", "nosniff");
            write_response(&mut writer, &res, false)?;
            // Let the client read the answer before the unread body makes the close a reset.
            writer.shutdown(Shutdown::Write)?;
            writer.set_read_timeout(Some(Duration::from_millis(500)))?;
            let _ = io::copy(&mut reader.take(1 << 20), &mut io::sink());
            return Ok(());
        }
    };
    write_response(&mut writer, &res, head_only)?;
    writer.flush()
}

fn read_line(reader: &mut impl BufRead, budget: &mut usize) -> Result<String, Bad> {
    let mut line = Vec::new();
    let limit = (*budget as u64) + 1;
    reader
        .take(limit)
        .read_until(b'\n', &mut line)
        .map_err(|_| bad(400, "could not read the request"))?;
    if line.len() > *budget {
        return Err(bad(431, "request headers are too large"));
    }
    *budget -= line.len();
    if !line.ends_with(b"\n") {
        return Err(bad(400, "request ended early"));
    }
    line.pop();
    if line.ends_with(b"\r") {
        line.pop();
    }
    String::from_utf8(line).map_err(|_| bad(400, "request headers are not UTF-8"))
}

fn read_request(
    reader: &mut impl BufRead,
    writer: &mut impl Write,
    max_body: u64,
) -> Result<Request, Bad> {
    let mut budget = MAX_HEAD;
    let line = read_line(reader, &mut budget)?;
    let mut parts = line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(bad(400, "malformed request line"));
    };
    if method.is_empty() || !version.starts_with("HTTP/1.") || !target.starts_with('/') {
        return Err(bad(400, "malformed request line"));
    }
    let path = target.split(['?', '#']).next().unwrap_or("/");
    let mut req = Request::new(method, path);
    loop {
        let line = read_line(reader, &mut budget)?;
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(bad(400, "malformed header"));
        };
        if name.is_empty() || name.contains([' ', '\t']) {
            return Err(bad(400, "malformed header"));
        }
        req.headers
            .push((name.to_string(), value.trim().to_string()));
    }

    let chunked = match req.header("transfer-encoding") {
        None => false,
        Some(te) if te.eq_ignore_ascii_case("chunked") => true,
        Some(_) => return Err(bad(501, "unsupported transfer encoding")),
    };
    let length = match (chunked, req.header("content-length")) {
        (true, Some(_)) => return Err(bad(400, "both Content-Length and chunked were sent")),
        (_, Some(n)) => Some(
            n.parse::<u64>()
                .map_err(|_| bad(400, "malformed Content-Length"))?,
        ),
        _ => None,
    };
    let too_large = || bad(413, &format!("body is larger than {max_body} bytes"));
    if length.is_some_and(|n| n > max_body) {
        return Err(too_large());
    }
    let has_body = chunked || length.is_some_and(|n| n > 0);
    if has_body
        && req
            .header("expect")
            .is_some_and(|e| e.eq_ignore_ascii_case("100-continue"))
    {
        writer
            .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
            .map_err(|_| bad(400, "could not answer Expect"))?;
    }
    if let Some(n) = length {
        let mut body = vec![0; n as usize];
        reader
            .read_exact(&mut body)
            .map_err(|_| bad(400, "body ended early"))?;
        req.body = body;
    } else if chunked {
        req.body = read_chunked(reader, max_body).map_err(|e| match e {
            ChunkError::TooLarge => too_large(),
            ChunkError::Malformed => bad(400, "malformed chunked body"),
        })?;
    }
    Ok(req)
}

enum ChunkError {
    TooLarge,
    Malformed,
}

fn read_chunked(reader: &mut impl BufRead, max_body: u64) -> Result<Vec<u8>, ChunkError> {
    let mut body = Vec::new();
    let mut budget = MAX_HEAD;
    loop {
        let line = read_line(reader, &mut budget).map_err(|_| ChunkError::Malformed)?;
        let size = line.split(';').next().unwrap_or_default().trim();
        let size = u64::from_str_radix(size, 16).map_err(|_| ChunkError::Malformed)?;
        if size == 0 {
            // Skip any trailer fields up to the closing blank line.
            while !read_line(reader, &mut budget)
                .map_err(|_| ChunkError::Malformed)?
                .is_empty()
            {}
            return Ok(body);
        }
        if body.len() as u64 + size > max_body {
            return Err(ChunkError::TooLarge);
        }
        let start = body.len();
        body.resize(start + size as usize, 0);
        reader
            .read_exact(&mut body[start..])
            .map_err(|_| ChunkError::Malformed)?;
        let mut crlf = [0; 2];
        reader
            .read_exact(&mut crlf)
            .map_err(|_| ChunkError::Malformed)?;
        if &crlf != b"\r\n" {
            return Err(ChunkError::Malformed);
        }
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        303 => "See Other",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        _ => "Unknown",
    }
}

fn write_response(out: &mut impl Write, res: &Response, head_only: bool) -> io::Result<()> {
    let mut head = format!("HTTP/1.1 {} {}\r\n", res.status, reason(res.status));
    for (name, value) in &res.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        res.body.len()
    ));
    out.write_all(head.as_bytes())?;
    if !head_only {
        out.write_all(&res.body)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(raw: &[u8], max_body: u64) -> Result<Request, u16> {
        let mut sink = Vec::new();
        read_request(&mut io::Cursor::new(raw), &mut sink, max_body).map_err(|Bad(r)| r.status)
    }

    #[test]
    fn reads_the_path_without_its_query_and_headers_in_order() {
        let req = read(
            b"POST /submit?x=1 HTTP/1.1\r\nHost: a\r\nContent-Type: a/b\r\ncontent-length: 3\r\n\r\nabcEXTRA",
            10,
        )
        .unwrap();
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, "/submit");
        assert_eq!(req.header("CONTENT-TYPE"), Some("a/b"));
        assert_eq!(req.body, b"abc");
    }

    #[test]
    fn decodes_a_chunked_body_and_limits_its_size() {
        let raw = b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2;x=y\r\nde\r\n0\r\nT: v\r\n\r\n";
        assert_eq!(read(raw, 5).unwrap().body, b"abcde");
        assert_eq!(read(raw, 4).unwrap_err(), 413);
        let bad = b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n";
        assert_eq!(read(bad, 5).unwrap_err(), 400);
    }

    #[test]
    fn refuses_malformed_or_oversized_requests() {
        assert_eq!(read(b"GET /\r\n\r\n", 5).unwrap_err(), 400);
        assert_eq!(read(b"GET x HTTP/1.1\r\n\r\n", 5).unwrap_err(), 400);
        assert_eq!(
            read(b"GET / HTTP/1.1\r\nNoColon\r\n\r\n", 5).unwrap_err(),
            400
        );
        assert_eq!(
            read(b"GET / HTTP/1.1\r\nContent-Length: x\r\n\r\n", 5).unwrap_err(),
            400
        );
        assert_eq!(
            read(b"POST / HTTP/1.1\r\nContent-Length: 6\r\n\r\n", 5).unwrap_err(),
            413
        );
        assert_eq!(
            read(b"POST / HTTP/1.1\r\nContent-Length: 4\r\n\r\nab", 5).unwrap_err(),
            400
        );
        assert_eq!(
            read(b"POST / HTTP/1.1\r\nTransfer-Encoding: gzip\r\n\r\n", 5).unwrap_err(),
            501
        );
        let big = format!("GET / HTTP/1.1\r\nX: {}\r\n\r\n", "a".repeat(MAX_HEAD));
        assert_eq!(read(big.as_bytes(), 5).unwrap_err(), 431);
    }

    #[test]
    fn answers_expect_continue_before_reading_the_body() {
        let mut sink = Vec::new();
        let raw = b"POST / HTTP/1.1\r\nExpect: 100-continue\r\nContent-Length: 2\r\n\r\nab";
        let req = read_request(&mut io::Cursor::new(&raw[..]), &mut sink, 5)
            .ok()
            .unwrap();
        assert_eq!(req.body, b"ab");
        assert_eq!(sink, b"HTTP/1.1 100 Continue\r\n\r\n");
    }

    #[test]
    fn reads_a_bearer_token_with_any_scheme_case() {
        let req = Request::new("GET", "/").with_header("Authorization", "bearer  abc ");
        assert_eq!(req.bearer(), Some("abc"));
        let basic = Request::new("GET", "/").with_header("Authorization", "Basic abc");
        assert_eq!(basic.bearer(), None);
    }
}
