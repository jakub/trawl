// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The eight MCP places (ADR-0072, ADR-0054): taken before the body is
//! read or trawld is asked anything, held until the request's work
//! ends, and refused, never queued for, when all are taken.
//!
//! The upstream holds each request of one key at a gate, so a test
//! decides how many calls are in flight; the probe asks with another
//! key, which nothing holds.

use std::time::{Duration, Instant};

use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
use tower::ServiceExt as _;

use crate::support::{
    ALICE, Answer, Era, Mcp, Options, PLACES, PROBE, Request, Response, SLACK, Seen, complete,
    finish, key, login, no_sooner_than, open, open_partial, probe, send, send_detached, tool_reply,
    trawld, ui_read, until_probe,
};

/// Every request with this key waits at the upstream's gate.
const HELD: &str = "HeldKey0";

/// trawld never answers this key.
const STALLED: &str = "Stalled0";

fn holding(seen: &Seen) -> Answer {
    match seen.prefix() {
        Some(HELD) => Answer::Held(Box::new(trawld(seen))),
        Some(STALLED) => Answer::Stall,
        _ => trawld(seen),
    }
}

/// A tool call whose one backend request the upstream holds.
fn held_tool() -> Request {
    Era::Initialize
        .call("investigation", json!({"action": "list"}))
        .bearer(&key(HELD))
}

/// A discovery request whose `whoami` the upstream holds.
fn held_discovery() -> Request {
    Era::Initialize
        .rpc("tools/list", json!({}))
        .bearer(&key(HELD))
}

/// Hyper sends 100 only when the handler starts reading the body, after
/// both permits have been taken. Writing the head alone proves neither.
async fn admitted(mcp: &Mcp, request: &Request) -> TcpStream {
    const EXPECTED: &[u8] = b"HTTP/1.1 100 Continue\r\n\r\n";
    let head = request.clone().header("expect", "100-continue");
    let mut stream = open_partial(mcp.addr, &head, 0).await;
    let mut received = [0; EXPECTED.len()];
    tokio::time::timeout(SLACK, stream.read_exact(&mut received))
        .await
        .expect("the handler starts collecting the body")
        .expect("an interim response");
    assert_eq!(&received, EXPECTED);
    stream
}

/// A request trawl-web has the head of and waits for the body of.
async fn partial_body(mcp: &Mcp) -> (TcpStream, Request) {
    let request = Era::Initialize
        .rpc("tools/list", json!({}))
        .bearer(&key(ALICE));
    let mut stream = admitted(mcp, &request).await;
    stream
        .write_all(&request.body[..request.body.len() / 2])
        .await
        .expect("send half the body");
    (stream, request)
}

async fn all_served(held: Vec<JoinHandle<Response>>) {
    for call in held {
        let response = tokio::time::timeout(SLACK, call)
            .await
            .expect("a released call answers")
            .expect("the call's task");
        assert_eq!(response.status, 200, "{}", response.text());
    }
}

/// The next MCP request is refused from its head alone, and trawld is
/// asked nothing for it.
async fn assert_refused_before_any_work(mcp: &Mcp, request: &Request) {
    let before = mcp.upstream.seen().len();
    let stream = open_partial(mcp.addr, request, 0).await;
    let response = tokio::time::timeout(SLACK, finish(stream))
        .await
        .expect("refused at once, without the body");
    assert_eq!(response.status, 503, "{}", response.text());
    assert_eq!(
        mcp.upstream.seen().len(),
        before,
        "a refused request reached trawld: {:?}",
        mcp.upstream.lines()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn eight_tool_calls_in_flight_refuse_a_ninth_at_once() {
    let mcp = Mcp::start(holding).await;
    let cookie = login(&mcp, &key(ALICE)).await;

    let mut held: Vec<_> = (1..PLACES)
        .map(|_| send_detached(mcp.addr, &held_tool()))
        .collect();
    mcp.upstream.wait_for_held(PLACES - 1).await;
    assert_eq!(probe(&mcp).await, 200, "seven calls leave a place");

    held.push(send_detached(mcp.addr, &held_tool()));
    mcp.upstream.wait_for_held(PLACES).await;

    // The ninth carries the held key: admitted, it would wait at the
    // gate and this would time out.
    let before = mcp.upstream.seen().len();
    let ninth = tokio::time::timeout(SLACK, send(mcp.addr, &held_tool()))
        .await
        .expect("refused at once, not queued");
    assert_eq!(ninth.status, 503, "{}", ninth.text());
    assert_eq!(
        mcp.upstream.seen().len(),
        before,
        "the ninth reached trawld"
    );
    assert_refused_before_any_work(&mcp, &held_discovery()).await;
    assert_eq!(ui_read(&mcp, &cookie).await, 200, "the UI is starved");

    // Each freed place takes one new call, and no more.
    mcp.upstream.release(1);
    until_probe(&mcp, 200, "one call ended").await;
    held.push(send_detached(mcp.addr, &held_tool()));
    mcp.upstream.wait_for_held(PLACES).await;
    assert_eq!(probe(&mcp).await, 503, "the freed place was retaken");

    mcp.upstream.release(PLACES);
    all_served(held).await;
    for response in [
        send(mcp.addr, &held_tool().bearer(&key(ALICE))).await,
        send(mcp.addr, &held_tool().bearer(&key(PROBE))).await,
    ] {
        assert!(!tool_reply(&response).is_error);
    }
}

/// On a single-thread runtime we can drop the HTTP future and poll
/// another request before rmcp's spawned tool gets a turn to cancel.
/// A socket close alone cannot pin that interval.
#[tokio::test]
async fn dropping_the_http_future_keeps_the_place_until_the_tool_is_dropped() {
    let mcp = Mcp::start(holding).await;
    let held: Vec<_> = (1..PLACES)
        .map(|_| send_detached(mcp.addr, &held_tool()))
        .collect();
    mcp.upstream.wait_for_held(PLACES - 1).await;
    let call = || {
        let tool = held_tool();
        let mut post = axum::http::Request::post("/mcp");
        for (name, value) in tool.headers {
            post = post.header(name, value);
        }
        mcp.router
            .clone()
            .oneshot(post.body(axum::body::Body::from(tool.body)).unwrap())
    };
    let mut leaving = Box::pin(call());
    tokio::select! {
        () = mcp.upstream.wait_for_held(PLACES) => (),
        response = &mut leaving => panic!("held call returned {response:?}"),
    }
    drop(leaving);
    let mut ninth = Box::pin(call());
    let std::task::Poll::Ready(Ok(response)) = futures::poll!(&mut ninth) else {
        panic!("admitted a ninth call before the tool could be cancelled");
    };
    assert_eq!(response.status(), 503);
    mcp.upstream.wait_for_abandoned(1).await;
    until_probe(&mcp, 200, "the cancelled tool dropped its place").await;
    mcp.upstream.release(PLACES - 1);
    all_served(held).await;
}

/// The place outlives the connection: it comes back when the cancelled
/// call's work is dropped, which the upstream sees as its held request
/// being abandoned.
#[tokio::test(flavor = "multi_thread")]
async fn a_disconnected_call_gives_its_place_back_when_its_work_ends() {
    let mcp = Mcp::start(holding).await;

    let held: Vec<_> = (1..PLACES)
        .map(|_| send_detached(mcp.addr, &held_tool()))
        .collect();
    let leaving = open(mcp.addr, &held_tool()).await;
    mcp.upstream.wait_for_held(PLACES).await;
    assert_eq!(probe(&mcp).await, 503, "eight calls are in flight");

    drop(leaving);
    mcp.upstream.wait_for_abandoned(1).await;
    until_probe(&mcp, 200, "the disconnected call's work ended").await;
    assert_eq!(
        mcp.upstream.held(),
        PLACES - 1,
        "the other calls were cancelled with it"
    );

    // The place is one place: seven and a new one fill the listener.
    let again = send_detached(mcp.addr, &held_tool());
    mcp.upstream.wait_for_held(PLACES).await;
    assert_eq!(probe(&mcp).await, 503);

    mcp.upstream.release(PLACES);
    all_served(held).await;
    all_served(vec![again]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn eight_held_discovery_requests_refuse_the_next_before_any_work() {
    let mcp = Mcp::start(holding).await;
    let cookie = login(&mcp, &key(ALICE)).await;

    let mut held: Vec<_> = (1..PLACES)
        .map(|_| send_detached(mcp.addr, &held_discovery()))
        .collect();
    mcp.upstream.wait_for_held(PLACES - 1).await;
    assert_eq!(probe(&mcp).await, 200, "seven requests leave a place");

    held.push(send_detached(mcp.addr, &held_discovery()));
    mcp.upstream.wait_for_held(PLACES).await;

    assert_refused_before_any_work(&mcp, &held_discovery()).await;
    assert_refused_before_any_work(&mcp, &held_tool()).await;
    assert_eq!(ui_read(&mcp, &cookie).await, 200, "the UI is starved");

    mcp.upstream.release(1);
    until_probe(&mcp, 200, "one discovery request ended").await;

    mcp.upstream.release(PLACES);
    all_served(held).await;
}

/// Three requests still sending their bodies, three in `whoami` and two
/// in a tool: eight places, whatever each request is doing.
#[tokio::test(flavor = "multi_thread")]
async fn partial_bodies_discovery_and_tools_fill_the_eight_places_together() {
    let mcp = Mcp::start(holding).await;
    let cookie = login(&mcp, &key(ALICE)).await;

    let mut bodies = Vec::new();
    for _ in 0..3 {
        bodies.push(partial_body(&mcp).await);
    }
    let mut held: Vec<_> = (0..3)
        .map(|_| send_detached(mcp.addr, &held_discovery()))
        .collect();
    held.extend((0..2).map(|_| send_detached(mcp.addr, &held_tool())));
    mcp.upstream.wait_for_held(5).await;

    assert_refused_before_any_work(&mcp, &held_discovery()).await;
    assert_refused_before_any_work(&mcp, &held_tool()).await;
    assert_eq!(ui_read(&mcp, &cookie).await, 200, "the UI is starved");
    assert_eq!(mcp.upstream.held(), 5, "a partial body reached trawld");

    // A partial body that goes away frees its place.
    let (gone, _) = bodies.pop().expect("three partial bodies");
    drop(gone);
    until_probe(&mcp, 200, "a partial body's connection closed").await;

    // One that completes is served in the place it already had.
    let (mut stream, request) = bodies.pop().expect("two partial bodies");
    complete(&mut stream, &request, request.body.len() / 2).await;
    let completed = tokio::time::timeout(SLACK, finish(stream))
        .await
        .expect("the completed request answers");
    assert_eq!(completed.status, 200, "{}", completed.text());

    mcp.upstream.release(PLACES);
    all_served(held).await;
}

const BODY_DEADLINE: Duration = Duration::from_millis(1500);

#[tokio::test(flavor = "multi_thread")]
async fn a_stalled_body_gives_its_place_back_at_the_body_deadline() {
    let options = Options {
        body_read_timeout: Some(BODY_DEADLINE),
        ..Options::default()
    };
    let mcp = Mcp::start_with(options, holding).await;

    let mut stalled = Vec::new();
    for _ in 0..PLACES {
        let opened = Instant::now();
        let (stream, _) = partial_body(&mcp).await;
        stalled.push(tokio::spawn(async move {
            let response = tokio::time::timeout(BODY_DEADLINE + SLACK, finish(stream))
                .await
                .expect("a stalled body is answered at the body deadline");
            let waited = opened.elapsed();
            assert_eq!(response.status, 408, "{}", response.text());
            assert!(
                waited >= no_sooner_than(BODY_DEADLINE),
                "early 408 after {waited:?}"
            );
        }));
    }
    for task in stalled {
        task.await
            .expect("each request waited for its own deadline");
    }
    assert_eq!(
        mcp.upstream.lines(),
        Vec::<String>::new(),
        "a request with no whole body reached trawld"
    );

    // All eight places are back: eight calls are admitted and held.
    let held: Vec<_> = (0..PLACES)
        .map(|_| send_detached(mcp.addr, &held_tool()))
        .collect();
    mcp.upstream.wait_for_held(PLACES).await;
    mcp.upstream.release(PLACES);
    all_served(held).await;
}

/// A fresh discovery timer would wait another four seconds after the
/// body arrives. Allow an extra second for scheduling.
#[tokio::test]
async fn reading_the_body_spends_the_discovery_deadline() {
    let budget = Duration::from_secs(4);
    let options = Options {
        tool_timeout_secs: budget.as_secs(),
        ..Options::default()
    };
    let mcp = Mcp::start_with(options, holding).await;
    let request = held_discovery().bearer(&key(STALLED));
    let started = Instant::now();
    let mut stream = admitted(&mcp, &request).await;
    tokio::time::sleep(budget / 2).await;
    complete(&mut stream, &request, 0).await;
    let response = tokio::time::timeout(Duration::from_secs(3), finish(stream))
        .await
        .expect("discovery uses only the remaining budget");
    assert_eq!(response.status, 503, "{}", response.text());
    assert!(started.elapsed() >= no_sooner_than(budget));
    assert_eq!(mcp.upstream.lines(), ["GET /api/v1/whoami"]);
    mcp.upstream.wait_for_abandoned(1).await;
}

const ADMISSION_DEADLINE: Duration = Duration::from_secs(1);

/// `tool_timeout_secs` starts at admission and bounds discovery too: a
/// `whoami` trawld never answers ends there with 503, is not asked
/// again, and gives the place back.
#[tokio::test(flavor = "multi_thread")]
async fn a_stalled_whoami_answers_503_at_the_admission_deadline() {
    let options = Options {
        tool_timeout_secs: ADMISSION_DEADLINE.as_secs(),
        ..Options::default()
    };
    let mcp = Mcp::start_with(options, holding).await;
    let stalled_discovery = Era::Initialize
        .rpc("tools/list", json!({}))
        .bearer(&key(STALLED));

    let started = Instant::now();
    let stalled: Vec<_> = (0..PLACES)
        .map(|_| send_detached(mcp.addr, &stalled_discovery))
        .collect();
    for request in stalled {
        let response = tokio::time::timeout(ADMISSION_DEADLINE + SLACK, request)
            .await
            .expect("a stalled whoami is answered at the deadline")
            .expect("the request's task");
        assert_eq!(response.status, 503, "{}", response.text());
    }
    assert!(
        started.elapsed() >= no_sooner_than(ADMISSION_DEADLINE),
        "answered after {:?}, before the {ADMISSION_DEADLINE:?} deadline",
        started.elapsed()
    );
    mcp.upstream.wait_for_abandoned(PLACES).await;
    assert_eq!(
        mcp.upstream.lines(),
        vec!["GET /api/v1/whoami"; PLACES],
        "one whoami for each request, never repeated"
    );

    let held: Vec<_> = (0..PLACES)
        .map(|_| send_detached(mcp.addr, &held_tool()))
        .collect();
    mcp.upstream.wait_for_held(PLACES).await;
    mcp.upstream.release(PLACES);
    all_served(held).await;
}
