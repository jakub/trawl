// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Stateless HTTP transport (ADR-0072). Nothing on this listener extracts
//! a session cookie or falls through to the SPA.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header, uri::Authority};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use tokio::time::{Instant, timeout_at};
use trawl_client::HttpClient;
use trawl_mcp::TrawlServer;

use crate::error::ProxyError;
use crate::middleware::request_count::RequestCount;
use crate::routes::proxy::collect_body;
use crate::state::AppState;

mod summary;
use summary::{Envelope, Summary};

const BUSY: StatusCode = StatusCode::SERVICE_UNAVAILABLE;

#[derive(Clone)]
struct Listener {
    state: AppState,
    places: RequestCount,
}

pub fn router(state: AppState) -> Router {
    if !state.mcp().enabled {
        return Router::new();
    }
    Router::new()
        .route("/mcp", post(handle))
        .with_state(Listener {
            state,
            places: RequestCount::new(8),
        })
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let (scheme, token) = values.next()?.to_str().ok()?.split_once(' ')?;
    let token = token.trim_start_matches(' ');
    let core = token.trim_end_matches('=');
    (values.next().is_none()
        && scheme.eq_ignore_ascii_case("Bearer")
        && !core.is_empty()
        && core
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b)))
    .then_some(token)
}

// Check the authority before spending a caller's whoami allowance. rmcp
// independently enforces the configured list when handling the RPC.
fn allowed(headers: &HeaderMap, hosts: &[String]) -> bool {
    let mut values = headers.get_all(header::HOST).iter();
    let Some(raw) = values.next().and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let Ok(host) = raw.parse::<Authority>() else {
        return false;
    };
    if values.next().is_some()
        || raw.contains('@')
        || (raw.len() > host.host().len() && host.port_u16().is_none())
    {
        return false;
    }
    hosts.iter().any(|entry| {
        entry.parse::<Authority>().is_ok_and(|authority| {
            authority.host().eq_ignore_ascii_case(host.host())
                && authority
                    .port_u16()
                    .is_none_or(|p| Some(p) == host.port_u16())
        })
    })
}

async fn handle(State(listener): State<Listener>, request: Request) -> Response {
    let mut summary = Summary::new();
    let response = serve(&listener, request, &mut summary)
        .await
        .unwrap_or_else(IntoResponse::into_response);
    summary.finish(response).await
}

async fn serve(
    listener: &Listener,
    request: Request,
    summary: &mut Summary,
) -> Result<Response, StatusCode> {
    let state = &listener.state;
    let settings = state.mcp();
    let (mut parts, body) = request.into_parts();
    if parts.headers.contains_key(header::ORIGIN)
        || !allowed(&parts.headers, &settings.allowed_hosts)
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let token = bearer(&parts.headers)
        .ok_or(StatusCode::UNAUTHORIZED)?
        .to_owned();
    summary.key(&token);
    let place = listener.places.try_acquire().ok_or(BUSY)?;
    let global = state.requests().try_acquire().ok_or(BUSY)?;
    let deadline = Instant::now() + Duration::from_secs(settings.tool_timeout_secs);
    let limits = state.limits();
    let body = timeout_at(
        deadline.min(Instant::now() + limits.body_read_timeout),
        collect_body(&parts.headers, body, limits, state.body_budget()),
    )
    .await
    .map_err(|_| StatusCode::REQUEST_TIMEOUT)?
    .map_err(|error| match error {
        ProxyError::RequestTooLarge { .. } => StatusCode::PAYLOAD_TOO_LARGE,
        ProxyError::BodyBudgetFull => BUSY,
        _ => StatusCode::BAD_REQUEST,
    })?;
    // Reject duplicate method fields. Only an unambiguous tools/call
    // leaves the key check to the tool's own trawld requests.
    let rpc: Envelope = serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let tool = rpc.method == "tools/call";
    summary.request(&parts.headers, &rpc);
    let client = timeout_at(deadline, state.upstream_client())
        .await
        .map_err(|_| BUSY)?
        .map_err(|_| BUSY)?;
    if !tool {
        let url = format!(
            "{}/api/v1/whoami",
            state.upstream_url().trim_end_matches('/')
        );
        let response = timeout_at(deadline, client.get(url).bearer_auth(&token).send())
            .await
            .map_err(|_| BUSY)?
            .map_err(|_| BUSY)?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                return Err(StatusCode::UNAUTHORIZED);
            }
            _ => return Err(BUSY),
        }
    }
    let backend = HttpClient::with_client(state.upstream_url(), token, client);
    let zone = state.mcp_zone();
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_allowed_hosts(settings.allowed_hosts.clone())
        .with_allowed_origins(Vec::<String>::new())
        .enforce_origin_validation()
        .with_max_request_body_bytes(limits.request_body_bytes);
    let service = StreamableHttpService::new(
        move || Ok(TrawlServer::new(backend.clone(), zone).with_deadline(deadline)),
        Arc::new(LocalSessionManager::default()),
        config,
    );
    parts.headers.remove(header::AUTHORIZATION);
    parts.headers.remove(header::COOKIE);
    // rmcp requires both media types even when only JSON is returned.
    parts.headers.append(
        header::ACCEPT,
        HeaderValue::from_static("text/event-stream"),
    );
    // rmcp moves Parts into the spawned request context. A disconnect
    // cancels it asynchronously. Keep both places until that future drops.
    let admission = Arc::new((place, global));
    parts.extensions.insert(Arc::clone(&admission));
    let response = service.handle(Request::from_parts(parts, Body::from(body)));
    let reply = if tool {
        response.await
    } else {
        timeout_at(deadline, response).await.map_err(|_| BUSY)?
    };
    drop(admission);
    Ok(reply.map(Body::new))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ResolvedConfig;
    use crate::middleware::request_count::PROXY_MAX_REQUESTS;
    use tower::ServiceExt as _;
    use trawl_config::{WebConfig, WebMcpConfig};

    fn config() -> WebConfig {
        WebConfig {
            public_origins: vec!["http://localhost:8090".into()],
            mcp: WebMcpConfig {
                enabled: true,
                allowed_hosts: vec!["localhost".into()],
                bind_addr: Some("127.0.0.1:8091".into()),
                ..WebMcpConfig::default()
            },
            ..WebConfig::default()
        }
    }

    #[test]
    fn startup_parses_the_display_zone_before_binding() {
        let mut web = config();
        web.mcp.timezone = "+05:30".into();
        let resolved = ResolvedConfig::from_parsed(&web, None).unwrap();
        assert_eq!(resolved.mcp_zone, "+05:30".parse().unwrap());
        web.mcp.timezone = "not-a-zone".into();
        assert!(ResolvedConfig::from_parsed(&web, None).is_err());
    }

    #[tokio::test]
    async fn a_partial_mcp_post_occupies_the_last_shared_web_place() {
        let state =
            AppState::from_config(ResolvedConfig::from_parsed(&config(), None).unwrap()).unwrap();
        let count = state.requests();
        let _held: Vec<_> = (1..PROXY_MAX_REQUESTS)
            .map(|_| count.try_acquire().unwrap())
            .collect();
        let ui = crate::routes::build(state.clone());
        let request = || Request::get("/api/unknown").body(Body::empty()).unwrap();
        let partial =
            Body::from_stream(futures::stream::pending::<Result<String, std::io::Error>>());
        let post = Request::post("/mcp")
            .header(header::HOST, "localhost:8091")
            .header(header::AUTHORIZATION, "Bearer fixture")
            .body(partial)
            .unwrap();
        let mut pending = Box::pin(router(state.clone()).oneshot(post));
        assert!(futures::poll!(&mut pending).is_pending());
        assert_eq!(count.available(), 0);
        assert_eq!(ui.clone().oneshot(request()).await.unwrap().status(), BUSY);
        drop(pending);
        assert_eq!(count.available(), 1);
        assert_eq!(
            ui.oneshot(request()).await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
    }
}
