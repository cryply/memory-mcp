// The review page: a small HTTP server on 127.0.0.1 where the owner looks at
// quarantined claims and lifts or retracts them from the browser.
//
// It writes through the same Store as the CLI, so the record stays the only
// source of truth. The server is deliberately tiny: one thread, one request
// per connection, no dependencies beyond the standard library.
//
// What protects it:
// - it listens on 127.0.0.1 only;
// - every /api/ call needs the token that was put into the page at start,
//   so another web page open in the same browser cannot drive it;
// - the Host and Origin headers must name this server, which stops DNS
//   rebinding;
// - the page shows claim text as text, never as markup.
//
// What does not protect it: a process running as the same user can fetch the
// page and read the token, exactly as it can run the CLI today. Signed lifts
// (BACKLOG item 1) are the fix for that, not this page.

use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::time::Duration;

use crate::store::{reviewer, Store};

const PAGE: &str = include_str!("review.html");
const MAX_HEAD: usize = 16 * 1024;
const MAX_BODY: usize = 256 * 1024;
const MAX_IDS: usize = 500;
const MAX_REASON: usize = 500;
const LIST_LIMIT: usize = 1000;

pub struct Request {
    pub method: String,
    pub path: String,
    pub query: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    fn param(&self, name: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.is_empty())
    }
}

pub struct Response {
    pub status: u16,
    pub ctype: &'static str,
    pub body: Vec<u8>,
}

#[derive(Deserialize)]
struct Action {
    ids: Vec<String>,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(serde::Serialize)]
struct Skipped {
    id: String,
    why: String,
}

#[derive(serde::Serialize)]
struct ActionResult {
    done: Vec<String>,
    skipped: Vec<Skipped>,
}

pub fn run(store: &mut Store, port: u16) -> Result<()> {
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
        .with_context(|| format!("bind 127.0.0.1:{}", port))?;
    let port = listener.local_addr()?.port();
    let token = new_token()?;
    println!("review page: http://127.0.0.1:{}/", port);
    println!("Ctrl+C stops it");
    for stream in listener.incoming() {
        let mut stream = match stream {
            Ok(s) => s,
            Err(e) => {
                eprintln!("accept: {}", e);
                continue;
            }
        };
        if let Err(e) = serve_one(store, &token, port, &mut stream) {
            eprintln!("request: {}", e);
        }
    }
    Ok(())
}

fn serve_one(store: &mut Store, token: &str, port: u16, stream: &mut TcpStream) -> Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let resp = match read_request(stream) {
        Ok(req) => respond(store, token, port, &req),
        Err(e) => error(400, &e.to_string()),
    };
    write_response(stream, &resp)
}

fn read_request(stream: &mut TcpStream) -> Result<Request> {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(at) = find(&buf, b"\r\n\r\n") {
            break at;
        }
        if buf.len() > MAX_HEAD {
            return Err(anyhow!("request head too large"));
        }
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(anyhow!("connection closed"));
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = std::str::from_utf8(&buf[..head_end]).context("request head is not UTF-8")?;
    let mut req = parse_head(head)?;
    let want: usize = match req.header("content-length") {
        Some(v) => v.trim().parse().context("bad Content-Length")?,
        None => 0,
    };
    if want > MAX_BODY {
        return Err(anyhow!("request body too large"));
    }
    let mut body = buf[head_end + 4..].to_vec();
    while body.len() < want {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(anyhow!("connection closed"));
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(want);
    req.body = body;
    Ok(req)
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

// Parses the request line and the headers. Header names come out lowercase.
pub fn parse_head(head: &str) -> Result<Request> {
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or("");
    let mut parts = first.split(' ');
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("");
    let version = parts.next().unwrap_or("");
    if method.is_empty() || !target.starts_with('/') || !version.starts_with("HTTP/1.") {
        return Err(anyhow!("bad request line"));
    }
    let (path, raw_query) = match target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (target, ""),
    };
    let query = raw_query
        .split('&')
        .filter(|kv| !kv.is_empty())
        .map(|kv| match kv.split_once('=') {
            Some((k, v)) => (percent_decode(k), percent_decode(v)),
            None => (percent_decode(kv), String::new()),
        })
        .collect();
    let mut headers = Vec::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    Ok(Request {
        method,
        path: path.to_string(),
        query,
        headers,
        body: Vec::new(),
    })
}

// Decodes %XX and '+' in a query component. Bad escapes are kept as written.
pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < b.len() => {
                match (hex_val(b[i + 1]), hex_val(b[i + 2])) {
                    (Some(h), Some(l)) => {
                        out.push(h * 16 + l);
                        i += 3;
                    }
                    _ => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

// The only names this server answers to. Anything else is a page from
// somewhere else pointing a hostname at 127.0.0.1.
fn host_ok(host: Option<&str>, port: u16) -> bool {
    match host {
        Some(h) => h == format!("127.0.0.1:{}", port) || h == format!("localhost:{}", port),
        None => false,
    }
}

fn origin_ok(origin: Option<&str>, port: u16) -> bool {
    match origin {
        None => true,
        Some(o) => {
            o == format!("http://127.0.0.1:{}", port) || o == format!("http://localhost:{}", port)
        }
    }
}

fn same(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn respond(store: &mut Store, token: &str, port: u16, req: &Request) -> Response {
    if !host_ok(req.header("host"), port) {
        return error(403, "this page answers only as 127.0.0.1 or localhost");
    }
    if !origin_ok(req.header("origin"), port) {
        return error(403, "request came from another origin");
    }
    if req.path == "/" {
        if req.method != "GET" {
            return error(405, "use GET");
        }
        return Response {
            status: 200,
            ctype: "text/html; charset=utf-8",
            body: PAGE.replace("__TOKEN__", token).into_bytes(),
        };
    }
    if !req.path.starts_with("/api/") {
        return error(404, "no such page");
    }
    if !same(req.header("x-review-token").unwrap_or(""), token) {
        return error(403, "missing or wrong review token; reload the page");
    }
    let result = match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/scopes") => store.scopes().and_then(json),
        ("GET", "/api/claims") => store
            .list(req.param("scope"), req.param("state"), LIST_LIMIT)
            .and_then(json),
        ("GET", "/api/explain") => match req.param("id") {
            Some(id) => store.explain(id).and_then(json),
            None => return error(400, "id is required"),
        },
        ("POST", "/api/lift") => act(store, req, true),
        ("POST", "/api/retract") => act(store, req, false),
        (_, "/api/scopes") | (_, "/api/claims") | (_, "/api/explain") => {
            return error(405, "use GET")
        }
        (_, "/api/lift") | (_, "/api/retract") => return error(405, "use POST"),
        _ => return error(404, "no such call"),
    };
    match result {
        Ok(body) => Response {
            status: 200,
            ctype: "application/json",
            body,
        },
        Err(e) => error(400, &e.to_string()),
    }
}

fn json<T: serde::Serialize>(value: T) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(&value)?)
}

// Lifts or retracts each id. A claim that is already in the wanted state, or
// that cannot move there, is skipped and reported, so one stale row does not
// fail the whole batch.
fn act(store: &mut Store, req: &Request, lift: bool) -> Result<Vec<u8>> {
    let ctype = req.header("content-type").unwrap_or("");
    if !ctype.starts_with("application/json") {
        return Err(anyhow!("Content-Type must be application/json"));
    }
    let action: Action = serde_json::from_slice(&req.body).context("bad JSON body")?;
    if action.ids.is_empty() {
        return Err(anyhow!("no ids given"));
    }
    if action.ids.len() > MAX_IDS {
        return Err(anyhow!("too many ids in one call (limit {})", MAX_IDS));
    }
    let reason: Option<String> = action
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(|r| r.chars().take(MAX_REASON).collect());
    let mut out = ActionResult {
        done: Vec::new(),
        skipped: Vec::new(),
    };
    for id in action.ids {
        let why = match store.get(&id)? {
            None => Some("unknown id"),
            Some(c) if c.retracted => Some("already retracted"),
            Some(c) if lift && c.trust == "trusted" => Some("already trusted"),
            Some(_) => None,
        };
        if let Some(why) = why {
            out.skipped.push(Skipped {
                id,
                why: why.to_string(),
            });
            continue;
        }
        if lift {
            store.lift(&id, reviewer(), reason.as_deref())?;
        } else {
            store.retract(&id, reviewer(), reason.as_deref())?;
        }
        out.done.push(id);
    }
    json(out)
}

fn error(status: u16, message: &str) -> Response {
    Response {
        status,
        ctype: "application/json",
        body: serde_json::to_vec(&serde_json::json!({ "error": message })).unwrap_or_default(),
    }
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Error",
    }
}

fn write_response(stream: &mut TcpStream, resp: &Response) -> Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\
         Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n",
        resp.status,
        reason_phrase(resp.status),
        resp.ctype,
        resp.body.len()
    );
    if resp.ctype.starts_with("text/html") {
        head.push_str(
            "Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; \
             script-src 'unsafe-inline'; connect-src 'self'; base-uri 'none'; \
             form-action 'none'; frame-ancestors 'none'\r\nX-Frame-Options: DENY\r\n",
        );
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(&resp.body)?;
    stream.flush()?;
    Ok(())
}

fn new_token() -> Result<String> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .context("read /dev/urandom")?;
    Ok(hex::encode(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::agent;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";
    const PORT: u16 = 8787;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static N: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "memory-mcp-review-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::SeqCst)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn request(method: &str, target: &str, token: Option<&str>, body: Option<&str>) -> Request {
        let mut head = format!("{} {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n", method, target, PORT);
        if let Some(t) = token {
            head.push_str(&format!("X-Review-Token: {}\r\n", t));
        }
        if body.is_some() {
            head.push_str("Content-Type: application/json\r\n");
        }
        let mut req = parse_head(head.trim_end()).unwrap();
        req.body = body.unwrap_or("").as_bytes().to_vec();
        req
    }

    fn body(resp: &Response) -> serde_json::Value {
        serde_json::from_slice(&resp.body).unwrap()
    }

    #[test]
    fn head_is_parsed() {
        let req = parse_head(
            "GET /api/claims?scope=project%3Afoo&state=quarantine HTTP/1.1\r\nHost: 127.0.0.1:8787\r\nX-Review-Token: abc",
        )
        .unwrap();
        assert_eq!(req.method, "GET");
        assert_eq!(req.path, "/api/claims");
        assert_eq!(req.param("scope"), Some("project:foo"));
        assert_eq!(req.param("state"), Some("quarantine"));
        assert_eq!(req.header("x-review-token"), Some("abc"));
        assert!(parse_head("nonsense").is_err());
        assert!(parse_head("GET http://evil.example/ HTTP/1.1").is_err());
    }

    #[test]
    fn query_is_decoded() {
        assert_eq!(percent_decode("project%3Afoo"), "project:foo");
        assert_eq!(percent_decode("a+b"), "a b");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
        assert_eq!(percent_decode("%D0%B4"), "\u{434}");
    }

    #[test]
    fn foreign_host_and_origin_are_refused() {
        let dir = TempDir::new();
        let mut store = Store::open(&dir.0).unwrap();
        let mut req = request("GET", "/", None, None);
        req.headers[0].1 = "evil.example:8787".to_string();
        assert_eq!(respond(&mut store, TOKEN, PORT, &req).status, 403);

        let mut req = request("GET", "/api/scopes", Some(TOKEN), None);
        req.headers
            .push(("origin".to_string(), "https://evil.example".to_string()));
        assert_eq!(respond(&mut store, TOKEN, PORT, &req).status, 403);

        let mut req = request("GET", "/api/scopes", Some(TOKEN), None);
        req.headers
            .push(("origin".to_string(), "http://localhost:8787".to_string()));
        assert_eq!(respond(&mut store, TOKEN, PORT, &req).status, 200);
    }

    #[test]
    fn api_needs_the_token_and_the_page_carries_it() {
        let dir = TempDir::new();
        let mut store = Store::open(&dir.0).unwrap();
        let resp = respond(&mut store, TOKEN, PORT, &request("GET", "/api/scopes", None, None));
        assert_eq!(resp.status, 403);
        let resp = respond(
            &mut store,
            TOKEN,
            PORT,
            &request("GET", "/api/scopes", Some("wrong"), None),
        );
        assert_eq!(resp.status, 403);
        let page = respond(&mut store, TOKEN, PORT, &request("GET", "/", None, None));
        assert_eq!(page.status, 200);
        let html = String::from_utf8(page.body).unwrap();
        assert!(html.contains(TOKEN));
        assert!(!html.contains("__TOKEN__"));
    }

    #[test]
    fn lift_and_retract_from_the_page() {
        let dir = TempDir::new();
        let mut store = Store::open(&dir.0).unwrap();
        let a = store
            .claim(agent(Some("s1".into()), None), "project:foo", "uses SQLite", None)
            .unwrap();
        let b = store
            .claim(agent(Some("s1".into()), None), "project:foo", "uses Postgres", None)
            .unwrap();

        let resp = respond(
            &mut store,
            TOKEN,
            PORT,
            &request(
                "GET",
                "/api/claims?scope=project%3Afoo&state=quarantine",
                Some(TOKEN),
                None,
            ),
        );
        assert_eq!(resp.status, 200);
        assert_eq!(body(&resp).as_array().unwrap().len(), 2);

        let lift = format!("{{\"ids\":[\"{}\",\"ev_missing\"],\"reason\":\"checked\"}}", a);
        let resp = respond(
            &mut store,
            TOKEN,
            PORT,
            &request("POST", "/api/lift", Some(TOKEN), Some(&lift)),
        );
        assert_eq!(resp.status, 200);
        let out = body(&resp);
        assert_eq!(out["done"].as_array().unwrap().len(), 1);
        assert_eq!(out["skipped"][0]["why"], "unknown id");
        assert_eq!(store.get(&a).unwrap().unwrap().trust, "trusted");

        let retract = format!("{{\"ids\":[\"{}\"]}}", b);
        let resp = respond(
            &mut store,
            TOKEN,
            PORT,
            &request("POST", "/api/retract", Some(TOKEN), Some(&retract)),
        );
        assert_eq!(resp.status, 200);
        assert!(store.get(&b).unwrap().unwrap().retracted);

        // A second pass changes nothing and says why.
        let resp = respond(
            &mut store,
            TOKEN,
            PORT,
            &request("POST", "/api/lift", Some(TOKEN), Some(&lift)),
        );
        assert_eq!(body(&resp)["skipped"][0]["why"], "already trusted");
        let resp = respond(
            &mut store,
            TOKEN,
            PORT,
            &request("POST", "/api/lift", Some(TOKEN), Some(&retract)),
        );
        assert_eq!(body(&resp)["skipped"][0]["why"], "already retracted");

        let scopes = body(&respond(
            &mut store,
            TOKEN,
            PORT,
            &request("GET", "/api/scopes", Some(TOKEN), None),
        ));
        assert_eq!(scopes[0]["scope"], "project:foo");
        assert_eq!(scopes[0]["quarantine"], 0);
        assert_eq!(scopes[0]["trusted"], 1);
        assert_eq!(scopes[0]["retracted"], 1);

        // The lift is recorded as the owner acting through the page.
        let ex = body(&respond(
            &mut store,
            TOKEN,
            PORT,
            &request("GET", &format!("/api/explain?id={}", a), Some(TOKEN), None),
        ));
        assert_eq!(ex["history"][0]["kind"], "lift");
        assert_eq!(ex["history"][0]["actor"], "human");
        assert_eq!(ex["history"][0]["reason"], "checked");
    }

    #[test]
    fn writes_need_json_and_post() {
        let dir = TempDir::new();
        let mut store = Store::open(&dir.0).unwrap();
        let mut req = request("POST", "/api/lift", Some(TOKEN), Some("{\"ids\":[\"x\"]}"));
        req.headers.retain(|(k, _)| k != "content-type");
        req.headers
            .push(("content-type".to_string(), "text/plain".to_string()));
        assert_eq!(respond(&mut store, TOKEN, PORT, &req).status, 400);
        let resp = respond(&mut store, TOKEN, PORT, &request("GET", "/api/lift", Some(TOKEN), None));
        assert_eq!(resp.status, 405);
        let resp = respond(
            &mut store,
            TOKEN,
            PORT,
            &request("POST", "/api/lift", Some(TOKEN), Some("{\"ids\":[]}")),
        );
        assert_eq!(resp.status, 400);
    }
}
