// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! trawl-web's MCP listener (ADR-0072), served in this process in front of
//! a real trawld: the listener itself ([`WebMcp`]), a streamable HTTP
//! client of either protocol era ([`HttpMcp`]), and a TLS proxy that sits
//! between the two and loses a reply trawld already sent ([`Proxy`]).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio_rustls::TlsAcceptor;
use tower::Service as _;
use trawl_web::config::ResolvedConfig;
use trawl_web::listener::{self, ConnectionTimeouts};
use trawl_web::state::AppState;

use crate::common::Server;
use crate::common::mcp::{DEADLINE, Era, Session};

/// The `Host` a caller presents, as a tunnel in front of the listener
/// would: the one entry of `[web.mcp] allowed_hosts`.
pub const HOST: &str = "mcp.trawl.test";

/// The deadline ADR-0072 gives a tool call by default.
pub const TOOL_TIMEOUT_SECS: u64 = 50;

const PROTOCOL_VERSION: &str = "MCP-Protocol-Version";

pub struct WebMcp {
    /// The `POST` target: plain HTTP, as trawl-web serves it.
    pub url: String,
    task: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}

impl WebMcp {
    pub async fn start(server: &Server, tool_timeout_secs: u64) -> Self {
        Self::start_at(&server.url, &server.cert_path, tool_timeout_secs).await
    }

    /// `upstream` is the `https` URL trawl-web takes for trawld's, and `ca`
    /// the PEM file it pins. The settings reach trawl-web the way an
    /// operator's do: a config file that `ResolvedConfig::load` reads.
    pub async fn start_at(upstream: &str, ca: &Path, tool_timeout_secs: u64) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the MCP listener");
        let addr = listener.local_addr().expect("the MCP listener's address");
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("trawld.toml");
        std::fs::write(
            &path,
            format!(
                "[server]\n\n\
                 [data]\npath = {data:?}\n\n\
                 [web]\nupstream_url = {upstream:?}\nupstream_ca_path = {ca:?}\n\
                 allow_insecure_cookies = true\npublic_origins = [\"http://127.0.0.1:8090\"]\n\n\
                 [web.mcp]\nenabled = true\nbind_addr = {bind:?}\nallowed_hosts = [{HOST:?}]\n\
                 tool_timeout_secs = {tool_timeout_secs}\ntimezone = \"UTC\"\n",
                data = dir.path().join("data").to_str().expect("utf-8 data path"),
                ca = ca.to_str().expect("utf-8 CA path"),
                bind = addr.to_string(),
            ),
        )
        .expect("write the trawl-web config");
        let config = ResolvedConfig::load(&path).expect("the trawl-web config resolves");
        let state = AppState::from_config(config).expect("the trawl-web state");
        let task = tokio::spawn(listener::serve(
            listener,
            trawl_web::mcp::router(state),
            ConnectionTimeouts::DEFAULT,
            std::future::pending(),
        ));
        Self {
            url: format!("http://{addr}/mcp"),
            task,
            _dir: dir,
        }
    }
}

impl Drop for WebMcp {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A streamable HTTP client that keeps nothing between requests but its
/// own request ids: each request is one `POST` with the caller's key, and
/// each answer is one JSON message.
pub struct HttpMcp {
    era: Era,
    url: String,
    token: String,
    http: reqwest::Client,
    next_id: u64,
    outputs: BTreeMap<String, jsonschema::Validator>,
}

impl HttpMcp {
    pub fn new(web: &WebMcp, token: &str, era: Era) -> Self {
        Self {
            era,
            url: web.url.clone(),
            token: token.to_owned(),
            http: reqwest::Client::builder()
                .no_proxy()
                .build()
                .expect("an HTTP client"),
            next_id: 1,
            outputs: BTreeMap::new(),
        }
    }

    /// `message` with the headers a client of this era sends. 2025-11-25
    /// names its version in every request after the handshake. 2026-07-28
    /// also repeats the method, and the tool or resource a request names,
    /// in headers, so a middlebox can route without reading the body.
    pub(super) fn post(&self, message: &Value) -> reqwest::RequestBuilder {
        let method = message["method"].as_str().expect("a method");
        let request = self
            .http
            .post(&self.url)
            .timeout(DEADLINE)
            .header(header::HOST, HOST)
            .bearer_auth(&self.token)
            .header(header::ACCEPT, "application/json, text/event-stream")
            .json(message);
        match self.era {
            Era::Initialize if method == "initialize" => request,
            Era::Initialize => request.header(PROTOCOL_VERSION, self.era.version()),
            Era::Discover => {
                let request = request
                    .header(PROTOCOL_VERSION, self.era.version())
                    .header("Mcp-Method", method);
                let named = match method {
                    "tools/call" => message["params"]["name"].as_str(),
                    "resources/read" => message["params"]["uri"].as_str(),
                    _ => None,
                };
                match named {
                    Some(name) => request.header("Mcp-Name", name),
                    None => request,
                }
            }
        }
    }
}

impl Session for HttpMcp {
    fn era(&self) -> Era {
        self.era
    }

    fn outputs(&mut self) -> &mut BTreeMap<String, jsonschema::Validator> {
        &mut self.outputs
    }

    async fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let mut params = params;
        if let Some(meta) = self.era.meta() {
            params
                .as_object_mut()
                .expect("params are an object")
                .insert("_meta".to_owned(), meta);
        }
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let response = self
            .post(&message)
            .send()
            .await
            .unwrap_or_else(|e| panic!("POST {method}: {e}"));
        let status = response.status();
        let content_type = response.headers().get(header::CONTENT_TYPE).cloned();
        let body = response
            .bytes()
            .await
            .unwrap_or_else(|e| panic!("{method}: HTTP {status}: reading the body: {e}"));
        let text = String::from_utf8_lossy(&body);
        // JSON responses are on and trawl-mcp sends no notification, so an
        // answer is never an event stream.
        assert_eq!(
            content_type.as_ref().and_then(|value| value.to_str().ok()),
            Some("application/json"),
            "{method}: HTTP {status}: {text}"
        );
        let answer: Value = serde_json::from_slice(&body)
            .unwrap_or_else(|e| panic!("{method}: HTTP {status}: not JSON ({e}): {text}"));
        assert_eq!(answer["jsonrpc"], "2.0", "{method}: HTTP {status}: {text}");
        assert_eq!(answer["id"], json!(id), "{method}: HTTP {status}: {text}");
        if answer.get("result").is_some() {
            assert_eq!(status, StatusCode::OK, "{method}: {text}");
        }
        answer
    }

    async fn notify(&mut self, method: &str, params: Value) {
        let message = json!({"jsonrpc": "2.0", "method": method, "params": params});
        let response = self
            .post(&message)
            .send()
            .await
            .unwrap_or_else(|e| panic!("POST {method}: {e}"));
        let status = response.status();
        let body = response
            .bytes()
            .await
            .unwrap_or_else(|e| panic!("{method}: HTTP {status}: reading the body: {e}"));
        assert_eq!(
            (status, body.len()),
            (StatusCode::ACCEPTED, 0),
            "{method}: a notification is accepted with no body: {}",
            String::from_utf8_lossy(&body)
        );
    }
}

/// How the proxy loses the reply to a create, once trawld has answered it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// Send nothing, and keep the connection open until trawl-web hangs up.
    Withhold,
    /// Close the connection in place of the reply.
    Drop,
}

/// One request the proxy sent on to trawld, and what trawld answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exchange {
    pub method: Method,
    pub path: String,
    pub status: StatusCode,
    /// The fault that kept this answer from trawl-web.
    pub lost: Option<Fault>,
}

impl Exchange {
    /// The id of the investigation this request creates
    /// (`PUT /api/v1/investigations/{id}`).
    pub fn created_id(&self) -> Option<&str> {
        created_id(&self.method, &self.path)
    }
}

fn created_id<'a>(method: &Method, path: &'a str) -> Option<&'a str> {
    let id = path.strip_prefix("/api/v1/investigations/")?;
    (method == Method::PUT && !id.contains('/')).then_some(id)
}

struct Relay {
    upstream: String,
    client: reqwest::Client,
    fault: Mutex<Option<Fault>>,
    received_paths: Mutex<Vec<String>>,
    answered: watch::Sender<Vec<Exchange>>,
}

/// Marks the response of a request whose connection closes without one.
#[derive(Clone)]
struct Dropped;

/// A TLS proxy trawl-web takes for trawld. It sends every request on to the
/// real trawld, waits for the whole answer and records it, and only then
/// relays it, or loses it. It buffers each answer, so it carries no stream.
pub struct Proxy {
    /// What trawl-web's `upstream_url` is set to.
    pub url: String,
    /// The proxy's own certificate, which trawl-web pins.
    pub cert_path: PathBuf,
    relay: Arc<Relay>,
    task: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}

impl Proxy {
    pub async fn start(server: &Server) -> Self {
        let rcgen::CertifiedKey { cert, signing_key } = rcgen::generate_simple_self_signed(vec![
            "localhost".to_owned(),
            "127.0.0.1".to_owned(),
        ])
        .expect("self-signed pair");
        let dir = tempfile::tempdir().expect("tempdir");
        let cert_path = dir.path().join("proxy.pem");
        std::fs::write(&cert_path, cert.pem()).expect("write the proxy certificate");
        let key = rustls_pki_types::PrivatePkcs8KeyDer::from(signing_key.serialize_der());
        let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("TLS versions")
        .with_no_client_auth()
        .with_single_cert(vec![cert.der().clone()], key.into())
        .expect("the proxy certificate");
        let acceptor = TlsAcceptor::from(Arc::new(tls));

        let pem = std::fs::read(&server.cert_path).expect("read trawld's certificate");
        let roots = reqwest::Certificate::from_pem_bundle(&pem).expect("trawld's certificate");
        let relay = Arc::new(Relay {
            upstream: server.url.clone(),
            client: reqwest::Client::builder()
                .tls_certs_only(roots)
                .no_proxy()
                .build()
                .expect("the client that reaches trawld"),
            fault: Mutex::new(None),
            received_paths: Mutex::new(Vec::new()),
            answered: watch::Sender::new(Vec::new()),
        });
        let router = Router::new()
            .fallback(relay_one)
            .with_state(Arc::clone(&relay));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the proxy");
        let url = format!("https://{}", listener.local_addr().expect("proxy addr"));
        let task = tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let (acceptor, router) = (acceptor.clone(), router.clone());
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let service = hyper::service::service_fn(
                        move |request: Request<hyper::body::Incoming>| {
                            let mut router = router.clone();
                            async move {
                                let response = router
                                    .call(request)
                                    .await
                                    .unwrap_or_else(|never| match never {});
                                // hyper answers a failed service by closing
                                // the connection, with nothing written.
                                if response.extensions().get::<Dropped>().is_some() {
                                    return Err(std::io::Error::other(
                                        "the proxy drops this reply",
                                    ));
                                }
                                Ok(response)
                            }
                        },
                    );
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(tls), service)
                        .await;
                });
            }
        });
        Self {
            url,
            cert_path,
            relay,
            task,
            _dir: dir,
        }
    }

    /// Lose the reply to the next create, and to no request after it.
    pub fn lose_next_create(&self, fault: Fault) {
        *self.relay.fault.lock().unwrap() = Some(fault);
    }

    /// Request paths in arrival order, including attempts still awaiting a reply.
    pub fn paths(&self) -> Vec<String> {
        self.relay.received_paths.lock().unwrap().clone()
    }

    /// The creates trawld has answered, in the order it answered them.
    pub fn creates(&self) -> Vec<Exchange> {
        creates(&self.relay.answered.borrow())
    }

    /// Wait until trawld has answered more than `earlier` creates, and
    /// return the first one past them.
    pub async fn create_after(&self, earlier: usize) -> Exchange {
        let mut answered = self.relay.answered.subscribe();
        let seen = tokio::time::timeout(
            DEADLINE,
            answered.wait_for(|seen| creates(seen).len() > earlier),
        )
        .await
        .unwrap_or_else(|elapsed| panic!("trawld answered no create past {earlier}: {elapsed}"))
        .expect("the proxy is running");
        creates(&seen).swap_remove(earlier)
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn creates(seen: &[Exchange]) -> Vec<Exchange> {
    seen.iter()
        .filter(|exchange| exchange.created_id().is_some())
        .cloned()
        .collect()
}

async fn relay_one(State(relay): State<Arc<Relay>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    // The caller can abandon a request at any await, even before the body arrives.
    relay
        .received_paths
        .lock()
        .unwrap()
        .push(parts.uri.path().to_owned());
    let body = axum::body::to_bytes(body, usize::MAX)
        .await
        .expect("the request body");
    let lost = created_id(&parts.method, parts.uri.path())
        .and_then(|_| relay.fault.lock().unwrap().take());
    // trawl-web hangs up on a reply it has stopped waiting for, and that
    // drops this handler. The exchange with trawld runs on its own task,
    // so trawld's answer is recorded whenever it comes.
    let (status, headers, body) =
        tokio::spawn(async move { relay.exchange(parts, body, lost).await })
            .await
            .expect("the exchange with trawld");
    match lost {
        None => (status, headers, body).into_response(),
        Some(Fault::Withhold) => std::future::pending().await,
        Some(Fault::Drop) => {
            let mut response = Response::default();
            response.extensions_mut().insert(Dropped);
            response
        }
    }
}

impl Relay {
    async fn exchange(
        &self,
        parts: Parts,
        body: Bytes,
        lost: Option<Fault>,
    ) -> (StatusCode, HeaderMap, Bytes) {
        let target = parts
            .uri
            .path_and_query()
            .map_or("/", |target| target.as_str());
        let mut headers = parts.headers;
        for framing in [
            header::HOST,
            header::CONTENT_LENGTH,
            header::CONNECTION,
            header::TRANSFER_ENCODING,
        ] {
            headers.remove(framing);
        }
        let response = self
            .client
            .request(parts.method.clone(), format!("{}{target}", self.upstream))
            .headers(headers)
            .body(body)
            .send()
            .await
            .expect("trawld answers the proxy");
        let status = response.status();
        let mut headers = response.headers().clone();
        for framing in [
            header::CONTENT_LENGTH,
            header::CONNECTION,
            header::TRANSFER_ENCODING,
        ] {
            headers.remove(framing);
        }
        let body = response.bytes().await.expect("trawld's whole answer");
        self.answered.send_modify(|seen| {
            seen.push(Exchange {
                method: parts.method,
                path: parts.uri.path().to_owned(),
                status,
                lost,
            });
        });
        (status, headers, body)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn proxy_counts_an_abandoned_request_without_an_answer() {
    use futures::FutureExt as _;

    let server = Server::start(false).await;
    let proxy = Proxy::start(&server).await;
    let pending = futures::stream::pending::<std::io::Result<Bytes>>();
    let request = Request::builder()
        .uri("/api/v1/skills")
        .body(axum::body::Body::from_stream(pending))
        .unwrap();
    // Poll once and drop the handler while it is still waiting for the body.
    let handler = relay_one(State(Arc::clone(&proxy.relay)), request);
    assert!(handler.now_or_never().is_none());
    assert!(proxy.relay.answered.borrow().is_empty());
    assert_eq!(proxy.paths(), ["/api/v1/skills"]);
    server.stop().await;
}
