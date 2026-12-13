// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Fixtures for the MCP listener tests (ADR-0072): a recording stand-in
//! for trawld behind real TLS, the production serving function over the
//! MCP router and the UI router of one `AppState`, and a hand-written
//! HTTP/1.1 client that can stop in the middle of a request.

#![allow(dead_code, reason = "each test module uses a subset of these fixtures")]

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::{JoinHandle, JoinSet};
use trawl_web::config::ResolvedConfig;
use trawl_web::listener::{ConnectionTimeouts, serve};
use trawl_web::state::AppState;

use crate::mcp_fixtures;
use crate::test_support::{TestCa, TlsFront};

/// The one `Host` the fixture listener is configured to accept.
pub const HOST: &str = "mcp.trawl.test";

/// The UI listener's one public origin, which a login must come from.
pub const PUBLIC_ORIGIN: &str = "https://trawl.example.com";

/// Added to a deadline before a case calls the server late: a failure
/// deadline for a loaded machine, never an ordering.
pub const SLACK: Duration = Duration::from_secs(10);

/// The MCP calls trawl-web admits at once (ADR-0072).
pub const PLACES: usize = 8;

pub const INVESTIGATION_ID: &str = mcp_fixtures::INVESTIGATION_ID;

/// Key prefixes the default upstream script knows. Every other
/// well-formed key is a valid one.
pub const ALICE: &str = "Al1ceKey";
pub const BOB: &str = "B0bsKey0";
/// The key the saturation probe uses: no script holds its requests.
pub const PROBE: &str = "Pr0beKey";
/// trawld answers this key's `whoami` 401.
pub const REVOKED: &str = "Rev0ked0";
/// trawld answers this key's `whoami` 403.
pub const UNGRANTED: &str = "Ungrant0";

/// A synthetic fleet key: `flt_`, the eight-character public prefix, and
/// 35 more characters standing for the secret part.
pub fn key(prefix: &str) -> String {
    assert_eq!(prefix.len(), 8, "a fleet key prefix is eight characters");
    format!("flt_{prefix}{}", "x".repeat(35))
}

pub fn prefix_of(token: &str) -> Option<&str> {
    token.strip_prefix("flt_")?.get(..8)
}

/// The least a deadline-driven answer may take from the client's clock,
/// which starts a little before the server's: an answer much sooner is a
/// refusal, not a deadline.
pub fn no_sooner_than(deadline: Duration) -> Duration {
    deadline.mul_f32(0.8)
}

pub async fn eventually(what: &str, mut holds: impl FnMut() -> bool) {
    let deadline = Instant::now() + SLACK;
    while !holds() {
        assert!(Instant::now() < deadline, "never happened: {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// One request the upstream read whole.
#[derive(Debug, Clone)]
pub struct Seen {
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    pub bearer: Option<String>,
    pub cookie: bool,
    pub body: Vec<u8>,
}

impl Seen {
    pub fn line(&self) -> String {
        format!("{} {}", self.method, self.path)
    }

    /// Whether trawld would change stored state for this request, were
    /// it to run it.
    pub fn mutates(&self) -> bool {
        self.method != "GET"
    }

    pub fn prefix(&self) -> Option<&str> {
        self.bearer.as_deref().and_then(prefix_of)
    }
}

/// What the upstream does once it has read a whole request.
#[derive(Debug)]
pub enum Answer {
    Json(u16, Value),
    /// A body that is not trawld's envelope, as a gateway in between
    /// sends.
    Html(u16, &'static str),
    /// Close the connection without a byte of response.
    Close,
    /// Never answer. The connection stays open until the caller gives up
    /// on it.
    Stall,
    /// Wait for one permit of the upstream's gate, then answer.
    Held(Box<Self>),
}

/// trawld's error body for `code`, one of `trawl_api::ErrorCode`'s names.
pub fn refuse(status: u16, code: &str, message: &str) -> Answer {
    Answer::Json(status, json!({"error": {"code": code, "message": message}}))
}

pub fn whoami(seen: &Seen) -> Answer {
    match seen.prefix() {
        Some(REVOKED) | None => refuse(401, "auth_error", "invalid or missing API key"),
        Some(UNGRANTED) => refuse(403, "forbidden", "insufficient permissions"),
        // One permission, so a UI login is accepted, and none that makes
        // `orient` read more than its four fixed requests.
        Some(prefix) => Answer::Json(
            200,
            json!({
                "prefix": prefix,
                "name": format!("key-{prefix}"),
                "kind": "service",
                "roles": ["agent"],
                "permissions": ["validate"],
            }),
        ),
    }
}

fn typed(body: &impl serde::Serialize) -> Value {
    serde_json::to_value(body).expect("a fixture serializes")
}

/// trawld as the tests need it: `whoami` by the key's prefix, the reads
/// `orient` makes, and an empty investigation list.
pub fn trawld(seen: &Seen) -> Answer {
    match (seen.method.as_str(), seen.path.as_str()) {
        ("GET", "/api/v1/whoami") => whoami(seen),
        ("GET", "/api/v1/capabilities") => {
            Answer::Json(200, typed(&mcp_fixtures::capabilities(None)))
        }
        ("GET", "/api/v1/health") => Answer::Json(200, typed(&mcp_fixtures::health())),
        ("GET", "/api/v1/schema/services") => {
            Answer::Json(200, json!({"services": [], "cached": true}))
        }
        ("GET", "/api/v1/investigations") => Answer::Json(200, json!({"investigations": []})),
        _ => refuse(404, "not_found", "the test upstream has no such route"),
    }
}

type Script = dyn Fn(&Seen) -> Answer + Send + Sync;

struct Shared {
    script: Box<Script>,
    seen: Mutex<Vec<Seen>>,
    gate: Semaphore,
    held: AtomicUsize,
    abandoned: AtomicUsize,
}

/// A stand-in for trawld that records every request it read whole, in
/// the order they completed, and answers each as its script says.
pub struct Upstream {
    front: Option<TlsFront>,
    ca: Arc<TestCa>,
    url: String,
    shared: Arc<Shared>,
    accept: JoinHandle<()>,
}

impl Upstream {
    pub async fn start(script: impl Fn(&Seen) -> Answer + Send + Sync + 'static) -> Self {
        let plain = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the upstream");
        let front = TlsFront::start(plain.local_addr().expect("the upstream address")).await;
        let shared = Arc::new(Shared {
            script: Box::new(script),
            seen: Mutex::default(),
            gate: Semaphore::new(0),
            held: AtomicUsize::new(0),
            abandoned: AtomicUsize::new(0),
        });
        let answering = Arc::clone(&shared);
        let accept = tokio::spawn(async move {
            // The answers belong to this task, so aborting it ends every
            // open connection too.
            let mut answers = JoinSet::new();
            while let Ok((stream, _)) = plain.accept().await {
                while answers.try_join_next().is_some() {}
                answers.spawn(answer(stream, Arc::clone(&answering)));
            }
        });
        Self {
            ca: Arc::clone(front.ca()),
            url: front.url(),
            front: Some(front),
            shared,
            accept,
        }
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn ca_path(&self) -> &Path {
        self.ca.path()
    }

    pub fn seen(&self) -> Vec<Seen> {
        self.shared.seen.lock().expect("the upstream log").clone()
    }

    pub fn lines(&self) -> Vec<String> {
        self.seen().iter().map(Seen::line).collect()
    }

    pub fn mutations(&self) -> Vec<String> {
        self.seen()
            .iter()
            .filter(|seen| seen.mutates())
            .map(Seen::line)
            .collect()
    }

    /// Requests waiting at the gate now.
    pub fn held(&self) -> usize {
        self.shared.held.load(Ordering::SeqCst)
    }

    /// Held or stalled requests whose caller closed the connection
    /// before any answer.
    pub fn abandoned(&self) -> usize {
        self.shared.abandoned.load(Ordering::SeqCst)
    }

    /// Let `n` held requests through.
    pub fn release(&self, n: usize) {
        self.shared.gate.add_permits(n);
    }

    pub async fn wait_for_held(&self, n: usize) {
        eventually(&format!("{n} requests held at the upstream"), || {
            self.held() == n
        })
        .await;
    }

    pub async fn wait_for_abandoned(&self, n: usize) {
        eventually(&format!("{n} upstream requests abandoned"), || {
            self.abandoned() == n
        })
        .await;
    }

    /// Stop listening, so every later connection is refused.
    pub async fn go_dark(&mut self) {
        let front = self.front.take().expect("the upstream is still up");
        let port = front.port();
        drop(front);
        self.accept.abort();
        let deadline = Instant::now() + SLACK;
        while TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
            assert!(Instant::now() < deadline, "the upstream still accepts");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

impl Drop for Upstream {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

async fn read_request(stream: &mut TcpStream) -> Option<Seen> {
    let mut raw = Vec::new();
    let head_end = loop {
        if let Some(at) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
        let mut buf = [0_u8; 4096];
        match stream.read(&mut buf).await {
            Ok(0) | Err(_) => return None,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
        }
    };
    let head = String::from_utf8_lossy(&raw[..head_end]).into_owned();
    let mut lines = head.lines();
    let mut request_line = lines.next()?.split_whitespace();
    let method = request_line.next()?.to_owned();
    let target = request_line.next()?;
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path.to_owned(), Some(query.to_owned())),
        None => (target.to_owned(), None),
    };
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    let header = |name: &str| {
        headers
            .iter()
            .find(|(held, _)| held == name)
            .map(|(_, value)| value.as_str())
    };
    let length: usize = header("content-length")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let mut body = raw[head_end..].to_vec();
    while body.len() < length {
        let mut buf = [0_u8; 4096];
        match stream.read(&mut buf).await {
            Ok(0) | Err(_) => return None,
            Ok(n) => body.extend_from_slice(&buf[..n]),
        }
    }
    Some(Seen {
        method,
        path,
        query,
        bearer: header("authorization")
            .and_then(|value| value.strip_prefix("Bearer "))
            .map(str::to_owned),
        cookie: header("cookie").is_some(),
        body,
    })
}

/// Resolves when the peer closes or the connection fails.
async fn peer_gone(stream: &mut TcpStream) {
    let mut buf = [0_u8; 64];
    while matches!(stream.read(&mut buf).await, Ok(n) if n > 0) {}
}

async fn respond(stream: &mut TcpStream, status: u16, content_type: &str, body: &str) {
    let diagnostics = match status {
        503 => "x-request-id: req-busy\r\nretry-after: 7\r\n",
        504 => "x-request-id: req-timeout\r\n",
        _ => "",
    };
    let response = format!(
        "HTTP/1.1 {status} Scripted\r\ncontent-type: {content_type}\r\n\
         {diagnostics}content-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

async fn answer(mut stream: TcpStream, shared: Arc<Shared>) {
    let Some(request) = read_request(&mut stream).await else {
        return;
    };
    let mut answer = (shared.script)(&request);
    shared.seen.lock().expect("the upstream log").push(request);
    loop {
        answer = match answer {
            Answer::Json(status, body) => {
                return respond(&mut stream, status, "application/json", &body.to_string()).await;
            }
            Answer::Html(status, body) => {
                return respond(&mut stream, status, "text/html", body).await;
            }
            Answer::Close => return,
            Answer::Stall => {
                peer_gone(&mut stream).await;
                shared.abandoned.fetch_add(1, Ordering::SeqCst);
                return;
            }
            Answer::Held(next) => {
                shared.held.fetch_add(1, Ordering::SeqCst);
                let released = tokio::select! {
                    permit = shared.gate.acquire() => {
                        permit.expect("the gate stays open").forget();
                        true
                    }
                    () = peer_gone(&mut stream) => false,
                };
                shared.held.fetch_sub(1, Ordering::SeqCst);
                if !released {
                    shared.abandoned.fetch_add(1, Ordering::SeqCst);
                    return;
                }
                *next
            }
        };
    }
}

/// What a test changes about the listener under test.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub tool_timeout_secs: u64,
    /// `[server] max_request_body_bytes`; the default when `None`.
    pub max_request_body_bytes: Option<usize>,
    /// Shrinks the proxy's body read deadline, which no setting carries.
    pub body_read_timeout: Option<Duration>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            tool_timeout_secs: 30,
            max_request_body_bytes: None,
            body_read_timeout: None,
        }
    }
}

/// A `trawld.toml` with `[web.mcp]` enabled on a free loopback port.
pub fn config_toml(dir: &Path, upstream: &Upstream, options: Options) -> String {
    let body_cap = options
        .max_request_body_bytes
        .map_or_else(String::new, |bytes| {
            format!("max_request_body_bytes = {bytes}\n")
        });
    // A TOML basic string, which a Rust string's debug form is for the
    // paths a temporary directory has.
    let quoted = |path: &Path| format!("{:?}", path.to_str().expect("a UTF-8 path"));
    format!(
        "[server]\n{body_cap}[data]\npath = {data}\n\
         [web]\nbind_addr = \"127.0.0.1:0\"\nupstream_url = {url:?}\n\
         upstream_ca_path = {ca}\npublic_origins = [{PUBLIC_ORIGIN:?}]\n\
         [web.mcp]\nenabled = true\nbind_addr = \"127.0.0.1:0\"\n\
         allowed_hosts = [{HOST:?}]\ntool_timeout_secs = {timeout}\n",
        data = quoted(&dir.join("data")),
        url = upstream.url(),
        ca = quoted(upstream.ca_path()),
        timeout = options.tool_timeout_secs,
    )
}

pub fn write_config(dir: &Path, upstream: &Upstream, options: Options) -> PathBuf {
    let path = dir.join("trawld.toml");
    std::fs::write(&path, config_toml(dir, upstream, options)).expect("write trawld.toml");
    path
}

/// The MCP listener and the UI listener of one `AppState`, each through
/// the production serving function, over a scripted upstream.
pub struct Mcp {
    /// The MCP listener.
    pub addr: SocketAddr,
    pub router: axum::Router,
    /// The main listener, which shares the MCP listener's request count.
    pub ui: SocketAddr,
    pub upstream: Upstream,
    tasks: Vec<JoinHandle<()>>,
    _dir: tempfile::TempDir,
}

impl Mcp {
    pub async fn start(script: impl Fn(&Seen) -> Answer + Send + Sync + 'static) -> Self {
        Self::start_with(Options::default(), script).await
    }

    pub async fn start_with(
        options: Options,
        script: impl Fn(&Seen) -> Answer + Send + Sync + 'static,
    ) -> Self {
        let upstream = Upstream::start(script).await;
        let dir = tempfile::tempdir().expect("a config directory");
        let config = write_config(dir.path(), &upstream, options);
        let mut resolved = ResolvedConfig::load(&config).expect("the fixture config resolves");
        if let Some(deadline) = options.body_read_timeout {
            resolved.limits.body_read_timeout = deadline;
        }
        let state = AppState::from_config(resolved).expect("the fixture state builds");
        let router = trawl_web::mcp::router(state.clone());
        let (addr, mcp) = listen(router.clone()).await;
        let (ui, main) = listen(trawl_web::routes::build(state)).await;
        Self {
            addr,
            router,
            ui,
            upstream,
            tasks: vec![mcp, main],
            _dir: dir,
        }
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

async fn listen(router: axum::Router) -> (SocketAddr, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind a loopback port");
    let addr = listener.local_addr().expect("the bound address");
    let task = tokio::spawn(serve(
        listener,
        router,
        ConnectionTimeouts::DEFAULT,
        std::future::pending(),
    ));
    (addr, task)
}

/// One HTTP/1.1 request, written by hand so a test controls every header
/// and how much of the body is sent.
#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    chunked: bool,
}

impl Request {
    /// A request for [`HOST`] that asks the server to close afterwards.
    pub fn new(method: &str, path: &str) -> Self {
        Self {
            method: method.to_owned(),
            path: path.to_owned(),
            headers: vec![
                ("host".to_owned(), HOST.to_owned()),
                ("connection".to_owned(), "close".to_owned()),
            ],
            body: Vec::new(),
            chunked: false,
        }
    }

    /// Set `name`, replacing any value it had.
    #[must_use]
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers
            .retain(|(held, _)| !held.eq_ignore_ascii_case(name));
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }

    #[must_use]
    pub fn without(mut self, name: &str) -> Self {
        self.headers
            .retain(|(held, _)| !held.eq_ignore_ascii_case(name));
        self
    }

    #[must_use]
    pub fn bearer(self, token: &str) -> Self {
        self.header("authorization", &format!("Bearer {token}"))
    }

    #[must_use]
    pub fn body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = body.into();
        self
    }

    #[must_use]
    pub fn at(mut self, path: &str) -> Self {
        path.clone_into(&mut self.path);
        self
    }

    /// Send the body as one chunk, with no `Content-Length`.
    #[must_use]
    pub fn chunked(mut self) -> Self {
        self.chunked = true;
        self
    }

    fn head(&self) -> Vec<u8> {
        let mut head = format!("{} {} HTTP/1.1\r\n", self.method, self.path);
        for (name, value) in &self.headers {
            let _ = write!(head, "{name}: {value}\r\n");
        }
        if self.chunked {
            head.push_str("transfer-encoding: chunked\r\n");
        } else if self.method == "POST" || !self.body.is_empty() {
            let _ = write!(head, "content-length: {}\r\n", self.body.len());
        }
        head.push_str("\r\n");
        head.into_bytes()
    }

    fn framed_body(&self) -> Vec<u8> {
        if !self.chunked {
            return self.body.clone();
        }
        let mut framed = format!("{:x}\r\n", self.body.len()).into_bytes();
        framed.extend_from_slice(&self.body);
        framed.extend_from_slice(b"\r\n0\r\n\r\n");
        framed
    }
}

#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(held, _)| held.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn is_json(&self) -> bool {
        self.header("content-type")
            .is_some_and(|value| value.starts_with("application/json"))
    }

    pub fn json(&self) -> Value {
        assert!(self.is_json(), "not a JSON response: {self:?}");
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|error| panic!("the body is not JSON ({error}): {}", self.text()))
    }
}

/// Connect and write the head and the first `sent` body bytes of
/// `request`, whose head declares the whole body.
pub async fn open_partial(addr: SocketAddr, request: &Request, sent: usize) -> TcpStream {
    let mut stream = TcpStream::connect(addr)
        .await
        .expect("connect to the listener");
    let mut bytes = request.head();
    bytes.extend_from_slice(&request.framed_body()[..sent]);
    stream.write_all(&bytes).await.expect("write the request");
    stream
}

/// Connect and write all of `request`, without reading the answer.
pub async fn open(addr: SocketAddr, request: &Request) -> TcpStream {
    open_partial(addr, request, request.framed_body().len()).await
}

/// Write the body bytes of `request` after the first `sent`.
pub async fn complete(stream: &mut TcpStream, request: &Request, sent: usize) {
    stream
        .write_all(&request.framed_body()[sent..])
        .await
        .expect("write the rest of the body");
}

/// The status line and headers of a response, with an empty body.
fn parse_head(head: &[u8]) -> Option<Response> {
    let text = String::from_utf8_lossy(head).into_owned();
    let mut lines = text.lines();
    let status = lines.next()?.split_whitespace().nth(1)?.parse().ok()?;
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))
        .collect();
    Some(Response {
        status,
        headers,
        body: Vec::new(),
    })
}

/// Read one response: through its declared length, or to the close when
/// it declares none. `None` when the server closed without a whole head.
pub async fn try_finish(stream: &mut TcpStream) -> Option<Response> {
    let mut raw = Vec::new();
    let mut buf = [0_u8; 8192];
    let body_at = loop {
        if let Some(at) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
        match stream.read(&mut buf).await {
            Ok(0) | Err(_) => return None,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
        }
    };
    let mut response = parse_head(&raw[..body_at])?;
    let declared: Option<usize> = response
        .header("content-length")
        .and_then(|value| value.parse().ok());
    while declared.is_none_or(|length| raw.len() - body_at < length) {
        match stream.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
        }
    }
    response.body = raw[body_at..].to_vec();
    Some(response)
}

pub async fn finish(mut stream: TcpStream) -> Response {
    try_finish(&mut stream)
        .await
        .expect("the server closed without a response")
}

pub async fn send(addr: SocketAddr, request: &Request) -> Response {
    finish(open(addr, request).await).await
}

/// [`send`] on its own task, for a call the upstream holds.
pub fn send_detached(addr: SocketAddr, request: &Request) -> JoinHandle<Response> {
    let request = request.clone();
    tokio::spawn(async move { send(addr, &request).await })
}

/// The two protocol eras a stateless server answers (ADR-0072).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Era {
    /// The `initialize` handshake's revisions: the version travels in a
    /// header alone.
    Initialize,
    /// 2026-07-28: every request names its version in `_meta` and
    /// repeats its method, and its tool or resource, in headers.
    Discover,
}

impl Era {
    pub const ALL: [Self; 2] = [Self::Initialize, Self::Discover];

    pub fn version(self) -> &'static str {
        match self {
            Self::Initialize => "2025-11-25",
            Self::Discover => "2026-07-28",
        }
    }

    /// `POST /mcp` carrying one JSON-RPC request the way a client of
    /// this era sends it, without an `Authorization` header.
    pub fn rpc(self, method: &str, mut params: Value) -> Request {
        let mut request = Request::new("POST", "/mcp")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", self.version());
        if self == Self::Discover {
            request = request.header("mcp-method", method);
            let named = ["name", "uri"]
                .into_iter()
                .find_map(|key| params.get(key).and_then(Value::as_str));
            if let Some(name) = named {
                request = request.header("mcp-name", name);
            }
            params["_meta"] = json!({
                "io.modelcontextprotocol/protocolVersion": self.version(),
                "io.modelcontextprotocol/clientCapabilities": {},
                "io.modelcontextprotocol/clientInfo": {"name": "mcp-listener-test", "version": "0"},
            });
        }
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        request.body(body.to_string())
    }

    /// The request a client of this era opens with.
    pub fn opening(self) -> Request {
        match self {
            Self::Initialize => self.rpc(
                "initialize",
                json!({
                    "protocolVersion": self.version(),
                    "capabilities": {},
                    "clientInfo": {"name": "mcp-listener-test", "version": "0"},
                }),
            ),
            Self::Discover => self.rpc("server/discover", json!({})),
        }
    }

    pub fn call(self, tool: &str, arguments: Value) -> Request {
        let mut params = serde_json::Map::new();
        params.insert("name".to_owned(), Value::from(tool));
        params.insert("arguments".to_owned(), arguments);
        self.rpc("tools/call", Value::Object(params))
    }
}

/// A `tools/call` answer: its one text block and whether it is an error.
#[derive(Debug)]
pub struct ToolReply {
    pub is_error: bool,
    pub text: String,
    pub raw: Value,
}

/// The tool result in `response`, which must be a 200 JSON answer that
/// is not a protocol error.
pub fn tool_reply(response: &Response) -> ToolReply {
    assert_eq!(response.status, 200, "{}", response.text());
    let raw = response.json();
    assert!(raw.get("error").is_none(), "a protocol error: {raw}");
    let result = &raw["result"];
    let text = result["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("no text block: {raw}"))
        .to_owned();
    ToolReply {
        is_error: result["isError"] == json!(true),
        text,
        raw,
    }
}

/// Whether tool error text says a write's outcome is not known.
pub fn says_outcome_unknown(text: &str) -> bool {
    let text = text.to_lowercase();
    ["unknown outcome", "outcome is unknown", "outcome unknown"]
        .iter()
        .any(|wording| text.contains(wording))
}

/// `reply` is the error ADR-0072 asks for when a write to investigation
/// `id` may or may not have happened: it says the outcome is unknown,
/// names the board, and gives the read to make before any retry.
pub fn assert_unknown_write(reply: &ToolReply, id: &str) {
    let text = &reply.text;
    assert!(reply.is_error, "an unknown outcome is an error: {text}");
    assert!(says_outcome_unknown(text), "no unknown outcome: {text}");
    assert!(
        text.contains(&format!("investigation action=read id={id} ")),
        "no read of the board named: {text}"
    );
    assert!(
        text.to_lowercase().contains("before retrying"),
        "no advice to read before retrying: {text}"
    );
}

/// Sign in to the UI listener with `token` and return the session
/// cookie pair, `name=value`.
pub async fn login(mcp: &Mcp, token: &str) -> String {
    let request = Request::new("POST", "/api/auth/login")
        .header("origin", PUBLIC_ORIGIN)
        .header("content-type", "application/json")
        .body(json!({"api_key": token}).to_string());
    let response = send(mcp.ui, &request).await;
    assert_eq!(response.status, 200, "login: {}", response.text());
    response
        .header("set-cookie")
        .and_then(|cookie| cookie.split(';').next())
        .expect("a session cookie")
        .to_owned()
}

/// An ordinary UI request: a signed-in read the proxy forwards to
/// trawld. Returns its status.
pub async fn ui_read(mcp: &Mcp, cookie: &str) -> u16 {
    let request = Request::new("GET", "/api/v1/investigations").header("cookie", cookie);
    send(mcp.ui, &request).await.status
}

/// Ask the MCP listener for a place with a key no script holds: 200
/// when it had one, 503 when all are taken.
pub async fn probe(mcp: &Mcp) -> u16 {
    let request = Era::Initialize
        .rpc("tools/list", json!({}))
        .bearer(&key(PROBE));
    tokio::time::timeout(SLACK, send(mcp.addr, &request))
        .await
        .expect("the probe is answered at once")
        .status
}

/// Probe until the listener answers `wanted`.
pub async fn until_probe(mcp: &Mcp, wanted: u16, what: &str) {
    let deadline = Instant::now() + SLACK;
    loop {
        let status = probe(mcp).await;
        if status == wanted {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{what}: the probe still answers {status}, not {wanted}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
