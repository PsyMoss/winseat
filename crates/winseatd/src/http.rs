//! HTTP/JSON door: `POST /v1/<tool>` with a JSON object body → `{"ok":true,...}` or
//! `{"ok":false,"code":"...","error":"..."}`. Listens on 127.0.0.1 only. Token in
//! `X-Winseat-Token` (required unless winseatd runs with `--no-token`).
//!
//! `GET /v1/tools` lists the tools with their JSON schemas; `GET /v1/health` answers `{ok:true}`
//! (both need the token too). `screenshot` adds `mime_type` and `data` (base64) to the reply.
//!
//! A tiny HTTP/1.1 server of our own (one request per connection, `Connection: close`, bodies
//! by `Content-Length` only): the token is checked before the body is read, and every socket
//! has read/write timeouts, so a slow or silent client cannot hold a worker.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use serde_json::{Map, Value, json};

use crate::error::{self, Code};
use crate::registry::{Core, Output};
use crate::tools;

pub const TOKEN_HEADER: &str = "X-Winseat-Token";
const MAX_BODY: usize = 1024 * 1024;
/// Request line + headers.
const MAX_HEAD: usize = 16 * 1024;
/// Long-lived HTTP worker threads.
const WORKERS: usize = 8;
/// Connections waiting for a worker; more are closed right away.
const QUEUE: usize = 32;
/// Whole time allowed for the request head, and again for the body.
const READ_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// After the reply: read (and drop) what the client still sends, so closing does not reset the
/// connection before it has read the reply.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
const DRAIN_MAX: usize = 2 * MAX_BODY;

#[derive(Debug)]
pub struct HttpReply {
    pub status: u16,
    pub body: Value,
}

fn reply(status: u16, body: Value) -> HttpReply {
    HttpReply { status, body }
}

/// Error raised by the door itself; the status comes from the code.
fn error(code: Code, msg: impl Into<String>) -> HttpReply {
    reply(code.http_status(), error::plain_json(code, msg))
}

/// Same, with an explicit HTTP status (405, 413) that has no code of its own.
fn error_status(status: u16, code: Code, msg: impl Into<String>) -> HttpReply {
    reply(status, error::plain_json(code, msg))
}

/// Constant-time-ish comparison (no early exit on the first differing byte).
fn same_token(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Is the request allowed? (`token` = the configured one; None = `--no-token`.)
fn token_ok(sent: Option<&str>, token: Option<&str>) -> bool {
    match token {
        None => true,
        Some(t) => sent.is_some_and(|s| same_token(s, t)),
    }
}

/// JSON body of a successful tool call: `ok:true` + the tool's fields (+ image fields).
pub fn output_json(out: Output) -> Value {
    let mut m = Map::new();
    m.insert("ok".into(), Value::Bool(true));
    for (k, v) in out.data {
        m.insert(k, v);
    }
    if let Some(img) = out.image {
        m.insert("mime_type".into(), Value::String(img.mime.into()));
        m.insert("data".into(), Value::String(img.base64));
    }
    Value::Object(m)
}

/// Route one request. Pure apart from the tool call itself, so it is testable without sockets.
/// `sent_token` is the value of the `X-Winseat-Token` header, `token` the configured one.
pub fn route(
    core: &Core,
    method: &str,
    url: &str,
    sent_token: Option<&str>,
    token: Option<&str>,
    body: &[u8],
) -> HttpReply {
    if !token_ok(sent_token, token) {
        return error(Code::Unauthorized, format!("missing or wrong {TOKEN_HEADER} header"));
    }
    let path = url.split(['?', '#']).next().unwrap_or("");
    let Some(name) = path.strip_prefix("/v1/") else {
        return error(Code::UnknownTool, "not found; use POST /v1/<tool> (GET /v1/tools lists them)");
    };
    let method = method.to_ascii_uppercase();
    match (method.as_str(), name) {
        ("GET", "tools") => {
            let codes: Vec<&str> = Code::ALL.iter().map(|c| c.as_str()).collect();
            return reply(200, json!({ "ok": true, "tools": tools::specs(), "error_codes": codes }));
        }
        ("GET", "health") => {
            return reply(200, json!({ "ok": true, "name": "winseatd", "version": env!("CARGO_PKG_VERSION") }));
        }
        _ => {}
    }
    if !tools::is_tool(name) {
        return error(Code::UnknownTool, format!("unknown tool {name:?} (GET /v1/tools lists them)"));
    }
    if method != "POST" {
        return error_status(405, Code::BadRequest, format!("use POST /v1/{name}"));
    }
    let args: Value = if body.iter().all(|b| b.is_ascii_whitespace()) {
        Value::Object(Map::new())
    } else {
        match serde_json::from_slice::<Value>(body) {
            Ok(v @ Value::Object(_)) => v,
            Ok(_) => return error(Code::BadRequest, "body must be a JSON object"),
            Err(e) => return error(Code::BadRequest, format!("bad JSON body: {e}")),
        }
    };
    match core.call(name, &args) {
        Ok(out) => reply(200, output_json(out)),
        Err(e) => reply(error::code_of(&e).http_status(), error::error_json(&e)),
    }
}

/// Request line and headers of one request.
#[derive(Debug, PartialEq, Eq)]
pub struct Head {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
}

impl Head {
    fn get(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// A failure while reading a request: HTTP status + message (code `bad_request`).
type ReadError = (u16, String);

/// Position just past the blank line that ends the head (`\r\n\r\n`, or a bare `\n\n`).
fn head_end(buf: &[u8]) -> Option<usize> {
    let crlf = buf.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4);
    let lf = buf.windows(2).position(|w| w == b"\n\n").map(|i| i + 2);
    match (crlf, lf) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// Parse a request head (request line + header lines, up to and including the blank line).
pub fn parse_head(raw: &[u8]) -> std::result::Result<Head, String> {
    let text = String::from_utf8_lossy(raw);
    let mut lines = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));
    let first = lines.next().unwrap_or("");
    let mut parts = first.split(' ').filter(|p| !p.is_empty());
    let (Some(method), Some(url), Some(version), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err(format!("bad request line {first:?}"));
    };
    if !version.starts_with("HTTP/1.") {
        return Err(format!("unsupported HTTP version {version:?}"));
    }
    let mut headers = Vec::new();
    for line in lines.filter(|l| !l.is_empty()) {
        let Some((k, v)) = line.split_once(':') else {
            return Err(format!("bad header line {line:?}"));
        };
        headers.push((k.trim().to_string(), v.trim().to_string()));
    }
    Ok(Head { method: method.to_string(), url: url.to_string(), headers })
}

/// Status for a failed read: 408 when the client was too slow.
fn read_status(e: &std::io::Error) -> u16 {
    match e.kind() {
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => 408,
        _ => 400,
    }
}

/// Read some bytes, giving up at `deadline` (the socket timeout is cut to what is left).
fn read_some(s: &mut TcpStream, buf: &mut [u8], deadline: Instant) -> std::io::Result<usize> {
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "timed out"));
        }
        s.set_read_timeout(Some(left))?;
        match s.read(buf) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            r => return r,
        }
    }
}

/// Read the request head within READ_TIMEOUT. Returns the head and the bytes already read past
/// it, or None when the client closed without sending anything.
fn read_head(s: &mut TcpStream) -> std::result::Result<Option<(Head, Vec<u8>)>, ReadError> {
    let deadline = Instant::now() + READ_TIMEOUT;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(end) = head_end(&buf) {
            let head = parse_head(&buf[..end]).map_err(|e| (400, e))?;
            return Ok(Some((head, buf[end..].to_vec())));
        }
        if buf.len() > MAX_HEAD {
            return Err((431, format!("request head larger than {MAX_HEAD} bytes")));
        }
        match read_some(s, &mut chunk, deadline) {
            Ok(0) if buf.is_empty() => return Ok(None),
            Ok(0) => return Err((400, "connection closed inside the request head".into())),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) => return Err((read_status(&e), format!("cannot read the request head: {e}"))),
        }
    }
}

/// Read the body (`Content-Length` bytes, at most MAX_BODY) within READ_TIMEOUT. `rest` = bytes
/// that came with the head.
fn read_body(s: &mut TcpStream, head: &Head, rest: Vec<u8>) -> std::result::Result<Vec<u8>, ReadError> {
    if head.get("Transfer-Encoding").is_some() {
        return Err((411, "chunked bodies are not supported; send Content-Length".into()));
    }
    let len = match head.get("Content-Length") {
        None => 0,
        Some(v) => v.parse::<usize>().map_err(|_| (400, format!("bad Content-Length {v:?}")))?,
    };
    if len > MAX_BODY {
        return Err((413, format!("body larger than {MAX_BODY} bytes")));
    }
    let mut body = rest;
    body.truncate(len);
    if body.len() < len && head.get("Expect").is_some_and(|v| v.eq_ignore_ascii_case("100-continue")) {
        s.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").map_err(|e| (400, format!("cannot write: {e}")))?;
    }
    let deadline = Instant::now() + READ_TIMEOUT;
    let mut chunk = [0u8; 8192];
    while body.len() < len {
        let want = (len - body.len()).min(chunk.len());
        match read_some(s, &mut chunk[..want], deadline) {
            Ok(0) => return Err((400, "connection closed inside the body".into())),
            Ok(n) => body.extend_from_slice(&chunk[..n]),
            Err(e) => return Err((read_status(&e), format!("cannot read the body: {e}"))),
        }
    }
    Ok(body)
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        411 => "Length Required",
        413 => "Payload Too Large",
        422 => "Unprocessable Entity",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        _ => "Status",
    }
}

fn write_reply(s: &mut TcpStream, r: &HttpReply) -> std::io::Result<()> {
    let body = serde_json::to_vec(&r.body).unwrap_or_else(|_| b"{\"ok\":false}".to_vec());
    let mut out = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n\r\n",
        r.status,
        reason(r.status),
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(&body);
    s.write_all(&out)?;
    s.flush()
}

/// End our side, then read and drop what the client still sends (bounded), so it gets the
/// reply instead of a reset.
fn drain(s: &mut TcpStream) {
    let _ = s.shutdown(Shutdown::Write);
    let deadline = Instant::now() + DRAIN_TIMEOUT;
    let mut chunk = [0u8; 8192];
    let mut total = 0usize;
    while total < DRAIN_MAX {
        match read_some(s, &mut chunk, deadline) {
            Ok(0) | Err(_) => break,
            Ok(n) => total += n,
        }
    }
}

/// Blocks requests a web page in the user's browser could make (CSRF, DNS rebinding): any
/// `Origin` header, a `Host` other than 127.0.0.1/localhost on our port, and POSTs whose
/// Content-Type is not JSON (a cross-origin "simple" request cannot send application/json
/// without a CORS preflight, which we never answer). Returns the reason to reject, if any.
pub fn browser_guard(method: &str, headers: &[(String, String)], port: u16) -> Option<String> {
    let get = |name: &str| {
        headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim())
    };
    if get("Origin").is_some() {
        return Some("requests from web pages (Origin header) are not allowed".into());
    }
    let host_ok = get("Host").is_some_and(|h| {
        let h = h.to_ascii_lowercase();
        h == format!("127.0.0.1:{port}") || h == format!("localhost:{port}")
    });
    if !host_ok {
        return Some(format!("Host must be 127.0.0.1:{port} or localhost:{port}"));
    }
    if method.eq_ignore_ascii_case("POST") {
        let json = get("Content-Type").is_some_and(|c| {
            c.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("application/json")
        });
        if !json {
            return Some("POST needs Content-Type: application/json".into());
        }
    }
    None
}

/// Answer one connection (one request). Order: head (10 s) → browser guard → token → body
/// (10 s) → tool → reply (write timeout 10 s).
pub(crate) fn handle(core: &Core, token: Option<&str>, port: u16, mut s: TcpStream) {
    let _ = s.set_nonblocking(false);
    let _ = s.set_nodelay(true);
    let _ = s.set_write_timeout(Some(WRITE_TIMEOUT));
    let (method, url, r) = match read_head(&mut s) {
        Ok(None) => return,
        Err((status, e)) => (String::new(), String::new(), error_status(status, Code::BadRequest, e)),
        Ok(Some((head, rest))) => {
            let sent = head.get(TOKEN_HEADER);
            let r = if let Some(why) = browser_guard(&head.method, &head.headers, port) {
                error(Code::ForbiddenOrigin, why)
            } else if !token_ok(sent, token) {
                // Before the body: a client without the token gets nothing more read from it.
                error(Code::Unauthorized, format!("missing or wrong {TOKEN_HEADER} header"))
            } else {
                match read_body(&mut s, &head, rest) {
                    Ok(body) => route(core, &head.method, &head.url, sent, token, &body),
                    Err((status, e)) => error_status(status, Code::BadRequest, e),
                }
            };
            (head.method.clone(), head.url.clone(), r)
        }
    };
    let ok = r.body.get("ok").and_then(Value::as_bool).unwrap_or(false);
    if !ok {
        eprintln!("winseatd: {method} {url} -> {} {} {}", r.status, r.body["code"], r.body["error"]);
    }
    if write_reply(&mut s, &r).is_ok() {
        drain(&mut s);
    }
}

/// Serve forever on an already bound loopback `listener`. One thread accepts and hands each
/// connection to a fixed pool of WORKERS long-lived threads through a bounded queue (QUEUE
/// waiting at most; more are closed at once). Workers must live as long as winseatd: Linux seats
/// are tied to the thread that started them (PR_SET_PDEATHSIG). Socket timeouts keep a slow
/// client from holding a worker for long.
pub fn serve(core: Arc<Core>, listener: TcpListener, token: Option<String>) -> Result<()> {
    let port = listener.local_addr()?.port();
    let addr = format!("127.0.0.1:{port}");
    listener.set_nonblocking(false)?;
    eprintln!(
        "winseatd: HTTP on http://{addr}/v1/<tool>{}",
        if token.is_some() { " (token required)" } else { " (NO token: any local process can drive your apps)" }
    );
    let token = Arc::new(token);
    let (tx, rx) = std::sync::mpsc::sync_channel::<TcpStream>(QUEUE);
    let rx = Arc::new(std::sync::Mutex::new(rx));
    for i in 0..WORKERS {
        let (core, token, rx) = (core.clone(), token.clone(), rx.clone());
        std::thread::Builder::new().name(format!("winseatd-http-{i}")).spawn(move || loop {
            let next = rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
            match next {
                Ok(s) => handle(&core, token.as_deref(), port, s),
                Err(_) => return,
            }
        })?;
    }
    loop {
        match listener.accept() {
            // Queue full: close this connection rather than wait.
            Ok((s, _)) => {
                if let Err(std::sync::mpsc::TrySendError::Full(s)) = tx.try_send(s) {
                    drop(s);
                }
            }
            Err(e) => {
                eprintln!("winseatd: accept failed: {e}");
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core() -> Core {
        Core::new(None)
    }

    #[test]
    fn routing() {
        let c = core();
        let r = route(&c, "POST", "/v1/list_devices", None, None, b"");
        assert_eq!(r.status, 200, "{:?}", r.body);
        assert_eq!(r.body["ok"], true);
        assert_eq!(r.body["devices"].as_array().unwrap().len(), 2);

        assert_eq!(route(&c, "POST", "/v1/nope", None, None, b"{}").status, 404);
        assert_eq!(route(&c, "POST", "/elsewhere", None, None, b"{}").status, 404);
        assert_eq!(route(&c, "GET", "/v1/list_devices", None, None, b"").status, 405);
        assert_eq!(route(&c, "POST", "/v1/list_devices", None, None, b"{bad").status, 400);
        assert_eq!(route(&c, "POST", "/v1/list_devices", None, None, b"[1]").status, 400);
        assert_eq!(route(&c, "GET", "/v1/tools?x=1", None, None, b"").status, 200);

        let e = route(&c, "POST", "/v1/move", None, None, br#"{"app_id":"app-1","x":1,"y":2}"#);
        assert_eq!(e.status, 404);
        assert_eq!(e.body["ok"], false);
        assert_eq!(e.body["code"], "not_found");
        assert!(e.body["error"].as_str().unwrap().contains("unknown app_id"));
    }

    #[test]
    fn every_error_has_a_code() {
        let c = core();
        let mut cases = vec![
            ("POST", "/v1/nope", "{}", 404u16, "unknown_tool"),
            ("POST", "/elsewhere", "{}", 404, "unknown_tool"),
            ("GET", "/v1/list_devices", "", 405, "bad_request"),
            ("POST", "/v1/list_devices", "{bad", 400, "bad_request"),
            ("POST", "/v1/attach", r#"{"backend":"sandbox","pid":4}"#, 501, "unsupported"),
            ("POST", "/v1/launch", r#"{"command":"x"}"#, 400, "bad_request"),
        ];
        if cfg!(windows) {
            cases.push(("POST", "/v1/attach", r#"{"pid":1,"backend":7}"#, 400, "bad_request"));
            cases.push(("POST", "/v1/launch", r#"{"command":["wow.exe"]}"#, 422, "denied"));
        } else {
            cases.push(("POST", "/v1/launch", r#"{"command":["sudo","x"]}"#, 422, "denied"));
        }
        for (m, u, b, status, code) in cases {
            let r = route(&c, m, u, None, None, b.as_bytes());
            assert_eq!(r.status, status, "{m} {u}: {:?}", r.body);
            assert_eq!(r.body["code"], code, "{m} {u}");
            assert!(r.body["error"].is_string());
        }
        let r = route(&c, "GET", "/v1/health", None, Some("t"), b"");
        assert_eq!((r.status, r.body["code"].as_str()), (401, Some("unauthorized")));
        let r = route(&c, "GET", "/v1/tools", None, None, b"");
        assert!(r.body["error_codes"].as_array().unwrap().iter().any(|v| v == "refused"));
        let own = format!(r#"{{"pid":{}}}"#, std::process::id());
        let r = route(&c, "POST", "/v1/attach", None, None, own.as_bytes());
        let want = if cfg!(target_os = "linux") { (501, Some("unsupported")) } else { (422, Some("denied")) };
        assert_eq!((r.status, r.body["code"].as_str()), want);
    }

    #[test]
    fn browser_requests_are_rejected() {
        let h = |v: &[(&str, &str)]| v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>();
        let good = h(&[("Host", "127.0.0.1:47800"), ("Content-Type", "application/json")]);
        assert!(browser_guard("POST", &good, 47800).is_none());
        assert!(browser_guard("POST", &h(&[("host", "localhost:47800"), ("content-type", "application/json; charset=utf-8")]), 47800).is_none());
        assert!(browser_guard("GET", &h(&[("Host", "127.0.0.1:47800")]), 47800).is_none());
        let mut with_origin = good.clone();
        with_origin.push(("Origin".into(), "http://evil.example".into()));
        assert!(browser_guard("POST", &with_origin, 47800).is_some());
        assert!(browser_guard("POST", &h(&[("Host", "evil.example:47800"), ("Content-Type", "application/json")]), 47800).is_some());
        assert!(browser_guard("POST", &h(&[("Host", "127.0.0.1:47800"), ("Content-Type", "text/plain")]), 47800).is_some());
        assert!(browser_guard("POST", &h(&[("Content-Type", "application/json")]), 47800).is_some());
    }

    #[test]
    fn token() {
        let c = core();
        let t = Some("s3cret");
        assert_eq!(route(&c, "GET", "/v1/health", None, t, b"").status, 401);
        assert_eq!(route(&c, "GET", "/v1/health", Some("wrong!"), t, b"").status, 401);
        assert_eq!(route(&c, "GET", "/v1/health", Some("s3cret"), t, b"").status, 200);
    }

    #[test]
    fn heads() {
        let raw = b"POST /v1/move?x=1 HTTP/1.1\r\nHost: 127.0.0.1:1\r\nX-Winseat-Token:  t \r\n\r\n{}";
        let end = head_end(raw).unwrap();
        assert_eq!(&raw[end..], b"{}");
        let h = parse_head(&raw[..end]).unwrap();
        assert_eq!((h.method.as_str(), h.url.as_str()), ("POST", "/v1/move?x=1"));
        assert_eq!(h.get("x-winseat-token"), Some("t"));
        assert_eq!(h.get("Content-Length"), None);
        assert_eq!(head_end(b"GET / HTTP/1.0\n\nrest"), Some(16));
        assert_eq!(head_end(b"GET / HTTP/1.1\r\nHost: x\r\n"), None);
        assert!(parse_head(b"GET /\r\n\r\n").is_err());
        assert!(parse_head(b"GET / SPDY/3\r\n\r\n").is_err());
        assert!(parse_head(b"GET / HTTP/1.1\r\nno colon\r\n\r\n").is_err());
    }

    #[test]
    fn over_a_socket() {
        let l = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let c = core();
            for _ in 0..3 {
                let (s, _) = l.accept().unwrap();
                handle(&c, Some("tok"), port, s);
            }
        });
        let ask = |req: String| -> String {
            let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
            s.write_all(req.as_bytes()).unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).unwrap();
            out
        };
        let head = format!("POST /v1/list_devices HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n");
        // No token: refused at once, without waiting for the announced (never sent) body.
        let start = Instant::now();
        let r = ask(format!("{head}Content-Length: 500\r\n\r\n"));
        assert!(r.starts_with("HTTP/1.1 401 "), "{r}");
        assert!(start.elapsed() < READ_TIMEOUT);
        let r = ask(format!("{head}X-Winseat-Token: tok\r\nContent-Length: 2\r\n\r\n{{}}"));
        assert!(r.starts_with("HTTP/1.1 200 "), "{r}");
        assert!(r.contains("\"devices\""), "{r}");
        assert!(r.contains("Connection: close"), "{r}");
        let r = ask(format!("{head}X-Winseat-Token: tok\r\nContent-Length: {}\r\n\r\n", MAX_BODY + 1));
        assert!(r.starts_with("HTTP/1.1 413 "), "{r}");
        server.join().unwrap();
    }

    #[test]
    fn hebrew_passes_through_unchanged() {
        let mut data = Map::new();
        data.insert("title".into(), Value::String("מחשבון — Calculator".into()));
        let v = output_json(Output { data, image: None });
        let text = serde_json::to_string(&v).unwrap();
        assert!(text.contains("מחשבון — Calculator"));
    }
}
