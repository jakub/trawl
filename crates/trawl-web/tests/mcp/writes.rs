// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A write whose answer never arrives (ADR-0072). Once trawl-web has
//! sent a note or an attached search, a lost connection or a 5xx that
//! is not trawld's own refusal leaves the outcome unknown: the reply
//! says so, names the board and the read to make first, and trawl-web
//! sends nothing a second time. A refusal trawld did establish stays a
//! refusal.

use serde_json::{Value, json};

use crate::support::{
    Answer, Era, INVESTIGATION_ID, Mcp, Seen, ToolReply, assert_unknown_write, key, refuse,
    says_outcome_unknown, send, tool_reply, trawld,
};

/// trawld reads this key's write whole, then closes the connection.
const HUNG_UP: &str = "Hangup00";
/// A gateway in front of trawld answers this key's write 502.
const BAD_GATEWAY: &str = "Gateway5";
/// trawld is at its request limit for this key's write (ADR-0054).
const AT_LIMIT: &str = "AtLimit0";
/// This key may not write.
const READ_ONLY: &str = "ReadOnly";
const TIMED_OUT: &str = "TimedOut";
const BUSY: &str = "BusyKeys";

fn failing_writes(seen: &Seen) -> Answer {
    if !seen.mutates() {
        return trawld(seen);
    }
    match seen.prefix() {
        Some(HUNG_UP) => Answer::Close,
        Some(TIMED_OUT) => refuse(504, "timeout", "query timed out"),
        Some(BUSY) => refuse(
            503,
            "service_unavailable",
            &format!("busy {}", "x".repeat(10_000)),
        ),
        Some(BAD_GATEWAY) => Answer::Html(502, "<html><h1>502 Bad Gateway</h1></html>"),
        Some(AT_LIMIT) => refuse(
            503,
            "request_limit_reached",
            "too many requests in progress",
        ),
        Some(READ_ONLY) => refuse(403, "forbidden", "insufficient permissions"),
        _ => refuse(404, "not_found", "the test upstream has no such route"),
    }
}

/// One of the two write paths: the tool, its arguments, and the one
/// request to trawld that makes the write.
struct Write {
    tool: &'static str,
    arguments: Value,
    mutation: String,
}

fn note() -> Write {
    Write {
        tool: "investigation",
        arguments: json!({
            "action": "note",
            "id": INVESTIGATION_ID,
            "text": "checkout 502s start at 09:00",
        }),
        mutation: format!("POST /api/v1/investigations/{INVESTIGATION_ID}/entries"),
    }
}

fn attached_search() -> Write {
    Write {
        tool: "search",
        arguments: json!({
            "mode": "execute",
            "query": "last=15m service=api",
            "investigation": INVESTIGATION_ID,
            "purpose": "count the 502s",
        }),
        mutation: "POST /api/v1/results".to_owned(),
    }
}

/// Make `write` with `caller`'s key and return the reply, having
/// checked that trawld was sent the write exactly once.
async fn write_as(mcp: &Mcp, caller: &str, write: &Write) -> ToolReply {
    let before = mcp.upstream.mutations().len();
    let call = Era::Initialize
        .call(write.tool, write.arguments.clone())
        .bearer(&key(caller));
    let reply = tool_reply(&send(mcp.addr, &call).await);
    assert!(reply.is_error, "{caller}: {}", reply.text);
    assert_eq!(
        &mcp.upstream.mutations()[before..],
        std::slice::from_ref(&write.mutation),
        "{caller}: the write is sent once and never again"
    );
    reply
}

async fn assert_unknown_after_dispatch(write: &Write) {
    let mcp = Mcp::start(failing_writes).await;
    for caller in [HUNG_UP, BAD_GATEWAY] {
        let reply = write_as(&mcp, caller, write).await;
        assert_unknown_write(&reply, INVESTIGATION_ID);
    }
}

async fn assert_refusals_stay_refusals(write: &Write) {
    let mcp = Mcp::start(failing_writes).await;
    for (caller, refusal) in [
        (AT_LIMIT, "was refused: request_limit_reached (HTTP 503)"),
        (READ_ONLY, "was refused: forbidden (HTTP 403)"),
    ] {
        let reply = write_as(&mcp, caller, write).await;
        assert!(reply.text.contains(refusal), "{caller}: {}", reply.text);
        assert!(
            !says_outcome_unknown(&reply.text),
            "{caller}: trawld refused the write, so its outcome is known: {}",
            reply.text
        );
    }
}

#[tokio::test]
async fn a_note_lost_or_answered_502_after_dispatch_reports_an_unknown_outcome() {
    assert_unknown_after_dispatch(&note()).await;
}

#[tokio::test]
async fn an_attached_search_lost_or_answered_502_after_dispatch_reports_an_unknown_outcome() {
    assert_unknown_after_dispatch(&attached_search()).await;
}

#[tokio::test]
async fn a_note_trawld_refused_stays_a_refusal() {
    assert_refusals_stay_refusals(&note()).await;
}

#[tokio::test]
async fn an_attached_search_trawld_refused_stays_a_refusal() {
    assert_refusals_stay_refusals(&attached_search()).await;
}

/// Nothing was dispatched: the connection to trawld was never made, so
/// there is no outcome to be unsure of.
#[tokio::test]
async fn a_write_that_never_reached_trawld_is_a_failure_not_an_unknown_outcome() {
    let mut mcp = Mcp::start(failing_writes).await;
    mcp.upstream.go_dark().await;
    for write in [note(), attached_search()] {
        let call = Era::Initialize
            .call(write.tool, write.arguments)
            .bearer(&key(HUNG_UP));
        let reply = tool_reply(&send(mcp.addr, &call).await);
        assert!(reply.is_error, "{}", reply.text);
        assert!(
            !says_outcome_unknown(&reply.text),
            "{}: nothing was sent: {}",
            write.tool,
            reply.text
        );
    }
}

#[tokio::test]
async fn an_ambiguous_search_keeps_the_query_timeout_and_request_id() {
    let mcp = Mcp::start(failing_writes).await;
    let mut search = attached_search();
    search.arguments["seen_seq"] = json!(4);
    let reply = write_as(&mcp, TIMED_OUT, &search).await;
    assert_unknown_write(&reply, INVESTIGATION_ID);
    for detail in [
        "timeout (HTTP 504)",
        "query timed out",
        "request id: req-timeout",
    ] {
        assert!(
            reply.text.contains(detail),
            "missing {detail}: {}",
            reply.text
        );
    }
    assert!(!reply.text.contains("was refused"));
    assert_eq!(reply.raw["result"]["structuredContent"]["seen_seq"], 4);
}

#[tokio::test]
async fn a_long_503_keeps_the_retry_delay_request_id_and_write_recovery() {
    let mcp = Mcp::start(failing_writes).await;
    let create = Write {
        tool: "investigation",
        arguments: json!({"action": "create", "id": INVESTIGATION_ID, "title": "502s on checkout", "question": "Why is checkout failing?"}),
        mutation: format!("PUT /api/v1/investigations/{INVESTIGATION_ID}"),
    };
    for write in [note(), create] {
        let reply = write_as(&mcp, BUSY, &write).await;
        assert_unknown_write(&reply, INVESTIGATION_ID);
        assert!(reply.text.len() <= 8192);
        for detail in [
            "service_unavailable (HTTP 503)",
            "busy ",
            "error text cut",
            "retry after: 7 seconds",
            "request id: req-busy",
        ] {
            assert!(reply.text.contains(detail), "missing {detail}");
        }
        if write.mutation.starts_with("PUT") {
            assert!(
                reply
                    .text
                    .contains(&format!("send the same create with id={INVESTIGATION_ID}"))
            );
            assert_eq!(reply.text.matches("send the same create").count(), 1);
        }
    }
}
