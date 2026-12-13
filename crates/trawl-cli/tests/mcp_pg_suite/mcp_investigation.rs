// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Two principals share one investigation through `trawl mcp` against a
//! real trawld (ADR-0059).

use crate::common;
use chrono::{SecondsFormat, TimeDelta, Utc};
use common::mcp::{Call, Era, Mcp, Session as _, home_as};
use common::{Options, Server};
use serde_json::{Value, json};
use trawl_client::{
    AppendEntry, EntryKind, EntryPayload, InvestigationId, InvestigationStatus, PatchInvestigation,
};

/// What the recipe in `reference/mcp.md` grants an agent that
/// investigates.
pub(crate) const INVESTIGATOR_PERMISSIONS: [&str; 5] = [
    "query",
    "schema_read",
    "validate",
    "investigation_read",
    "investigation_write",
];

pub(crate) const EVENTS: usize = 40;

pub(crate) async fn server() -> (Server, String, String) {
    let server = Server::start_with(Options {
        envs: vec!["prod".to_owned()],
        ..Options::default()
    })
    .await;
    let now = Utc::now();
    let events: Vec<Value> = (0..EVENTS)
        .map(|i| {
            let at = now - TimeDelta::seconds(i64::try_from(i).unwrap());
            json!({
                "_time": at.to_rfc3339_opts(SecondsFormat::Micros, true),
                "service": "checkout",
                "env": "prod",
                "host": "web-1",
                "status": if i % 4 == 0 { 502 } else { 200 },
                "message": format!("request {i}"),
            })
        })
        .collect();
    server.ingest(&events).await;
    server.compact().await;
    let a = server
        .mint("investigator-a", &INVESTIGATOR_PERMISSIONS)
        .await;
    let b = server
        .mint("investigator-b", &INVESTIGATOR_PERMISSIONS)
        .await;
    (server, a, b)
}

/// The cursor a single-board reply printed (ADR-0072): `seen_seq=<n>` in
/// its text and the same value at the top of its `structuredContent`. The
/// next call on that board sends it back.
pub(crate) fn seen_of(call: &Call) -> u64 {
    let mirror = call
        .structured
        .as_ref()
        .unwrap_or_else(|| panic!("no mirror: {}", call.raw));
    let seen = mirror["seen_seq"]
        .as_u64()
        .unwrap_or_else(|| panic!("no seen_seq in the mirror: {mirror}"));
    let line = if call.is_error {
        format!("seen_seq={seen}")
    } else {
        format!("Pass seen_seq={seen} on the next call for this investigation.")
    };
    assert!(
        call.text.lines().any(|printed| printed == line),
        "the text prints seen_seq={seen}: {}",
        call.text
    );
    seen
}

#[test]
#[should_panic(expected = "the text prints seen_seq=2:")]
fn a_cursor_prefix_does_not_match_the_printed_cursor() {
    seen_of(&Call {
        raw: Value::Null,
        text: "Pass seen_seq=20 on the next call for this investigation.".into(),
        structured: Some(json!({"seen_seq": 2})),
        is_error: false,
    });
}

/// A refused or failed call prints the `seen_seq` it was given back
/// unchanged in both representations.
fn echoes(call: &Call, sent: u64) {
    assert!(call.is_error, "{}", call.raw);
    assert_eq!(seen_of(call), sent, "{}", call.raw);
}

pub(crate) fn id_of(mirror: &Value) -> InvestigationId {
    InvestigationId::parse(mirror["investigation"]["id"].as_str().expect("an id"))
        .expect("a well-formed id")
}

pub(crate) async fn b_note(b: &trawl_client::HttpClient, id: &InvestigationId, text: &str) -> u64 {
    b.append_entry(
        id.as_str(),
        &AppendEntry::Note {
            text: text.to_owned(),
            seen_seq: None,
        },
    )
    .await
    .expect("B appends a note")
    .entry
    .seq
}

#[tokio::test(flavor = "multi_thread")]
async fn two_principals_share_an_investigation_through_trawl_mcp() {
    let (server, token_a, token_b) = server().await;
    let home = home_as(&server, &token_a);
    let b = server.client(&token_b);
    let mut a = Mcp::spawn(home.path(), Era::Initialize);
    a.open().await;
    a.list_tools().await;

    let orient = a.call("orient", json!({})).await;
    assert!(!orient.is_error, "{}", orient.text);
    let mirror = orient.structured.as_ref().unwrap();
    assert_eq!(
        mirror["key"]["permissions"],
        json!(INVESTIGATOR_PERMISSIONS),
        "{}",
        orient.text
    );
    assert!(
        mirror.get("open_investigations").is_none(),
        "{}",
        orient.text
    );

    let created = a
        .call(
            "investigation",
            json!({"action": "create", "title": "502s on checkout",
                   "question": "Why does checkout return 502?", "scope": "prod"}),
        )
        .await;
    assert!(!created.is_error, "{}", created.text);
    let id = id_of(created.structured.as_ref().unwrap());
    let created_seen = seen_of(&created);
    assert!(
        created
            .text
            .lines()
            .nth(1)
            .unwrap()
            .starts_with(&format!("Created investigation \"{}\"", id.as_str())),
        "{}",
        created.text
    );

    let board = b
        .read_investigation(id.as_str(), 0, None)
        .await
        .expect("B reads the investigation");
    assert_eq!(board.investigation.title, "502s on checkout");
    assert_eq!(board.investigation.created_by.name, "investigator-a-key");
    let b1 = b_note(&b, &id, "B: the pool limit is 10").await;

    let first = a
        .call(
            "investigation",
            json!({"action": "note", "id": id.as_str(), "text": "A: checking the pool",
                   "seen_seq": created_seen}),
        )
        .await;
    assert!(!first.is_error, "{}", first.text);
    assert!(
        first
            .text
            .contains(&format!("activity by other keys since #{created_seen}")),
        "{}",
        first.text
    );
    assert!(
        first.text.contains(&format!(
            "#{b1} note by {} \"investigator-b-key\"",
            board_prefix(&b, &id, b1).await
        )),
        "{}",
        first.text
    );
    assert!(
        first.text.contains("\"B: the pool limit is 10\""),
        "{}",
        first.text
    );
    let activity = &first.structured.as_ref().unwrap()["activity"];
    assert_eq!(activity["printed_through"], json!(b1), "{}", first.text);
    assert_eq!(seen_of(&first), b1, "{}", first.text);

    let second = a
        .call(
            "investigation",
            json!({"action": "note", "id": id.as_str(), "text": "A: pool at 10 of 10",
                   "seen_seq": b1}),
        )
        .await;
    assert!(!second.is_error, "{}", second.text);
    // Only A's own write follows b1, and trawld leaves the caller's key out
    // of activity: nothing printed, so the cursor stays.
    assert_eq!(seen_of(&second), b1, "{}", second.text);
    assert!(!second.text.contains("B: the pool"), "{}", second.text);
    assert!(
        second.text.contains("in change order: none."),
        "{}",
        second.text
    );

    let b2 = b_note(&b, &id, "B: the limit came from the 09:00 deploy").await;
    let read = a
        .call(
            "investigation",
            json!({"action": "read", "id": id.as_str(), "seen_seq": b1}),
        )
        .await;
    assert!(!read.is_error, "{}", read.text);
    // A complete read from the start covers the cursor and moves it to the
    // read's through_seq.
    assert_eq!(seen_of(&read), b2, "{}", read.text);
    for text in [
        "\"B: the pool limit is 10\"",
        "\"A: checking the pool\"",
        "\"A: pool at 10 of 10\"",
        "\"B: the limit came from the 09:00 deploy\"",
    ] {
        assert!(read.text.contains(text), "{text}: {}", read.text);
    }
    assert_eq!(
        read.structured.as_ref().unwrap()["entries"]["printed_through"],
        json!(b2),
        "{}",
        read.text
    );
    let third = a
        .call(
            "investigation",
            json!({"action": "finding", "id": id.as_str(), "statement": "the pool is exhausted",
                   "status": "hypothesis", "seen_seq": b2}),
        )
        .await;
    assert!(!third.is_error, "{}", third.text);
    assert!(!third.text.contains("09:00 deploy"), "{}", third.text);
    assert_eq!(seen_of(&third), b2, "{}", third.text);
    let finding_seq = third.structured.as_ref().unwrap()["entry"]["seq"]
        .as_u64()
        .expect("the finding's seq");

    let through_read = a
        .call(
            "read",
            json!({"action": "investigation", "investigation_id": id.as_str(), "since": b2,
                   "seen_seq": b2}),
        )
        .await;
    assert!(!through_read.is_error, "{}", through_read.text);
    // `since` pages, `seen_seq` counts progress: a complete page that starts
    // at the cursor moves it to the page's through_seq.
    assert_eq!(seen_of(&through_read), finding_seq, "{}", through_read.text);
    assert!(
        through_read.text.contains("\"the pool is exhausted\""),
        "{}",
        through_read.text
    );

    let now = Utc::now();
    let bound = |at: chrono::DateTime<Utc>| at.to_rfc3339_opts(SecondsFormat::Micros, true);
    let compared = a
        .call(
            "compare",
            json!({"filter": "service=checkout", "group_by": ["status"],
                   "foreground_earliest": bound(now - TimeDelta::seconds(20)),
                   "foreground_latest": bound(now),
                   "investigation": id.as_str(), "purpose": "did the 502s start recently",
                   "seen_seq": finding_seq}),
        )
        .await;
    assert!(!compared.is_error, "{}", compared.text);
    assert_eq!(seen_of(&compared), finding_seq, "{}", compared.text);
    let mirror = compared.structured.as_ref().unwrap();
    let compared_id = mirror["result"]["result_id"].as_str().unwrap().to_owned();
    assert_eq!(
        mirror["investigation"]["result_id"],
        json!(compared_id),
        "{}",
        compared.text
    );
    assert!(
        compared.text.contains(&format!(
            "investigation: \"{}\"; kept result \"{compared_id}\"",
            id.as_str()
        )),
        "{}",
        compared.text
    );
    let board = b.read_investigation(id.as_str(), 0, None).await.unwrap();
    let step = board
        .entries
        .iter()
        .find(|entry| match &entry.payload {
            EntryPayload::Step { outcome, .. } => outcome
                .as_ref()
                .is_some_and(|outcome| outcome.result_id.as_deref() == Some(&compared_id)),
            _ => false,
        })
        .expect("the compare is a step on the board");
    assert_eq!(step.actor.name, "investigator-a-key");
    let EntryPayload::Step { purpose, .. } = &step.payload else {
        unreachable!()
    };
    assert_eq!(purpose.as_deref(), Some("did the 502s start recently"));

    let at = b
        .read_investigation(id.as_str(), 0, None)
        .await
        .unwrap()
        .investigation
        .seq;
    b.set_finding_status(
        id.as_str(),
        finding_seq,
        &trawl_client::FindingStatusUpdate {
            expected_seq: at,
            seen_seq: None,
            status: trawl_client::FindingStatus::Supported,
        },
    )
    .await
    .expect("B supports the finding");
    let stale = a
        .call(
            "investigation",
            json!({"action": "finding_status", "id": id.as_str(), "finding_seq": finding_seq,
                   "status": "refuted", "expected_seq": at, "seen_seq": finding_seq}),
        )
        .await;
    echoes(&stale, finding_seq);
    assert!(
        stale.text.contains("sequence_conflict (HTTP 409)"),
        "{}",
        stale.text
    );
    assert!(
        stale.text.contains(&format!(
            "this call expected seq {at}, and it is at seq {}",
            at + 1
        )),
        "{}",
        stale.text
    );
    assert!(
        stale.text.contains(&format!(
            "investigation action=read id={} since={at} seen_seq={finding_seq}",
            id.as_str()
        )),
        "{}",
        stale.text
    );
    let stale_close = a
        .call(
            "investigation",
            json!({"action": "status", "id": id.as_str(), "status": "closed",
                   "expected_seq": at, "seen_seq": finding_seq}),
        )
        .await;
    echoes(&stale_close, finding_seq);
    assert!(
        stale_close.text.contains(&format!(
            "this call expected seq {at}, and it is at seq {}. Read what changed with \
             investigation action=read id={} since={at} seen_seq={finding_seq}, then send expected_seq={} if the \
             change still holds.",
            at + 1,
            id.as_str(),
            at + 1
        )),
        "{}",
        stale_close.text
    );

    let orient = a.call("orient", json!({})).await;
    assert!(!orient.is_error, "{}", orient.text);
    assert_eq!(
        orient.structured.as_ref().unwrap()["open_investigations"][0]["id"],
        json!(id.as_str()),
        "{}",
        orient.text
    );

    // A list spans boards: it prints no board cursor, and one sent to it is
    // refused before trawld sees the call, echoed back unchanged.
    let listed = a.call("investigation", json!({"action": "list"})).await;
    assert!(!listed.is_error, "{}", listed.text);
    assert!(
        listed
            .structured
            .as_ref()
            .unwrap()
            .get("seen_seq")
            .is_none(),
        "{}",
        listed.raw
    );
    assert!(!listed.text.contains("seen_seq="), "{}", listed.text);
    let cursor_on_list = a
        .call(
            "investigation",
            json!({"action": "list", "seen_seq": finding_seq}),
        )
        .await;
    echoes(&cursor_on_list, finding_seq);

    let at = b
        .read_investigation(id.as_str(), 0, None)
        .await
        .unwrap()
        .investigation
        .seq;
    let closed = b
        .patch_investigation(
            id.as_str(),
            &PatchInvestigation {
                expected_seq: at,
                seen_seq: None,
                title: None,
                question: None,
                status: Some(InvestigationStatus::Closed),
            },
        )
        .await
        .expect("B closes the investigation");
    assert_eq!(closed.investigation.status, InvestigationStatus::Closed);
    assert_eq!(closed.investigation.seq, closed.entry.seq);
    let refused = a
        .call(
            "investigation",
            json!({"action": "note", "id": id.as_str(), "text": "A: one more",
                   "seen_seq": finding_seq}),
        )
        .await;
    echoes(&refused, finding_seq);
    assert!(
        refused.text.contains("investigation_closed (HTTP 409)"),
        "{}",
        refused.text
    );
    assert!(
        refused.text.contains(&format!(
            "investigation action=status id={} status=open seen_seq={finding_seq}",
            id.as_str()
        )),
        "{}",
        refused.text
    );
    let reopened = a
        .call(
            "investigation",
            json!({"action": "status", "id": id.as_str(), "status": "open",
                   "expected_seq": closed.investigation.seq, "seen_seq": finding_seq}),
        )
        .await;
    assert!(!reopened.is_error, "{}", reopened.text);
    // The reopen sends the refused calls' unchanged seen_seq, so it prints
    // B's close, once, and the cursor moves to it.
    let close_line = format!(
        "#{} status by {} \"investigator-b-key\"",
        closed.entry.seq, closed.entry.actor.prefix
    );
    assert_eq!(
        reopened.text.matches(&close_line).count(),
        1,
        "{}",
        reopened.text
    );
    assert_eq!(seen_of(&reopened), closed.entry.seq, "{}", reopened.text);
    a.finish().await.assert_clean("process one");

    // A new process, in the other era, holds no cursor: a call that omits
    // seen_seq is a first touch, and the reply says what to send next.
    let b3 = b_note(&b, &id, "B: before the second process").await;
    let mut again = Mcp::spawn(home.path(), Era::Discover);
    again.open().await;
    again.list_tools().await;
    let touch = again
        .call(
            "investigation",
            json!({"action": "note", "id": id.as_str(), "text": "A: back again"}),
        )
        .await;
    assert!(!touch.is_error, "{}", touch.text);
    let touched = seen_of(&touch);
    assert_eq!(
        json!(touched),
        touch.structured.as_ref().unwrap()["entry"]["updated_seq"],
        "a first touch starts at its own write: {}",
        touch.raw
    );
    assert!(!touch.text.contains("session"), "{}", touch.text);
    assert!(
        !touch.text.contains("before the second process"),
        "{}",
        touch.text
    );
    let b4 = b_note(&b, &id, "B: after the first touch").await;
    let next = again
        .call(
            "investigation",
            json!({"action": "note", "id": id.as_str(), "text": "A: and again",
                   "seen_seq": touched}),
        )
        .await;
    assert!(!next.is_error, "{}", next.text);
    assert!(
        next.text.contains("\"B: after the first touch\""),
        "{}",
        next.text
    );
    assert!(
        !next.text.contains("before the second process"),
        "{}",
        next.text
    );
    assert_eq!(seen_of(&next), b4, "{}", next.text);
    assert!(b4 > b3);

    // The process remembers nothing between calls: omitting seen_seq again
    // is another first touch, which prints no activity.
    b_note(&b, &id, "B: unseen by a forgetful client").await;
    let forgot = again
        .call(
            "investigation",
            json!({"action": "note", "id": id.as_str(), "text": "A: once more"}),
        )
        .await;
    assert!(!forgot.is_error, "{}", forgot.text);
    assert!(!forgot.text.contains("forgetful client"), "{}", forgot.text);
    assert!(!forgot.text.contains("session"), "{}", forgot.text);
    seen_of(&forgot);
    again.finish().await.assert_clean("process two");

    let log = b.read_investigation(id.as_str(), 0, None).await.unwrap();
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
        [
            "A: checking the pool",
            "A: pool at 10 of 10",
            "A: back again",
            "A: and again",
            "A: once more"
        ]
    );
    server.stop().await;
}

/// One answer carries at most 50 activity entries, then `more`, so `NOTES`
/// needs a continued read.
#[tokio::test(flavor = "multi_thread")]
async fn activity_past_one_answer_continues_and_prints_every_entry_once() {
    const NOTES: usize = 60;
    let (server, token_a, token_b) = server().await;
    let home = home_as(&server, &token_a);
    let b = server.client(&token_b);
    let mut a = Mcp::spawn(home.path(), Era::Discover);
    a.open().await;
    a.list_tools().await;
    let created = a
        .call(
            "investigation",
            json!({"action": "create", "title": "busy", "question": "Who wrote what?"}),
        )
        .await;
    assert!(!created.is_error, "{}", created.text);
    let id = id_of(created.structured.as_ref().unwrap());
    let created_seen = seen_of(&created);
    let marker = |i: usize| format!("B note {i:02} of {NOTES}");
    for i in 0..NOTES {
        b_note(&b, &id, &marker(i)).await;
    }

    let mut texts = Vec::new();
    let mut call = a
        .call(
            "investigation",
            json!({"action": "note", "id": id.as_str(), "text": "A: catching up",
                   "seen_seq": created_seen}),
        )
        .await;
    let mut hops = 0;
    let caught_up = loop {
        assert!(!call.is_error, "{}", call.text);
        texts.push(call.text.clone());
        let seen = seen_of(&call);
        let mirror = call.structured.clone().unwrap();
        let view = if mirror["activity"].is_object() {
            mirror["activity"].clone()
        } else {
            mirror["entries"].clone()
        };
        let Some(next) = view.get("continuation").cloned() else {
            break seen;
        };
        assert_eq!(next["tool"], "investigation", "{next}");
        assert_eq!(
            next["arguments"]["seen_seq"],
            json!(seen),
            "the continuation carries the printed cursor: {next}"
        );
        hops += 1;
        assert!(hops <= NOTES, "the continuation never ends");
        call = a.call("investigation", next["arguments"].clone()).await;
    };
    assert!(hops >= 1, "60 entries fit no single answer: {texts:?}");
    let all = texts.join("\n");
    for i in 0..NOTES {
        let quoted = format!("\"{}\"", marker(i));
        assert_eq!(
            all.matches(&quoted).count(),
            1,
            "{quoted} printed once across {hops} continuations"
        );
    }
    let after = a
        .call(
            "investigation",
            json!({"action": "note", "id": id.as_str(), "text": "A: caught up",
                   "seen_seq": caught_up}),
        )
        .await;
    assert!(!after.is_error, "{}", after.text);
    assert!(!after.text.contains("B note "), "{}", after.text);
    a.finish().await.assert_clean("overflow");
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revoked_role_refuses_the_next_append_and_the_board_keeps_the_snapshot() {
    let (server, token_a, token_b) = server().await;
    let home = home_as(&server, &token_a);
    let b = server.client(&token_b);
    let prefix = server
        .client(&token_a)
        .whoami()
        .await
        .expect("A's key")
        .prefix;
    let mut a = Mcp::spawn(home.path(), Era::Initialize);
    a.open().await;
    a.list_tools().await;
    let created = a
        .call(
            "investigation",
            json!({"action": "create", "title": "revoked", "question": "Does the name stay?"}),
        )
        .await;
    assert!(!created.is_error, "{}", created.text);
    let id = id_of(created.structured.as_ref().unwrap());
    let first = a
        .call(
            "investigation",
            json!({"action": "note", "id": id.as_str(), "text": "A: before the revoke",
                   "seen_seq": seen_of(&created)}),
        )
        .await;
    assert!(!first.is_error, "{}", first.text);
    let seen = seen_of(&first);

    server.unassign(&prefix, "investigator-a").await;
    let refused = a
        .call(
            "investigation",
            json!({"action": "note", "id": id.as_str(), "text": "A: after the revoke",
                   "seen_seq": seen}),
        )
        .await;
    echoes(&refused, seen);
    assert!(
        refused.text.contains("forbidden (HTTP 403)")
            && refused.text.contains(
                "investigation action=note needs the query, investigation_read and \
                 investigation_write permissions"
            ),
        "{}",
        refused.text
    );
    a.finish().await.assert_clean("revoked");

    let log = b.read_investigation(id.as_str(), 0, None).await.unwrap();
    let notes: Vec<_> = log
        .entries
        .iter()
        .filter(|entry| matches!(entry.payload, EntryPayload::Note { .. }))
        .collect();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert_eq!(notes[0].actor.prefix, prefix);
    assert_eq!(notes[0].actor.name, "investigator-a-key");
    assert_eq!(log.investigation.created_by.prefix, prefix);
    server.stop().await;
}

async fn board_prefix(b: &trawl_client::HttpClient, id: &InvestigationId, seq: u64) -> String {
    b.read_investigation(id.as_str(), 0, None)
        .await
        .unwrap()
        .entries
        .into_iter()
        .find(|entry| entry.seq == seq)
        .expect("the entry")
        .actor
        .prefix
}

#[tokio::test(flavor = "multi_thread")]
async fn an_attached_search_is_a_step_whose_result_both_principals_read() {
    let (server, token_a, token_b) = server().await;
    let home = home_as(&server, &token_a);
    let b = server.client(&token_b);
    let mut a = Mcp::spawn(home.path(), Era::Initialize);
    a.open().await;
    a.list_tools().await;

    let created = a
        .call(
            "investigation",
            json!({"action": "create", "title": "502s", "question": "Which requests fail?"}),
        )
        .await;
    assert!(!created.is_error, "{}", created.text);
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
    assert!(!search.is_error, "{}", search.text);
    let mirror = search.structured.as_ref().unwrap();
    let result_id = mirror["result"]["result_id"].as_str().unwrap().to_owned();
    assert_eq!(
        mirror["investigation"]["id"],
        json!(id.as_str()),
        "{}",
        search.text
    );
    assert_eq!(
        mirror["investigation"]["result_id"],
        json!(result_id),
        "{}",
        search.text
    );
    assert!(
        search.text.contains("\"B: start from the 502s\""),
        "{}",
        search.text
    );
    assert_eq!(
        mirror["investigation"]["activity"]["printed_through"],
        json!(b1),
        "{}",
        search.text
    );
    let seen = seen_of(&search);
    assert_eq!(seen, b1, "{}", search.text);

    // The result is kept from birth: B, another key, reads it before any
    // keep.
    let page = b
        .result_page(&result_id, 0, 50, None)
        .await
        .expect("B reads the kept result");
    assert_eq!(page.page.rows.len(), EVENTS / 4);
    assert_eq!(
        page.result
            .investigation_id
            .as_ref()
            .map(InvestigationId::as_str),
        Some(id.as_str())
    );

    let kept = a
        .call(
            "investigation",
            json!({"action": "keep", "id": id.as_str(), "result_id": result_id, "rows": [0, 1],
                   "reason": "the first two 502s", "seen_seq": seen}),
        )
        .await;
    assert!(!kept.is_error, "{}", kept.text);
    assert_eq!(seen_of(&kept), b1, "{}", kept.text);
    assert!(!kept.text.contains("start from the 502s"), "{}", kept.text);
    a.finish().await.assert_clean("attached");

    let log = b.read_investigation(id.as_str(), 0, None).await.unwrap();
    let step = log
        .entries
        .iter()
        .find(|entry| entry.payload.kind() == EntryKind::Step)
        .expect("the search is a step");
    assert_eq!(step.actor.name, "investigator-a-key");
    match &step.payload {
        EntryPayload::Step {
            purpose, outcome, ..
        } => {
            assert_eq!(purpose.as_deref(), Some("find the failing requests"));
            let outcome = outcome.as_ref().expect("the step's outcome");
            assert_eq!(outcome.result_id.as_deref(), Some(result_id.as_str()));
            assert_eq!(outcome.rows, Some(u64::try_from(EVENTS / 4).unwrap()));
        }
        other => panic!("not a step: {other:?}"),
    }
    server.stop().await;
}
