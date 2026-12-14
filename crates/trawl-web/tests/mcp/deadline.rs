// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The one deadline of an MCP call (ADR-0072): a tool trawld does not
//! answer ends at `tool_timeout_secs` with tool error text, and a write
//! sent before the deadline reports an unknown outcome.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::support::{
    ALICE, Answer, Era, INVESTIGATION_ID, Mcp, Options, PLACES, SLACK, Seen, ToolReply,
    assert_unknown_write, key, no_sooner_than, says_outcome_unknown, send, send_detached,
    tool_reply, trawld,
};

const TOOL_TIMEOUT: Duration = Duration::from_secs(1);

/// trawld takes every write and the investigation list, and answers
/// none of them.
fn unanswering(seen: &Seen) -> Answer {
    if seen.mutates() || seen.path == "/api/v1/investigations" {
        Answer::Stall
    } else {
        trawld(seen)
    }
}

async fn start() -> Mcp {
    let options = Options {
        tool_timeout_secs: TOOL_TIMEOUT.as_secs(),
        ..Options::default()
    };
    Mcp::start_with(options, unanswering).await
}

/// Call `tool` and return its reply, which must come at the deadline:
/// not before it, as a refusal would, and not from a later timeout.
async fn call_to_the_deadline(mcp: &Mcp, tool: &str, arguments: Value) -> ToolReply {
    let call = Era::Initialize.call(tool, arguments).bearer(&key(ALICE));
    let started = Instant::now();
    let response = tokio::time::timeout(TOOL_TIMEOUT + SLACK, send(mcp.addr, &call))
        .await
        .expect("the call ends at tool_timeout_secs");
    let elapsed = started.elapsed();
    assert!(
        elapsed >= no_sooner_than(TOOL_TIMEOUT),
        "answered after {elapsed:?}, before the {TOOL_TIMEOUT:?} deadline"
    );
    let reply = tool_reply(&response);
    assert!(reply.is_error, "{}", reply.text);
    reply
}

#[tokio::test]
async fn a_tool_trawld_never_answers_ends_at_the_deadline_with_tool_error_text() {
    let mcp = start().await;
    let reply = call_to_the_deadline(&mcp, "investigation", json!({"action": "list"})).await;
    assert!(
        reply.text.to_lowercase().contains("timed out"),
        "{}",
        reply.text
    );
    assert!(
        !says_outcome_unknown(&reply.text),
        "a read has no outcome to lose: {}",
        reply.text
    );

    // The request to trawld was dropped with the call, and not repeated.
    mcp.upstream.wait_for_abandoned(1).await;
    assert_eq!(mcp.upstream.lines(), ["GET /api/v1/investigations"]);
}

/// A call that ends at the deadline gives its place back: two rounds of
/// eight calls each end with the tool's own error, where a place still
/// held from the first round would answer the second 503.
#[tokio::test(flavor = "multi_thread")]
async fn calls_that_time_out_give_their_places_back() {
    let mcp = start().await;
    let call = Era::Initialize
        .call("investigation", json!({"action": "list"}))
        .bearer(&key(ALICE));
    for round in 1..=2 {
        let calls: Vec<_> = (0..PLACES)
            .map(|_| send_detached(mcp.addr, &call))
            .collect();
        for call in calls {
            let response = tokio::time::timeout(TOOL_TIMEOUT + SLACK, call)
                .await
                .expect("the call ends at tool_timeout_secs")
                .expect("the call's task");
            let reply = tool_reply(&response);
            assert!(reply.is_error, "round {round}: {}", reply.text);
        }
        mcp.upstream.wait_for_abandoned(round * PLACES).await;
    }
}

#[tokio::test]
async fn a_timed_out_note_says_the_outcome_is_unknown_and_to_read_the_board() {
    let mcp = start().await;
    let reply = call_to_the_deadline(
        &mcp,
        "investigation",
        json!({"action": "note", "id": INVESTIGATION_ID, "text": "checkout 502s start at 09:00"}),
    )
    .await;
    assert_unknown_write(&reply, INVESTIGATION_ID);
    assert_eq!(
        mcp.upstream.mutations(),
        [format!(
            "POST /api/v1/investigations/{INVESTIGATION_ID}/entries"
        )],
        "the note was sent once"
    );
}

/// An attached search records a step, so it is a write to the board.
#[tokio::test]
async fn a_timed_out_attached_search_says_the_outcome_is_unknown_and_to_read_the_board() {
    let mcp = start().await;
    let reply = call_to_the_deadline(
        &mcp,
        "search",
        json!({
            "mode": "execute",
            "query": "last=15m service=api",
            "investigation": INVESTIGATION_ID,
            "purpose": "count the 502s",
            "seen_seq": 4,
        }),
    )
    .await;
    assert_unknown_write(&reply, INVESTIGATION_ID);
    assert!(
        reply.text.contains("seen_seq=4"),
        "the caller's cursor is lost: {}",
        reply.text
    );
    assert_eq!(
        mcp.upstream.mutations(),
        ["POST /api/v1/results"],
        "the capture was sent once"
    );
}

/// The id the reply names is the id trawld was sent, whether the caller
/// supplied it or trawl-mcp minted it inside the call that timed out.
#[tokio::test]
async fn a_timed_out_create_names_the_id_it_sent_and_the_same_id_recovery() {
    let mcp = start().await;
    for supplied in [None, Some(INVESTIGATION_ID)] {
        let before = mcp.upstream.mutations().len();
        let mut arguments = json!({
            "action": "create",
            "title": "502s on checkout",
            "question": "Why does checkout return 502 since 09:00?",
        });
        if let Some(id) = supplied {
            arguments["id"] = json!(id);
        }
        let reply = call_to_the_deadline(&mcp, "investigation", arguments).await;

        let sent = &mcp.upstream.mutations()[before..];
        let [put] = sent else {
            panic!("the create was not sent exactly once: {sent:?}");
        };
        let id = put
            .strip_prefix("PUT /api/v1/investigations/")
            .unwrap_or_else(|| panic!("not a create: {put}"));
        if let Some(supplied) = supplied {
            assert_eq!(id, supplied);
        }
        assert_unknown_write(&reply, id);
        assert!(
            reply
                .text
                .contains(&format!("send the same create with id={id}")),
            "no same-id recovery for {id}: {}",
            reply.text
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stalled_skills_release_all_places_and_failed_reads_never_fall_back() {
    let options = Options {
        tool_timeout_secs: TOOL_TIMEOUT.as_secs(),
        ..Options::default()
    };
    let mcp = Mcp::start_with(options, |seen| match seen.path.as_str() {
        "/api/v1/skills" | "/api/v1/skills/trawl-search" => Answer::Stall,
        "/api/v1/skills/trawl-environment" => Answer::Html(503, "private diagnostic"),
        _ => trawld(seen),
    })
    .await;
    let uri = json!({"uri":"skill://trawl-environment/SKILL.md"});
    for (round, era) in Era::ALL.into_iter().enumerate() {
        let calls: Vec<_> = (0..PLACES)
            .map(|n| {
                let request = match n % 3 {
                    0 => era.rpc("skills/list", json!({})),
                    1 => era.rpc("skills/get", uri.clone()),
                    _ => era.rpc(
                        "resources/read",
                        json!({"uri":"skill://trawl-search/SKILL.md"}),
                    ),
                };
                send_detached(mcp.addr, &request.bearer(&key(ALICE)))
            })
            .collect();
        for call in calls {
            let response = tokio::time::timeout(TOOL_TIMEOUT + SLACK, call)
                .await
                .expect("skill request deadline")
                .unwrap();
            assert!(response.status == 503 || response.json()["error"].is_object());
        }
        mcp.upstream.wait_for_abandoned((round + 1) * PLACES).await;
        let request = era.rpc("resources/read", uri.clone()).bearer(&key(ALICE));
        let response = send(mcp.addr, &request).await;
        assert!(response.json()["error"].is_object());
        assert!(!response.text().contains("private diagnostic"));
        assert!(
            mcp.upstream
                .seen()
                .iter()
                .all(|req| req.prefix() == Some(ALICE))
        );
        let dsl = era
            .rpc("resources/read", json!({"uri":"trawl://dsl/overview"}))
            .bearer(&key(ALICE));
        assert!(send(mcp.addr, &dsl).await.json()["result"]["contents"].is_array());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_catalog_route_is_a_backend_failure_in_both_eras() {
    // The default upstream has no skills routes. Each returns a typed 404.
    let mcp = Mcp::start(trawld).await;
    let uri = json!({"uri":"skill://trawl-search/SKILL.md"});
    for era in Era::ALL {
        for (method, params) in [("skills/list", json!({})), ("skills/get", uri.clone())] {
            let request = era.rpc(method, params).bearer(&key(ALICE));
            let reply = send(mcp.addr, &request).await.json();
            assert_eq!(reply["error"]["code"], -32603, "{era:?} {method}: {reply}");
            assert_eq!(
                reply["error"]["message"],
                "could not read skills from trawld"
            );
        }
        let request = era.rpc("resources/read", uri.clone()).bearer(&key(ALICE));
        let reply = send(mcp.addr, &request).await.json();
        let missing = match era {
            Era::Initialize => -32002,
            Era::Discover => -32602,
        };
        assert_eq!(reply["error"]["code"], missing, "{era:?}: {reply}");
    }
}
