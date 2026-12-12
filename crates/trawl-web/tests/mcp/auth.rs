// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Whom the MCP listener serves, and with whose key (ADR-0072): the
//! caller's own bearer, checked with `whoami` for discovery and left to
//! the tool's own backend request for `tools/call`.

use serde_json::{Value, json};

use crate::support::{
    ALICE, Answer, BOB, Era, Mcp, REVOKED, Request, SLACK, Seen, UNGRANTED, finish, key, login,
    open_partial, refuse, send, tool_reply, trawld, ui_read,
};

fn list_call(era: Era) -> Request {
    era.call("investigation", json!({"action": "list"}))
}

/// A discovery request and a tool call: the two kinds the listener
/// authenticates differently.
fn both_kinds() -> [Request; 2] {
    [
        Era::Initialize.rpc("tools/list", json!({})),
        list_call(Era::Initialize),
    ]
}

/// Each case is refused with 401 and costs trawld nothing, and the same
/// request with a bearer is then served, so the 401 was for the header.
async fn refused_until_it_carries_a_bearer(mcp: &Mcp, case: &str, request: &Request) {
    let before = mcp.upstream.lines();
    let response = send(mcp.addr, request).await;
    assert_eq!(response.status, 401, "{case}: {}", response.text());
    assert_eq!(mcp.upstream.lines(), before, "{case}: trawld was asked");

    let served = send(mcp.addr, &request.clone().bearer(&key(ALICE))).await;
    assert_eq!(served.status, 200, "{case}: {}", served.text());
}

#[tokio::test]
async fn a_post_without_authorization_gets_401_and_trawld_receives_nothing() {
    let mcp = Mcp::start(trawld).await;
    for request in both_kinds() {
        refused_until_it_carries_a_bearer(&mcp, "no Authorization", &request).await;
    }
}

#[tokio::test]
async fn a_basic_authorization_gets_401_and_trawld_receives_nothing() {
    let mcp = Mcp::start(trawld).await;
    for request in both_kinds() {
        // "alice:secret"
        let basic = request.header("authorization", "Basic YWxpY2U6c2VjcmV0");
        refused_until_it_carries_a_bearer(&mcp, "Basic", &basic).await;
    }
}

#[tokio::test]
async fn a_malformed_bearer_gets_401_and_trawld_receives_nothing() {
    let mcp = Mcp::start(trawld).await;
    for value in ["Bearer", "Bearer ", "Bearer two tokens"] {
        for request in both_kinds() {
            let malformed = request.header("authorization", value);
            refused_until_it_carries_a_bearer(&mcp, value, &malformed).await;
        }
    }
}

/// The cookie is a live session: the UI listener of the same process
/// serves a read with it, so a 401 here is the MCP listener not reading
/// it, not the cookie being bad.
#[tokio::test]
async fn a_session_cookie_alone_gets_401_and_trawld_receives_nothing() {
    let mcp = Mcp::start(trawld).await;
    let cookie = login(&mcp, &key(ALICE)).await;
    assert_eq!(ui_read(&mcp, &cookie).await, 200, "the session is live");

    for request in both_kinds() {
        let with_cookie = request.header("cookie", &cookie);
        refused_until_it_carries_a_bearer(&mcp, "a cookie alone", &with_cookie).await;
    }
}

/// The head declares a body and none is sent: the answer cannot have
/// waited for it.
#[tokio::test]
async fn a_request_without_a_bearer_is_refused_before_its_body_arrives() {
    let mcp = Mcp::start(trawld).await;
    for request in both_kinds() {
        let stream = open_partial(mcp.addr, &request, 0).await;
        let response = tokio::time::timeout(SLACK, finish(stream))
            .await
            .expect("answered without the body");
        assert_eq!(response.status, 401, "{}", response.text());
    }
    assert_eq!(mcp.upstream.lines(), Vec::<String>::new());
}

/// Every request other than `tools/call` that the tests send, in the
/// era that has it.
fn discovery_requests() -> Vec<(&'static str, Request)> {
    let read = json!({"uri": "trawl://dsl/examples"});
    vec![
        ("initialize", Era::Initialize.opening()),
        ("server/discover", Era::Discover.opening()),
        ("tools/list", Era::Initialize.rpc("tools/list", json!({}))),
        (
            "tools/list at 2026-07-28",
            Era::Discover.rpc("tools/list", json!({})),
        ),
        (
            "resources/read",
            Era::Initialize.rpc("resources/read", read.clone()),
        ),
        (
            "resources/read at 2026-07-28",
            Era::Discover.rpc("resources/read", read),
        ),
    ]
}

fn requests_of(seen: &[Seen], prefix: &str) -> Vec<String> {
    seen.iter()
        .filter(|seen| seen.prefix() == Some(prefix))
        .map(Seen::line)
        .collect()
}

#[tokio::test]
async fn discovery_with_a_valid_key_asks_whoami_once_and_is_served() {
    let mcp = Mcp::start(trawld).await;
    for (name, request) in discovery_requests() {
        let before = mcp.upstream.seen().len();
        let response = send(mcp.addr, &request.bearer(&key(ALICE))).await;
        assert_eq!(response.status, 200, "{name}: {}", response.text());
        let answer = response.json();
        assert!(answer["result"].is_object(), "{name}: {answer}");
        let asked = &mcp.upstream.seen()[before..];
        assert_eq!(
            requests_of(asked, ALICE),
            ["GET /api/v1/whoami"],
            "{name}: {asked:?}"
        );
        assert_eq!(asked.len(), 1, "{name}: {asked:?}");
    }
}

#[tokio::test]
async fn discovery_with_a_key_trawld_refuses_gets_401() {
    let mcp = Mcp::start(trawld).await;
    for refused in [REVOKED, UNGRANTED] {
        for (name, request) in discovery_requests() {
            let before = mcp.upstream.seen().len();
            let response = send(mcp.addr, &request.bearer(&key(refused))).await;
            assert_eq!(response.status, 401, "{name} as {refused}");
            assert!(
                !response.text().contains("\"result\""),
                "{name} as {refused} was answered: {}",
                response.text()
            );
            let asked = &mcp.upstream.seen()[before..];
            assert_eq!(
                requests_of(asked, refused),
                ["GET /api/v1/whoami"],
                "{name} as {refused}: {asked:?}"
            );
            assert_eq!(asked.len(), 1, "{name} as {refused}: {asked:?}");
        }
    }
}

const LIMITED: &str = "Limit429";
const FAULTED: &str = "Fault500";
const BUSY: &str = "Busy5030";
const HUNG_UP: &str = "Hangup00";

/// `whoami` fails for four keys, each a way trawld is saturated or cut
/// off rather than a refusal of the key.
fn troubled(seen: &Seen) -> Answer {
    if seen.path != "/api/v1/whoami" {
        return trawld(seen);
    }
    match seen.prefix() {
        Some(LIMITED) => refuse(429, "rate_limited", "rate limit exceeded"),
        Some(FAULTED) => refuse(500, "internal_error", "internal error"),
        Some(BUSY) => refuse(
            503,
            "request_limit_reached",
            "too many requests in progress",
        ),
        Some(HUNG_UP) => Answer::Close,
        _ => trawld(seen),
    }
}

#[tokio::test]
async fn discovery_gets_503_when_trawld_is_saturated_or_cut_off() {
    let mcp = Mcp::start(troubled).await;
    for trouble in [LIMITED, FAULTED, BUSY, HUNG_UP] {
        for (name, request) in discovery_requests() {
            let before = mcp.upstream.seen().len();
            let response = send(mcp.addr, &request.bearer(&key(trouble))).await;
            assert_eq!(response.status, 503, "{name} as {trouble}");
            let asked = &mcp.upstream.seen()[before..];
            assert_eq!(
                requests_of(asked, trouble),
                ["GET /api/v1/whoami"],
                "{name} as {trouble}: one whoami, never repeated: {asked:?}"
            );
        }
    }
}

#[tokio::test]
async fn discovery_gets_503_when_trawld_is_unreachable() {
    let mut mcp = Mcp::start(trawld).await;
    let served = send(mcp.addr, &Era::Initialize.opening().bearer(&key(ALICE))).await;
    assert_eq!(served.status, 200, "{}", served.text());

    mcp.upstream.go_dark().await;
    for (name, request) in discovery_requests() {
        let response = send(mcp.addr, &request.bearer(&key(ALICE))).await;
        assert_eq!(response.status, 503, "{name}: {}", response.text());
    }
}

#[tokio::test]
async fn a_tool_call_sends_no_whoami_before_its_own_backend_request() {
    let mcp = Mcp::start(trawld).await;
    for era in Era::ALL {
        let before = mcp.upstream.seen().len();
        let response = send(mcp.addr, &list_call(era).bearer(&key(ALICE))).await;
        let reply = tool_reply(&response);
        assert!(!reply.is_error, "{era:?}: {}", reply.text);
        assert_eq!(
            mcp.upstream.lines()[before..],
            ["GET /api/v1/investigations"],
            "{era:?}"
        );
    }
}

/// trawl-web holds no key of its own, so each `orient` can only have
/// reached trawld with the bearer its caller sent, and the reply names
/// that caller's key.
#[tokio::test]
async fn orient_reaches_trawld_with_each_callers_own_key() {
    let mcp = Mcp::start(trawld).await;
    for caller in [ALICE, BOB, ALICE] {
        let before = mcp.upstream.seen().len();
        let call = Era::Initialize
            .call("orient", json!({}))
            .bearer(&key(caller));
        let reply = tool_reply(&send(mcp.addr, &call).await);
        assert!(!reply.is_error, "{caller}: {}", reply.text);
        assert_eq!(
            reply.raw["result"]["structuredContent"]["key"]["prefix"],
            Value::from(caller),
            "{}",
            reply.raw
        );

        let asked = &mcp.upstream.seen()[before..];
        assert!(
            asked.iter().any(|seen| seen.path == "/api/v1/whoami"),
            "{caller}: orient reads the key: {asked:?}"
        );
        for seen in asked {
            // trawl-client asks trawld's health without a key.
            let wanted = (seen.path != "/api/v1/health").then(|| key(caller));
            assert_eq!(seen.bearer, wanted, "{caller}: {}", seen.line());
            assert!(!seen.cookie, "{caller}: a cookie reached trawld");
        }
    }
}
