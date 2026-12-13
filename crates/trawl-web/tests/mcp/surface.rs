// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the MCP listener answers at all (ADR-0072): `POST /mcp` for an
//! allowed `Host` and no `Origin`, with a body under the server's cap.

use serde_json::json;

use crate::support::{
    ALICE, Era, HOST, Mcp, Options, PUBLIC_ORIGIN, Request, SLACK, finish, key, open_partial, send,
    tool_reply, trawld,
};

fn list_call(era: Era) -> Request {
    era.call("investigation", json!({"action": "list"}))
        .bearer(&key(ALICE))
}

fn tools_list(era: Era) -> Request {
    era.rpc("tools/list", json!({})).bearer(&key(ALICE))
}

async fn assert_recorder_sees_discovery(mcp: &Mcp) {
    let before = mcp.upstream.seen().len();
    let served = send(mcp.addr, &tools_list(Era::Initialize)).await;
    assert_eq!(served.status, 200, "{}", served.text());
    assert_eq!(mcp.upstream.lines()[before..], ["GET /api/v1/whoami"]);
}

/// A discovery request and a tool call, each otherwise servable.
fn both_kinds() -> [Request; 2] {
    [tools_list(Era::Initialize), list_call(Era::Initialize)]
}

#[tokio::test]
async fn a_request_with_any_origin_header_gets_403() {
    let mcp = Mcp::start(trawld).await;
    let origins = [
        PUBLIC_ORIGIN.to_owned(),
        format!("http://{HOST}"),
        format!("http://{}", mcp.addr),
        "null".to_owned(),
    ];
    for origin in &origins {
        for request in both_kinds() {
            let response = send(mcp.addr, &request.header("origin", origin)).await;
            assert_eq!(response.status, 403, "{origin}: {}", response.text());
        }
    }
    assert_eq!(
        mcp.upstream.lines(),
        Vec::<String>::new(),
        "a browser's request reached trawld"
    );
    assert_recorder_sees_discovery(&mcp).await;

    for request in both_kinds() {
        let served = send(mcp.addr, &request).await;
        assert_eq!(served.status, 200, "{}", served.text());
    }
}

/// The listener's own loopback address is refused too: the allowed
/// hosts never fall back to rmcp's loopback default.
#[tokio::test]
async fn a_host_outside_allowed_hosts_is_refused() {
    let mcp = Mcp::start(trawld).await;
    let hosts = [
        "trawl.example.com".to_owned(),
        format!("evil.{HOST}"),
        mcp.addr.to_string(),
        "127.0.0.1".to_owned(),
        "localhost".to_owned(),
        format!("localhost:{}", mcp.addr.port()),
    ];
    for host in &hosts {
        for request in both_kinds() {
            let response = send(mcp.addr, &request.header("host", host)).await;
            assert_eq!(response.status, 403, "{host}: {}", response.text());
        }
    }
    assert_eq!(
        mcp.upstream.lines(),
        Vec::<String>::new(),
        "a request for another host reached trawld"
    );
    assert_recorder_sees_discovery(&mcp).await;

    // The configured entry names no port, so it matches on any.
    for host in [HOST.to_owned(), format!("{HOST}:8443")] {
        for request in both_kinds() {
            let served = send(mcp.addr, &request.header("host", &host)).await;
            assert_eq!(served.status, 200, "{host}: {}", served.text());
        }
    }
}

#[tokio::test]
async fn a_post_accepting_application_json_alone_is_served() {
    let mcp = Mcp::start(trawld).await;
    for era in Era::ALL {
        let listed = send(
            mcp.addr,
            &tools_list(era).header("accept", "application/json"),
        )
        .await;
        assert_eq!(listed.status, 200, "{era:?}: {}", listed.text());
        let tools = &listed.json()["result"]["tools"];
        assert_eq!(tools.as_array().map(Vec::len), Some(8), "{era:?}: {tools}");

        let called = send(
            mcp.addr,
            &list_call(era).header("accept", "application/json"),
        )
        .await;
        let reply = tool_reply(&called);
        assert!(!reply.is_error, "{era:?}: {}", reply.text);
    }
}

#[tokio::test]
async fn get_and_delete_on_mcp_answer_405_and_allow_post() {
    let mcp = Mcp::start(trawld).await;
    for method in ["GET", "DELETE"] {
        let request = Request::new(method, "/mcp")
            .header("accept", "text/event-stream")
            .bearer(&key(ALICE));
        let response = send(mcp.addr, &request).await;
        assert_eq!(response.status, 405, "{method}: {}", response.text());
        assert_eq!(
            response.header("allow").map(str::trim),
            Some("POST"),
            "{method}: {:?}",
            response.headers
        );
    }
    assert_eq!(mcp.upstream.lines(), Vec::<String>::new());
    assert_recorder_sees_discovery(&mcp).await;
}

/// With and without a key: an OAuth client that probes the well-known
/// path unauthenticated must read "no such thing", never a challenge.
#[tokio::test]
async fn every_other_path_on_the_mcp_listener_answers_404() {
    let mcp = Mcp::start(trawld).await;
    let paths = [
        "/",
        "/.well-known/oauth-authorization-server",
        "/healthz",
        "/api/auth/me",
        "/api/v1/whoami",
        "/mcp/",
        "/mcp/sse",
    ];
    for path in paths {
        for request in [
            Request::new("GET", path),
            Request::new("GET", path).bearer(&key(ALICE)),
            tools_list(Era::Initialize).at(path),
        ] {
            let response = send(mcp.addr, &request).await;
            assert_eq!(
                response.status,
                404,
                "{} {path}: {}",
                request.method,
                response.text()
            );
        }
    }
    assert_eq!(mcp.upstream.lines(), Vec::<String>::new());
    assert_recorder_sees_discovery(&mcp).await;
}

#[tokio::test]
async fn the_main_listener_answers_post_mcp_as_any_unknown_path() {
    let mcp = Mcp::start(trawld).await;
    for request in both_kinds() {
        let at_mcp = send(mcp.ui, &request).await;
        let elsewhere = send(mcp.ui, &request.clone().at("/no-such-page")).await;
        assert_eq!(at_mcp.status, elsewhere.status);
        assert_eq!(
            at_mcp.header("content-type"),
            elsewhere.header("content-type")
        );
        assert_eq!(at_mcp.text(), elsewhere.text());
        assert!(
            !at_mcp.text().contains("jsonrpc"),
            "the main listener answered MCP: {}",
            at_mcp.text()
        );
    }
    assert_eq!(mcp.upstream.lines(), Vec::<String>::new());
    assert_recorder_sees_discovery(&mcp).await;
}

const BODY_CAP: usize = 4096;

/// rmcp's own cap is 4 MiB and its parser answers bytes that are not
/// JSON with 415, so a 413 for a few kilobytes of junk can only be the
/// server's cap, applied before any parse.
#[tokio::test]
async fn a_body_over_max_request_body_bytes_is_refused_before_it_is_parsed() {
    let options = Options {
        max_request_body_bytes: Some(BODY_CAP),
        ..Options::default()
    };
    let mcp = Mcp::start_with(options, trawld).await;
    let junk = vec![b'x'; BODY_CAP + 1];

    for request in both_kinds() {
        let oversized = request.clone().body(junk.clone());

        // Refused on the declared length, before a byte of body is sent.
        let stream = open_partial(mcp.addr, &oversized, 0).await;
        let declared = tokio::time::timeout(SLACK, finish(stream))
            .await
            .expect("refused without the body");
        assert_eq!(declared.status, 413, "{}", declared.text());

        let sent = send(mcp.addr, &oversized).await;
        assert_eq!(sent.status, 413, "{}", sent.text());

        // No declared length to refuse: the cap is counted as it reads.
        let chunked = send(mcp.addr, &oversized.clone().chunked()).await;
        assert_eq!(chunked.status, 413, "{}", chunked.text());
    }
    assert_eq!(
        mcp.upstream.lines(),
        Vec::<String>::new(),
        "an oversized request reached trawld"
    );
    assert_recorder_sees_discovery(&mcp).await;

    // A real request under the cap, padded close to it, is served.
    let padded = Era::Initialize
        .call(
            "investigation",
            json!({"action": "note", "id": "not an id", "text": "x".repeat(BODY_CAP / 2)}),
        )
        .bearer(&key(ALICE));
    assert!(padded.body.len() < BODY_CAP);
    let reply = tool_reply(&send(mcp.addr, &padded).await);
    assert!(reply.is_error, "{}", reply.text);
    assert!(
        reply.text.contains("32 lowercase hex digits"),
        "{}",
        reply.text
    );
}
