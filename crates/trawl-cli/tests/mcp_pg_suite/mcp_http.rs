// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! trawl-web's MCP listener against a real trawld, in both protocol eras
//! (ADR-0072): the stdio suites' contract over stateless HTTP with the
//! caller's key, and a create whose reply is lost between trawld and
//! trawl-web.

use std::time::{Duration, Instant};

use axum::http::StatusCode;
use serde_json::{Value, json};
use trawl_client::{EntryKind, EntryPayload, InvestigationId};

use crate::common::mcp::{Era, Mcp, Session as _, home};
use crate::common::{AGENT_PERMISSIONS, Options, Server};
use crate::mcp_conformance::{LINK_ORIGIN, every_tool, options, seed};
use crate::mcp_investigation::{EVENTS, INVESTIGATOR_PERMISSIONS, b_note, id_of, seen_of};
use crate::web_mcp::{Fault, HttpMcp, Proxy, TOOL_TIMEOUT_SECS, WebMcp};

#[tokio::test(flavor = "multi_thread")]
async fn every_tool_answers_over_http_in_both_protocol_eras() {
    let mut server = Server::start_with(Options {
        link_origin: Some(LINK_ORIGIN.to_owned()),
        ..options()
    })
    .await;
    let now = seed(&mut server).await;
    let web = WebMcp::start(&server, TOOL_TIMEOUT_SECS).await;
    let mut listed = Vec::new();
    for era in Era::ALL {
        let token = server
            .mint(
                &format!("trawl-agent-http-{}", era.version()),
                &AGENT_PERMISSIONS,
            )
            .await;
        let mut mcp = HttpMcp::new(&web, &token, era);
        listed.push(every_tool(&mut mcp, &server, &token, now).await);
    }
    assert_eq!(
        listed[0], listed[1],
        "tools/list differs between 2025-11-25 and 2026-07-28 over HTTP"
    );

    let home = home(&server);
    let mut stdio = Mcp::spawn(home.path(), Era::Discover);
    stdio.open().await;
    assert_eq!(
        stdio.list_tools().await,
        listed[0],
        "tools/list differs between stdio and HTTP"
    );
    stdio.finish().await.assert_clean("stdio");
    server.stop().await;
}

/// trawl-web keeps nothing between two requests, so the cursor a reply
/// prints is all that carries one call's progress into the next.
#[tokio::test(flavor = "multi_thread")]
async fn an_attached_search_over_http_writes_a_step_and_each_call_carries_the_cursor() {
    let (server, token_a, token_b) = crate::mcp_investigation::server().await;
    let web = WebMcp::start(&server, TOOL_TIMEOUT_SECS).await;
    let b = server.client(&token_b);
    for era in Era::ALL {
        let case = format!("era {}", era.version());
        let mut a = HttpMcp::new(&web, &token_a, era);
        a.open().await;
        a.list_tools().await;

        let orient = a.call("orient", json!({})).await;
        assert!(!orient.is_error, "{case}: {}", orient.text);
        assert_eq!(
            orient.structured.as_ref().unwrap()["key"]["permissions"],
            json!(INVESTIGATOR_PERMISSIONS),
            "{case}: {}",
            orient.text
        );

        let created = a
            .call(
                "investigation",
                json!({"action": "create", "title": format!("502s, {case}"),
                       "question": "Which requests fail?", "scope": "prod"}),
            )
            .await;
        assert!(!created.is_error, "{case}: {}", created.text);
        let id = id_of(created.structured.as_ref().unwrap());
        let created_seen = seen_of(&created);
        let b1 = b_note(&b, &id, "B: start from the 502s").await;

        let search = a
            .call(
                "search",
                json!({"mode": "execute", "query": "last=1h service=checkout status=502",
                       "investigation": id.as_str(), "purpose": "find the failing requests",
                       "seen_seq": created_seen}),
            )
            .await;
        assert!(!search.is_error, "{case}: {}", search.text);
        let mirror = search.structured.as_ref().unwrap();
        let result_id = mirror["result"]["result_id"].as_str().unwrap().to_owned();
        assert_eq!(
            mirror["investigation"]["id"],
            json!(id.as_str()),
            "{case}: {}",
            search.text
        );
        assert_eq!(
            mirror["investigation"]["result_id"],
            json!(result_id),
            "{case}: {}",
            search.text
        );
        assert!(
            search.text.contains("\"B: start from the 502s\""),
            "{case}: {}",
            search.text
        );
        assert_eq!(
            mirror["investigation"]["activity"]["printed_through"],
            json!(b1),
            "{case}: {}",
            search.text
        );
        assert_eq!(seen_of(&search), b1, "{case}: {}", search.text);

        // Only A's own step follows b1, and trawld leaves the caller's key
        // out of activity: nothing printed, so the cursor stays.
        let note = a
            .call(
                "investigation",
                json!({"action": "note", "id": id.as_str(), "text": "A: every 502 is on web-1",
                       "seen_seq": b1}),
            )
            .await;
        assert!(!note.is_error, "{case}: {}", note.text);
        assert!(
            note.text.contains("in change order: none."),
            "{case}: {}",
            note.text
        );
        assert!(
            !note.text.contains("start from the 502s"),
            "{case}: {}",
            note.text
        );
        assert_eq!(seen_of(&note), b1, "{case}: {}", note.text);

        let b2 = b_note(&b, &id, "B: web-1 took the 09:00 deploy").await;
        let read = a
            .call(
                "investigation",
                json!({"action": "read", "id": id.as_str(), "seen_seq": b1}),
            )
            .await;
        assert!(!read.is_error, "{case}: {}", read.text);
        for text in [
            "\"B: start from the 502s\"",
            "\"A: every 502 is on web-1\"",
            "\"B: web-1 took the 09:00 deploy\"",
        ] {
            assert!(read.text.contains(text), "{case}: {text}: {}", read.text);
        }
        assert_eq!(seen_of(&read), b2, "{case}: {}", read.text);

        // A call that omits seen_seq is a first touch, whatever this client
        // sent before: it starts at its own write and prints no activity.
        b_note(&b, &id, "B: unseen by a call without a cursor").await;
        let touch = a
            .call(
                "investigation",
                json!({"action": "note", "id": id.as_str(), "text": "A: a first touch"}),
            )
            .await;
        assert!(!touch.is_error, "{case}: {}", touch.text);
        assert!(
            !touch.text.contains("unseen by a call without a cursor"),
            "{case}: {}",
            touch.text
        );
        assert_eq!(
            json!(seen_of(&touch)),
            touch.structured.as_ref().unwrap()["entry"]["updated_seq"],
            "{case}: {}",
            touch.raw
        );

        let log = b.read_investigation(id.as_str(), 0, None).await.unwrap();
        let step = log
            .entries
            .iter()
            .find(|entry| entry.payload.kind() == EntryKind::Step)
            .unwrap_or_else(|| panic!("{case}: the search is a step: {log:?}"));
        assert_eq!(step.actor.name, "investigator-a-key", "{case}");
        match &step.payload {
            EntryPayload::Step {
                purpose, outcome, ..
            } => {
                assert_eq!(purpose.as_deref(), Some("find the failing requests"));
                let outcome = outcome.as_ref().expect("the step's outcome");
                assert_eq!(outcome.result_id.as_deref(), Some(result_id.as_str()));
                assert_eq!(outcome.rows, Some(u64::try_from(EVENTS / 4).unwrap()));
            }
            other => panic!("{case}: not a step: {other:?}"),
        }
        let mine: Vec<&str> = log
            .entries
            .iter()
            .filter(|entry| entry.actor.name == "investigator-a-key")
            .filter_map(|entry| match &entry.payload {
                EntryPayload::Note { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            mine,
            ["A: every 502 is on web-1", "A: a first touch"],
            "{case}"
        );
    }
    server.stop().await;
}

/// The id the reply to a lost create tells the caller to send again.
fn recovery_id(text: &str) -> InvestigationId {
    let (_, after) = text
        .split_once("send the same create with id=")
        .unwrap_or_else(|| panic!("no recovery instruction: {text}"));
    let id = after.get(..InvestigationId::LEN).unwrap_or(after);
    InvestigationId::parse(id).unwrap_or_else(|e| panic!("the recovery id {id:?}: {e:?}: {text}"))
}

#[test]
#[should_panic(expected = "no recovery instruction:")]
fn a_reply_without_the_instruction_names_no_recovery_id() {
    recovery_id("The tool timed out. The write has an unknown outcome.");
}

/// A model asks for an investigation and sends no id, trawld creates it,
/// and `fault` loses trawld's reply on its way to trawl-web. The proxy has
/// seen trawld's 201 before it loses anything, so the test knows the board
/// exists when the caller is told the outcome is unknown.
async fn a_lost_create_recovers_one_board(fault: Fault, tool_timeout_secs: u64) {
    let (server, token_a, token_b) = crate::mcp_investigation::server().await;
    let proxy = Proxy::start(&server).await;
    let web = WebMcp::start_at(&proxy.url, &proxy.cert_path, tool_timeout_secs).await;
    let b = server.client(&token_b);
    let mut boards: Vec<String> = Vec::new();
    assert_eq!(server.investigation_ids().await, boards);

    for era in Era::ALL {
        let case = format!("{fault:?}, era {}", era.version());
        let mut a = HttpMcp::new(&web, &token_a, era);
        a.open().await;
        a.list_tools().await;

        let create = json!({"action": "create", "title": format!("lost reply, {case}"),
                            "question": "Did trawld create it?", "scope": "prod"});
        let earlier = proxy.creates().len();
        proxy.lose_next_create(fault);
        let sent = Instant::now();
        let lost = a.call("investigation", create.clone()).await;
        let waited = sent.elapsed();
        assert!(lost.is_error, "{case}: {}", lost.raw);

        // The reply still names the id trawl-web minted for this call.
        let id = recovery_id(&lost.text);
        let committed = proxy.create_after(earlier).await;
        assert_eq!(committed.created_id(), Some(id.as_str()), "{case}");
        assert_eq!(
            (committed.status, committed.lost),
            (StatusCode::CREATED, Some(fault)),
            "{case}: trawld created the investigation, and the proxy lost that answer"
        );
        for said in [
            "unknown outcome".to_owned(),
            "before retrying".to_owned(),
            format!("investigation action=read id={}", id.as_str()),
            format!(
                "This call sent id \"{id}\": send the same create with id={id} to recover the \
                 investigation if trawld created it.",
                id = id.as_str()
            ),
        ] {
            assert!(lost.text.contains(&said), "{case}: {said:?}: {}", lost.text);
        }
        if fault == Fault::Withhold {
            assert!(
                lost.text.contains("timed out"),
                "{case}: the deadline ended the call: {}",
                lost.text
            );
            assert!(
                (Duration::from_secs(tool_timeout_secs)
                    ..Duration::from_secs(tool_timeout_secs + 10))
                    .contains(&waited),
                "{case}: answered after {waited:?}, expected {tool_timeout_secs} s plus at most 10 s scheduling slack"
            );
        }

        // Nothing sent the create a second time on the caller's behalf, and
        // the board is there although nobody was told so.
        assert_eq!(proxy.creates().len(), earlier + 1, "{case}");
        boards.push(id.as_str().to_owned());
        boards.sort();
        assert_eq!(server.investigation_ids().await, boards, "{case}");
        let original = b
            .read_investigation(id.as_str(), 0, None)
            .await
            .expect("B reads the investigation the caller never saw")
            .investigation;
        assert_eq!(original.created_by.name, "investigator-a-key", "{case}");

        let mut again = create;
        again["id"] = json!(id.as_str());
        let recovered = a.call("investigation", again).await;
        assert!(!recovered.is_error, "{case}: {}", recovered.text);
        assert_eq!(
            recovered.text.lines().nth(1),
            Some(
                format!(
                    "Investigation \"{}\" already exists with this creator and these fields; this is it.",
                    id.as_str()
                )
                .as_str()
            ),
            "{case}: {}",
            recovered.text
        );
        let view = &recovered.structured.as_ref().unwrap()["investigation"];
        assert_eq!(
            [
                &view["id"],
                &view["title"],
                &view["created_at"],
                &view["seq"]
            ],
            [
                &json!(original.id.as_str()),
                &json!(original.title),
                &json!(original.created_at),
                &json!(original.seq),
            ],
            "{case}: the original investigation: {}",
            recovered.raw
        );
        let answered: Vec<(StatusCode, Option<Fault>)> = proxy.creates()[earlier..]
            .iter()
            .map(|exchange| (exchange.status, exchange.lost))
            .collect();
        assert_eq!(
            answered,
            [(StatusCode::CREATED, Some(fault)), (StatusCode::OK, None)],
            "{case}: one create that made the board, and the caller's own retry that found it"
        );
        assert_eq!(server.investigation_ids().await, boards, "{case}");
        let listed: Vec<Value> = b
            .list_investigations()
            .await
            .expect("B lists the investigations")
            .investigations
            .iter()
            .filter(|summary| summary.title == format!("lost reply, {case}"))
            .map(|summary| json!(summary.id.as_str()))
            .collect();
        assert_eq!(listed, [json!(id.as_str())], "{case}");
    }
    server.stop().await;
}

/// The deadline is real time in trawl-web, so the wait is the test's cost:
/// three seconds an era, long enough that the create is on the wire before
/// it ends on a loaded machine.
#[tokio::test(flavor = "multi_thread")]
async fn a_create_whose_reply_stalls_ends_at_the_deadline_and_recovers_one_board() {
    a_lost_create_recovers_one_board(Fault::Withhold, 3).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_create_whose_reply_disappears_recovers_one_board() {
    a_lost_create_recovers_one_board(Fault::Drop, TOOL_TIMEOUT_SECS).await;
}
