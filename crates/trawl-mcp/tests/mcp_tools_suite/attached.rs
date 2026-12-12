// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `search`, `context`, `sightings` and `compare` attached to an
//! investigation, and `orient`'s open investigations (ADR-0059).

use crate::support;
use chrono::{DateTime, Utc};
use rmcp::model::CallToolResult;
use serde_json::{Value as Json, json};
use trawl_api::investigations::{
    Activity, InvestigationId, InvestigationList, InvestigationRead, InvestigationStatus,
    InvestigationSummary, LogEntry,
};
use trawl_api::value::{ColumnType, Value};
use trawl_api::zone::DisplayZone;
use trawl_client::{
    CaptureKind, CaptureResponse, CapturedResult, CompareFacts, CompareWarning, CompareWarningCode,
    CompareWindow, ContextFacts, ContextGroups, Correlation, CorrelationResponse, ErrorCode,
    FieldSightings, FocusRow, RateUnit, ResultPage, RowRange, ScopeUsed, SightingGroup,
    SightingsDenominators, SightingsFacts,
};
use trawl_mcp::tools::schema::{SEARCH, tools};
use trawl_mcp::tools::{investigation, orient};

use support::*;

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-03-14T04:05:06Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn id() -> InvestigationId {
    InvestigationId::parse(INVESTIGATION_ID).unwrap()
}

fn two_rows() -> (CapturedResult, ResultPage) {
    let captured = captured(
        "service=api",
        &[("message", ColumnType::String)],
        vec![no_values(2)],
        2,
        2,
    );
    let page = page(&captured, vec![vec![s("one")], vec![s("two")]], 0);
    (captured, page)
}

fn attached_backend(activity: Option<Activity>, step_seq: u64) -> Fake {
    let (mut captured, page) = two_rows();
    captured.investigation_id = Some(id());
    Fake {
        capabilities: ok(capabilities(None)),
        capture: ok(CaptureResponse {
            result: captured,
            execution: None,
            activity,
            step_seq: Some(step_seq),
        }),
        result_page: ok(page),
        ..Fake::default()
    }
}

fn unprintable_backend() -> Fake {
    let query = format!("service=api{}", " ".repeat(4096));
    let mut captured = captured(
        &query,
        &[("message", ColumnType::String)],
        vec![no_values(2)],
        2,
        2,
    );
    captured.investigation_id = Some(id());
    let page = page(&captured, vec![vec![s("one")], vec![s("two")]], 0);
    Fake {
        capabilities: ok(capabilities(None)),
        capture: ok(CaptureResponse {
            result: captured,
            execution: None,
            activity: None,
            step_seq: Some(7),
        }),
        result_page: ok(page),
        ..Fake::default()
    }
}

async fn run(backend: &Fake, prior: Option<u64>, arguments: Json) -> CallToolResult {
    call(SEARCH, backend, prior, arguments).await
}

fn execute(extra: Json) -> Json {
    let mut arguments = json!({"mode": "execute", "query": "service=api",
                               "investigation": INVESTIGATION_ID});
    let Json::Object(extra) = extra else {
        panic!("extra arguments are an object");
    };
    arguments.as_object_mut().unwrap().extend(extra);
    arguments
}

fn assert_valid_mirror(result: &CallToolResult) {
    let tool = tools().into_iter().find(|t| t.name == SEARCH).unwrap();
    let schema = Json::Object((*tool.output_schema.unwrap()).clone());
    let validator = jsonschema::draft202012::new(&schema).unwrap();
    let mirror = result.structured_content.as_ref().expect("a mirror");
    let errors: Vec<String> = validator
        .iter_errors(mirror)
        .map(|e| e.to_string())
        .collect();
    assert!(errors.is_empty(), "{errors:?}");
}

#[tokio::test]
async fn an_attached_execute_sends_seen_seq_prints_the_activity_and_advances_seen() {
    let backend = attached_backend(
        Some(Activity {
            entries: vec![note(2, human(), "theirs")],
            through_seq: 2,
            more: false,
        }),
        3,
    );
    let result = run(
        &backend,
        Some(1),
        execute(json!({"purpose": "find the first 502"})),
    )
    .await;
    assert_ne!(result.is_error, Some(true), "{}", text_of(&result));
    assert_eq!(
        backend.calls()[1],
        format!(
            "capture service=api attach {{\"id\":\"{INVESTIGATION_ID}\",\"seen_seq\":1,\
             \"purpose\":\"find the first 502\"}}"
        )
    );
    let text = text_of(&result);
    assert!(
        text.contains(&format!(
            "\ninvestigation: \"{INVESTIGATION_ID}\"; kept result \"{RESULT_ID}\"\n\
             activity by other keys since #1, in change order: 1 entry\n\
             #2 note by Zy9x8w7v \"jakub\" at 2026-10-24T09:05:00.000000Z: \"theirs\"\n"
        )),
        "{text}"
    );
    let mirror = result.structured_content.as_ref().unwrap();
    assert_eq!(
        mirror["investigation"]["activity"]["printed_through"],
        json!(2)
    );
    assert_eq!(cursor(&result), Some(2));
    assert_valid_mirror(&result);
}

#[tokio::test]
async fn the_first_attached_execute_sends_no_seen_seq_and_says_where_following_starts() {
    let backend = attached_backend(None, 7);
    let result = run(&backend, None, execute(json!({}))).await;
    assert_ne!(result.is_error, Some(true), "{}", text_of(&result));
    assert_eq!(
        captures(&backend),
        [format!(
            "capture service=api attach {{\"id\":\"{INVESTIGATION_ID}\"}}"
        )]
    );
    assert!(
        text_of(&result).contains(&format!(
            "activity: following from this step on; what \
             other keys wrote before it is on the board, which investigation action=read \
             id={INVESTIGATION_ID} since=0 seen_seq=7 prints"
        )),
        "{}",
        text_of(&result)
    );
    assert_eq!(cursor(&result), Some(7));
    assert!(!text_of(&result).contains("session"));
    assert_valid_mirror(&result);

    let result = run(&backend, cursor(&result), execute(json!({}))).await;
    assert_ne!(result.is_error, Some(true), "{}", text_of(&result));
    assert_eq!(
        captures(&backend).last().unwrap(),
        &format!("capture service=api attach {{\"id\":\"{INVESTIGATION_ID}\",\"seen_seq\":7}}")
    );
}

#[tokio::test]
async fn the_first_attached_execute_follows_its_step_only_after_its_reply_fits() {
    let mut failed_page = attached_backend(None, 7);
    failed_page.result_page = refuse(503, ErrorCode::ServiceUnavailable, "starting");
    let result = run(&failed_page, None, execute(json!({}))).await;
    assert_eq!(result.is_error, Some(true), "{}", text_of(&result));
    assert_eq!(cursor(&result), None, "a failed page");

    let unfitted = unprintable_backend();
    let result = run(&unfitted, None, execute(json!({"max_bytes": 4096}))).await;
    assert_eq!(result.is_error, Some(true), "{}", text_of(&result));
    assert_eq!(cursor(&result), None, "an unfitted reply");

    let fitted = attached_backend(None, 7);
    let result = run(&fitted, None, execute(json!({}))).await;
    assert_ne!(result.is_error, Some(true), "{}", text_of(&result));
    assert_eq!(
        captures(&fitted),
        [format!(
            "capture service=api attach {{\"id\":\"{INVESTIGATION_ID}\"}}"
        )],
        "the failed calls left nothing to send"
    );
    assert_eq!(cursor(&result), Some(7), "a fitted reply");
}

#[tokio::test]
async fn an_attached_search_that_succeeded_but_cannot_print_keeps_its_acknowledgement() {
    let mut failed_page = attached_backend(None, 7);
    failed_page.result_page = refuse(503, ErrorCode::ServiceUnavailable, "starting");
    for (label, backend) in [
        ("failed page", failed_page),
        ("unfitted", unprintable_backend()),
    ] {
        let result = run(&backend, None, execute(json!({"max_bytes": 4096}))).await;
        assert_eq!(result.is_error, Some(true), "{label}: {}", text_of(&result));
        assert!(
            text_of(&result).starts_with(&format!(
                "Investigation \"{INVESTIGATION_ID}\" recorded this search as a step and keeps \
                 result \"{RESULT_ID}\" for it.\n"
            )),
            "{label}: {}",
            text_of(&result)
        );
    }
}

#[tokio::test]
async fn a_page_refusal_after_a_capture_keeps_its_acknowledgement_and_its_trailer() {
    use trawl_client::{ClientError, ErrorEnvelope};
    use trawl_mcp::render::refusal::MAX_ERROR_BYTES;

    let refusal = |status: u16, bytes: usize, request_id: &str, wait: Option<u32>| {
        let request_id = request_id.to_owned();
        let code = if status == 429 {
            ErrorCode::RateLimited
        } else {
            ErrorCode::ServiceUnavailable
        };
        let handler: support::Handler<ResultPage> = Box::new(move || {
            Err(ClientError::Server {
                status,
                error: ErrorEnvelope::simple(code.clone(), "m".repeat(bytes)),
                request_id: Some(request_id.clone()),
                retry_after_secs: wait,
            })
        });
        handler
    };
    let acknowledgement = format!(
        "Investigation \"{INVESTIGATION_ID}\" recorded this search as a step and keeps result \
         \"{RESULT_ID}\" for it.\n"
    );
    let captured_line =
        format!("The result \"{RESULT_ID}\" was captured; read it with read action=page.");
    let cases = [
        (
            503,
            "search was refused: service_unavailable (HTTP 503).",
            "req-0001",
            None,
            "request id: req-0001".to_owned(),
        ),
        (
            429,
            "search was refused: rate_limited (HTTP 429).",
            "probe-request-429",
            Some(12),
            "retry after: 12 seconds\nrequest id: probe-request-429".to_owned(),
        ),
    ];
    for (status, failure, request_id, wait, trailer) in cases {
        let reviewed = if status == 429 { 7965 } else { 7933 } - NOTICE.len() - 1;
        for bytes in [reviewed - 1, reviewed, reviewed + 1, 4 * MAX_ERROR_BYTES] {
            for attached in [true, false] {
                let label = format!("{status} at {bytes} bytes, attached {attached}");
                let mut backend = attached_backend(None, 7);
                backend.result_page = Some(refusal(status, bytes, request_id, wait));
                let arguments = if attached {
                    execute(json!({}))
                } else {
                    json!({"mode": "execute", "query": "service=api"})
                };
                let result = run(&backend, None, arguments).await;
                assert_eq!(result.is_error, Some(true), "{label}");
                let text = text_of(&result);
                assert!(text.len() <= MAX_ERROR_BYTES, "{label}: {}", text.len());
                assert_eq!(
                    text.starts_with(&acknowledgement),
                    attached,
                    "{label}: {text:.300}"
                );
                assert!(
                    text.ends_with(&format!("\n{captured_line}\n{trailer}")),
                    "{label}: …{}",
                    &text[text.len().saturating_sub(300)..]
                );
                let whole = usize::from(attached) * acknowledgement.len()
                    + failure.len()
                    + "\ntrawld says: ".len()
                    + bytes
                    + 1
                    + captured_line.len()
                    + 1
                    + trailer.len();
                let cut = text.contains("\n…[error text cut at 8192 bytes]\n");
                assert_eq!(
                    cut,
                    whole + NOTICE.len() + 1 > MAX_ERROR_BYTES,
                    "{label}: {whole}"
                );
                if !cut {
                    assert_eq!(text.len(), whole, "{label}");
                }
                let opening = if attached {
                    format!("{acknowledgement}{failure}\ntrawld says: mmm")
                } else {
                    format!("{failure}\ntrawld says: mmm")
                };
                assert!(text.starts_with(&opening), "{label}: {text:.300}");
            }
        }
    }
}

#[tokio::test]
async fn the_longest_lead_and_tail_leave_the_head_nearly_all_of_the_cap() {
    use trawl_client::{ClientError, ErrorEnvelope, MAX_REQUEST_ID_BYTES};
    use trawl_mcp::render::refusal::MAX_ERROR_BYTES;

    const CUT: &str = "\n…[error text cut at 8192 bytes]\n";
    let longest_id = "r".repeat(MAX_REQUEST_ID_BYTES);
    let acknowledgement = format!(
        "Investigation \"{INVESTIGATION_ID}\" recorded this search as a step and keeps result \
         \"{RESULT_ID}\" for it.\n"
    );
    let captured_line =
        format!("The result \"{RESULT_ID}\" was captured; read it with read action=page.");
    let request_line = format!("\nrequest id: {longest_id}");
    let cases = [
        (
            Some(u32::MAX),
            Some(longest_id.as_str()),
            "retry after: 4294967295 seconds",
            request_line.as_str(),
        ),
        (
            None,
            Some(longest_id.as_str()),
            "retry after: trawld named no wait",
            request_line.as_str(),
        ),
        (Some(7), None, "retry after: 7 seconds", ""),
    ];
    let mut longest = 0;
    for (wait, request_id, retry, request) in cases {
        let request_id = request_id.map(str::to_owned);
        let mut backend = attached_backend(None, 7);
        backend.result_page = Some(Box::new(move || {
            Err(ClientError::Server {
                status: 429,
                error: ErrorEnvelope::simple(
                    ErrorCode::RateLimited,
                    "m".repeat(4 * MAX_ERROR_BYTES),
                ),
                request_id: request_id.clone(),
                retry_after_secs: wait,
            })
        }));
        let result = run(&backend, None, execute(json!({}))).await;
        assert_eq!(result.is_error, Some(true), "{retry}");
        let text = text_of(&result);
        let tail = format!("{captured_line}\n{retry}{request}");
        assert!(text.starts_with(&acknowledgement), "{text:.300}");
        assert!(
            text.ends_with(&format!("{CUT}{tail}")),
            "…{}",
            &text[text.len().saturating_sub(300)..]
        );
        assert_eq!(text.len() + NOTICE.len() + 1, MAX_ERROR_BYTES, "{retry}");
        longest = longest.max(acknowledgement.len() + CUT.len() + tail.len());
    }
    assert!(longest <= MAX_ERROR_BYTES / 16, "{longest}");
}

const MALFORMED_RESULT_ID: &str = "NOT-A-RESULT-ID\u{202e}";

const OTHER_INVESTIGATION_ID: &str = "00000000000000000000000000000001";

fn answering(result_id: &str, kept_for: Option<&str>) -> Fake {
    let mut backend = attached_backend(None, 7);
    let (mut captured, page) = two_rows();
    result_id.clone_into(&mut captured.id);
    captured.investigation_id = kept_for.map(|id| InvestigationId::parse(id).unwrap());
    backend.capture = ok(CaptureResponse {
        result: captured,
        execution: None,
        activity: None,
        step_seq: Some(7),
    });
    backend.result_page = ok(page);
    backend
}

#[tokio::test]
async fn an_attached_capture_answer_for_an_unreadable_or_foreign_result_certifies_nothing() {
    for (label, backend, reason) in [
        (
            "malformed id",
            answering(MALFORMED_RESULT_ID, Some(INVESTIGATION_ID)),
            "its capture answer names a result id that is not 32 lowercase hex digits",
        ),
        (
            "another investigation",
            answering(RESULT_ID, Some(OTHER_INVESTIGATION_ID)),
            "its capture answer names another investigation as the one the result is kept for",
        ),
        (
            "no investigation",
            answering(RESULT_ID, None),
            "its capture answer names no investigation the result is kept for",
        ),
    ] {
        let result = run(&backend, Some(4), execute(json!({}))).await;
        assert_eq!(result.is_error, Some(true), "{label}: {}", text_of(&result));
        let text = text_of(&result);
        assert_eq!(
            text,
            format!(
                "search with investigation cannot tell what trawld kept: {reason}. \
                 Investigation \"{INVESTIGATION_ID}\" may hold this search as a step; \
                 investigation action=read id={INVESTIGATION_ID} since=4 seen_seq=4 prints the entries \
                 changed after #4, and a step for this search names the result it keeps.\nseen_seq=4"
            ),
            "{label}"
        );
        for absent in ["NOT-A-RESULT", OTHER_INVESTIGATION_ID, "keeps result"] {
            assert!(!text.contains(absent), "{label}: {absent:?} in {text}");
        }
        assert!(
            !backend.methods().contains(&"result_page".to_owned()),
            "{label}: {:?}",
            backend.calls()
        );
        assert_eq!(cursor(&result), Some(4), "{label}");
    }

    let backend = answering(MALFORMED_RESULT_ID, Some(INVESTIGATION_ID));
    let result = run(&backend, None, execute(json!({}))).await;
    assert!(
        text_of(&result).contains(&format!(
            "investigation action=read id={INVESTIGATION_ID} since=0 prints"
        )),
        "{}",
        text_of(&result)
    );
    assert_eq!(cursor(&result), None);
}

#[tokio::test]
async fn a_capture_answer_with_a_malformed_result_id_reads_no_page() {
    let backend = answering(MALFORMED_RESULT_ID, None);
    let input = json!({"mode": "execute", "query": "service=api"});
    let result = run(&backend, None, input).await;
    assert_eq!(result.is_error, Some(true), "{}", text_of(&result));
    assert_eq!(
        text_of(&result),
        "search failed: trawld's capture answer names a result id that is not 32 lowercase hex \
         digits, so no read can page the result. Run the search again."
    );
    assert_eq!(backend.methods(), ["capabilities", "capture"]);
}

fn captures(backend: &Fake) -> Vec<String> {
    backend
        .calls()
        .into_iter()
        .filter(|call| call.starts_with("capture "))
        .collect()
}

#[tokio::test]
async fn a_cut_attached_activity_continues_from_the_last_entry_it_printed() {
    let theirs: Vec<LogEntry> = (2..=31)
        .map(|seq| note(seq, human(), &format!("{seq}: {}", "w".repeat(300))))
        .collect();
    let backend = attached_backend(
        Some(Activity {
            entries: theirs,
            through_seq: 31,
            more: false,
        }),
        32,
    );
    let result = run(&backend, Some(1), execute(json!({"max_bytes": 4096}))).await;
    assert_ne!(result.is_error, Some(true), "{}", text_of(&result));
    assert!(used_bytes(&result) <= 4096, "{}", used_bytes(&result));
    let mirror = result.structured_content.as_ref().unwrap();
    let view = &mirror["investigation"]["activity"];
    let printed = view["entries"].as_array().unwrap().len();
    assert!(printed > 0 && printed < 30, "{printed}");
    let through = view["printed_through"].as_u64().unwrap();
    assert_eq!(through, 1 + printed as u64);
    assert!(
        text_of(&result).contains(&format!(
            "next: investigation {{\"action\":\"read\",\"id\":\"{INVESTIGATION_ID}\",\"seen_seq\":{through},\"since\":{through}}}"
        )),
        "{}",
        text_of(&result)
    );
    assert_eq!(cursor(&result), Some(through));
    assert_valid_mirror(&result);
}

#[tokio::test]
async fn rows_give_way_before_activity_entries_do() {
    let captured = captured(
        "service=api",
        &[("message", ColumnType::String)],
        vec![no_values(10)],
        10,
        10,
    );
    let rows = (0..10)
        .map(|i| vec![s(&format!("{i:02}{}", "x".repeat(600)))])
        .collect();
    let page = page(&captured, rows, 0);
    let mut captured = captured;
    captured.investigation_id = Some(id());
    let backend = Fake {
        capabilities: ok(capabilities(None)),
        capture: ok(CaptureResponse {
            result: captured,
            execution: None,
            activity: Some(Activity {
                entries: (2..=5)
                    .map(|seq| note(seq, human(), &format!("{seq}: {}", "w".repeat(300))))
                    .collect(),
                through_seq: 5,
                more: false,
            }),
            step_seq: Some(6),
        }),
        result_page: ok(page),
        ..Fake::default()
    };
    let result = run(&backend, Some(1), execute(json!({"max_bytes": 8192}))).await;
    assert_ne!(result.is_error, Some(true), "{}", text_of(&result));
    assert!(used_bytes(&result) <= 8192, "{}", used_bytes(&result));
    let mirror = result.structured_content.as_ref().unwrap();
    let view = &mirror["investigation"]["activity"];
    assert_eq!(
        view["entries"].as_array().unwrap().len(),
        4,
        "{}",
        text_of(&result)
    );
    assert_eq!(view["entries_dropped_to_fit"], json!(0));
    assert!(view.get("continuation").is_none(), "{view}");
    let printed_rows = mirror["result"]["rows"].as_array().map_or(0, Vec::len);
    assert!(printed_rows < 10, "{printed_rows}");
    assert_eq!(
        mirror["result"]["presentation"]["rows_dropped_to_fit"],
        json!(10 - printed_rows),
        "{}",
        text_of(&result)
    );
    assert_eq!(cursor(&result), Some(5));
}

#[tokio::test]
async fn validate_ignores_the_investigation_and_says_so() {
    let backend = Fake {
        validate: ok(serde_json::from_value(json!({"valid": true, "errors": []})).unwrap()),
        ..Fake::default()
    };
    let result = run(
        &backend,
        None,
        json!({"mode": "validate", "query": "service=api", "investigation": INVESTIGATION_ID,
               "purpose": "p"}),
    )
    .await;
    assert_ne!(result.is_error, Some(true), "{}", text_of(&result));
    assert_eq!(backend.calls(), ["validate service=api"]);
    assert!(
        text_of(&result).contains(
            "activity: validate runs nothing, so it ignored investigation and purpose; \
             mode=execute records the search as a step"
        ),
        "{}",
        text_of(&result)
    );
    assert_eq!(cursor(&result), None);
    assert_valid_mirror(&result);
}

#[tokio::test]
async fn validate_says_it_ignored_a_purpose_given_without_an_investigation() {
    let backend = Fake {
        validate: ok(serde_json::from_value(json!({"valid": true, "errors": []})).unwrap()),
        ..Fake::default()
    };
    for (extra, ignored) in [
        (json!({"purpose": "p"}), "purpose"),
        (json!({"investigation": INVESTIGATION_ID}), "investigation"),
        (
            json!({"investigation": INVESTIGATION_ID, "purpose": "p"}),
            "investigation and purpose",
        ),
    ] {
        let mut arguments = json!({"mode": "validate", "query": "service=api"});
        arguments
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let result = run(&backend, None, arguments.clone()).await;
        assert_ne!(result.is_error, Some(true), "{}", text_of(&result));
        let text = text_of(&result);
        let notice = format!(
            "runs nothing, so it ignored {ignored}; mode=execute records the search as a step"
        );
        if extra.get("investigation").is_some() {
            assert!(
                text.contains(&format!("activity: validate {notice}")),
                "{arguments}: {text}"
            );
        } else {
            let first = text.lines().next().unwrap();
            assert_eq!(first, format!("The query is valid. Validate {notice}."));
        }
        let mirror = result.structured_content.as_ref().unwrap();
        assert_eq!(
            mirror.get("investigation").is_some(),
            extra.get("investigation").is_some(),
            "{arguments}: {mirror}"
        );
        assert_valid_mirror(&result);
    }
}

#[tokio::test]
async fn an_attached_execute_names_its_investigation_and_kept_result_at_every_budget() {
    use trawl_api::investigations::{NOTE_MAX_BYTES, PURPOSE_MAX_BYTES};
    for fill in ['x', '\u{1}'] {
        let long = fill.to_string().repeat(NOTE_MAX_BYTES);
        for max_bytes in [4096, 16384, 32768] {
            let backend = attached_backend(
                Some(Activity {
                    entries: (2..=4).map(|seq| note(seq, human(), &long)).collect(),
                    through_seq: 4,
                    more: true,
                }),
                5,
            );
            let result = run(
                &backend,
                Some(1),
                execute(
                    json!({"purpose": fill.to_string().repeat(PURPOSE_MAX_BYTES),
                               "max_bytes": max_bytes}),
                ),
            )
            .await;
            let label = format!("fill={fill:?} max_bytes={max_bytes}");
            assert_ne!(result.is_error, Some(true), "{label}: {}", text_of(&result));
            assert!(used_bytes(&result) <= max_bytes, "{label}");
            assert!(
                text_of(&result).contains(&format!(
                    "investigation: \"{INVESTIGATION_ID}\"; kept result \"{RESULT_ID}\""
                )),
                "{label}: {}",
                text_of(&result)
            );
            assert_valid_mirror(&result);
        }
    }
}

#[tokio::test]
async fn a_malformed_attachment_is_refused_before_any_request() {
    let backend = Fake::default();
    for (arguments, expected) in [
        (
            json!({"mode": "execute", "query": "x", "investigation": "NOT-HEX"}),
            "search mode=execute: investigation is 32 lowercase hex digits, and \"NOT-HEX\" is \
             not; investigation action=list lists them.",
        ),
        (
            execute(json!({"purpose": "p".repeat(1025)})),
            "search mode=execute: purpose is 1025 bytes; it may hold at most 1024.",
        ),
        (
            json!({"mode": "execute", "query": "x", "purpose": "p"}),
            "search mode=execute takes purpose only with investigation",
        ),
    ] {
        let result = run(&backend, None, arguments).await;
        assert_eq!(result.is_error, Some(true));
        assert!(
            text_of(&result).starts_with(expected),
            "{}",
            text_of(&result)
        );
    }
    assert!(backend.calls().is_empty(), "{:?}", backend.calls());
}

#[tokio::test]
async fn a_capped_attached_refusal_keeps_the_reopen_call() {
    let backend = Fake {
        capabilities: ok(capabilities(None)),
        capture: refuse(409, ErrorCode::InvestigationClosed, &"x".repeat(20_000)),
        ..Fake::default()
    };
    for prior in [None, Some(u64::MAX)] {
        let result = run(&backend, prior, execute(json!({}))).await;
        assert_eq!(result.is_error, Some(true));
        assert_eq!(cursor(&result), prior);
        let text = text_of(&result);
        assert_eq!(text.matches("error text cut").count(), 1);
        assert!(text.contains(&format!(
            "investigation action=status id={INVESTIGATION_ID} status=open"
        )));
        if let Some(seq) = prior {
            assert!(text.contains(&format!("status=open seen_seq={seq}")));
        }
        assert!(text.contains("request id: req-0001"));
    }
}

#[tokio::test]
async fn a_refused_attached_capture_names_the_way_back_and_moves_nothing() {
    for (status, code, message, expected) in [
        (
            409,
            ErrorCode::InvestigationClosed,
            "closed",
            vec![
                "search was refused: investigation_closed (HTTP 409).".to_owned(),
                format!("investigation action=status id={INVESTIGATION_ID} status=open"),
            ],
        ),
        (
            409,
            ErrorCode::EvidenceBudgetExceeded,
            "evidence budget: 512 MiB used of 512 MiB",
            vec![
                "evidence_budget_exceeded (HTTP 409)".to_owned(),
                "trawld says: evidence budget: 512 MiB used of 512 MiB".to_owned(),
                "deletes an investigation; waiting does not help".to_owned(),
            ],
        ),
        (
            403,
            ErrorCode::Forbidden,
            "insufficient permissions",
            vec![
                "search with investigation needs the query, investigation_read and \
                 investigation_write permissions"
                    .to_owned(),
            ],
        ),
        (
            404,
            ErrorCode::NotFound,
            "no such investigation",
            vec!["investigation action=list lists them".to_owned()],
        ),
    ] {
        let backend = Fake {
            capabilities: ok(capabilities(None)),
            capture: refuse(status, code, message),
            ..Fake::default()
        };
        let result = run(&backend, Some(4), execute(json!({}))).await;
        assert_eq!(result.is_error, Some(true));
        let text = text_of(&result);
        for part in expected {
            assert!(text.contains(&part), "{part:?} not in {text}");
        }
        assert_eq!(backend.calls().len(), 2, "nothing retries");
        assert_eq!(cursor(&result), Some(4));
    }
}

#[tokio::test]
async fn an_unattached_search_does_not_block_the_board() {
    let (captured, page) = two_rows();
    let gate = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
    let backend = Fake {
        capabilities: ok(capabilities(None)),
        capture: ok(CaptureResponse {
            result: captured,
            execution: None,
            activity: None,
            step_seq: None,
        }),
        result_page: ok(page),
        read_investigation: ok(InvestigationRead {
            investigation: investigation(3),
            entries: vec![],
            through_seq: 3,
            more: false,
        }),
        capture_gate: Some(std::sync::Arc::clone(&gate)),
        ..Fake::default()
    };
    let searching = run(
        &backend,
        None,
        json!({"mode": "execute", "query": "service=api"}),
    );
    let reading = async {
        while !backend
            .calls()
            .iter()
            .any(|call| call.starts_with("capture "))
        {
            tokio::task::yield_now().await;
        }
        let read = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            investigation::run(
                &backend,
                serde_json::from_value(json!({"action": "read", "id": INVESTIGATION_ID})).unwrap(),
            ),
        )
        .await;
        gate.add_permits(1);
        read
    };
    let (searched, read) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(searching, reading)
    })
    .await
    .expect("the search completes once released");
    let read = read.expect("the read completes while the search's capture is held");
    assert_ne!(read.is_error, Some(true), "{}", text_of(&read));
    assert_ne!(searched.is_error, Some(true), "{}", text_of(&searched));
    assert_eq!(
        backend.calls()[..2],
        ["capabilities".to_owned(), "capture service=api".to_owned()],
        "{:?}",
        backend.calls()
    );
}

fn summary(index: u64, status: InvestigationStatus) -> InvestigationSummary {
    InvestigationSummary {
        id: InvestigationId::parse(&format!("{index:032x}")).unwrap(),
        title: format!("investigation {index}"),
        status,
        seq: index,
        created_at: "2026-03-14T03:00:00.000000Z".to_owned(),
        updated_at: format!("2026-03-14T04:0{index}:00.000000Z"),
        created_by: agent(),
        updated_by: human(),
    }
}

fn orient_backend(permissions: &[&str], list: Option<support::Handler<InvestigationList>>) -> Fake {
    Fake {
        whoami: ok(whoami(permissions)),
        capabilities: ok(capabilities(None)),
        health: ok((200, health())),
        schema_services: ok(schema_services()),
        query: ok(query_response(vec![], vec![], 0)),
        list_investigations: list,
        ..Fake::default()
    }
}

#[tokio::test]
async fn orient_lists_the_five_most_recently_changed_open_investigations() {
    let mut investigations: Vec<_> = (1..=6)
        .map(|index| summary(index, InvestigationStatus::Open))
        .collect();
    investigations.push(summary(7, InvestigationStatus::Closed));
    let backend = orient_backend(
        &["query", "investigation_read"],
        ok(InvestigationList { investigations }),
    );
    let result = orient::run(&backend, DisplayZone::Utc, now()).await;
    assert_ne!(result.is_error, Some(true), "{}", text_of(&result));
    let text = text_of(&result);
    let listed: Vec<&str> = text
        .lines()
        .skip_while(|line| *line != "open investigations, most recently changed first:")
        .skip(1)
        .take(6)
        .collect();
    let id = |index: u64| format!("{index:032x}");
    assert_eq!(
        listed,
        [
            format!(
                "\"{}\" open, seq 6, changed 2026-03-14T04:06:00.000000Z by Zy9x8w7v \"jakub\": \
                 \"investigation 6\"",
                id(6)
            )
            .as_str(),
            &format!(
                "\"{}\" open, seq 5, changed 2026-03-14T04:05:00.000000Z by Zy9x8w7v \"jakub\": \
                 \"investigation 5\"",
                id(5)
            ),
            &format!(
                "\"{}\" open, seq 4, changed 2026-03-14T04:04:00.000000Z by Zy9x8w7v \"jakub\": \
                 \"investigation 4\"",
                id(4)
            ),
            &format!(
                "\"{}\" open, seq 3, changed 2026-03-14T04:03:00.000000Z by Zy9x8w7v \"jakub\": \
                 \"investigation 3\"",
                id(3)
            ),
            &format!(
                "\"{}\" open, seq 2, changed 2026-03-14T04:02:00.000000Z by Zy9x8w7v \"jakub\": \
                 \"investigation 2\"",
                id(2)
            ),
            "open investigations: 1 more open; investigation action=list lists them all",
        ],
        "{text}"
    );
    let mirror = result.structured_content.as_ref().unwrap();
    assert_eq!(mirror["open_investigations"].as_array().unwrap().len(), 5);
    let tool = tools().into_iter().find(|t| t.name == "orient").unwrap();
    let schema = Json::Object((*tool.output_schema.unwrap()).clone());
    assert!(
        jsonschema::draft202012::new(&schema)
            .unwrap()
            .is_valid(mirror)
    );
}

#[tokio::test]
async fn orient_lists_nothing_for_a_key_that_cannot_read_investigations() {
    let backend = orient_backend(&["query"], None);
    let result = orient::run(&backend, DisplayZone::Utc, now()).await;
    assert_ne!(result.is_error, Some(true));
    assert!(
        !text_of(&result).contains("open investigations"),
        "{}",
        text_of(&result)
    );
    assert!(
        !backend
            .methods()
            .contains(&"list_investigations".to_owned())
    );
}

#[tokio::test]
async fn orient_says_in_one_line_when_there_is_no_open_investigation_or_no_list() {
    for (list, expected) in [
        (
            ok(InvestigationList {
                investigations: vec![summary(1, InvestigationStatus::Closed)],
            }),
            "\nopen investigations: none\n",
        ),
        (
            refuse(503, ErrorCode::ServiceUnavailable, "starting"),
            "\nopen investigations: could not be listed: service_unavailable (HTTP 503)\n",
        ),
    ] {
        let backend = orient_backend(&["query", "investigation_read"], list);
        let result = orient::run(&backend, DisplayZone::Utc, now()).await;
        assert_ne!(result.is_error, Some(true), "{}", text_of(&result));
        assert!(text_of(&result).contains(expected), "{}", text_of(&result));
    }
}

const CORRELATED_ID: &str = "abcdef0123456789abcdef0123456789";

const CORRELATION_TOOLS: [&str; 3] = ["context", "sightings", "compare"];

fn noun(tool: &str) -> &'static str {
    match tool {
        "context" => "context read",
        "sightings" => "sightings read",
        _ => "compare",
    }
}

fn correlation_arguments(tool: &str, extra: &Json) -> Json {
    let mut arguments = match tool {
        "context" => json!({"result_id": RESULT_ID, "row": 3}),
        "sightings" => json!({"literal": "10.0.4.17", "last": "1h"}),
        _ => json!({
            "filter": "service=auth",
            "foreground_earliest": "2026-03-14T03:00:00Z",
            "foreground_latest": "2026-03-14T04:00:00Z",
        }),
    };
    arguments
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    arguments
}

fn attached_to(extra: Json) -> Json {
    let Json::Object(extra) = extra else {
        panic!("extra arguments are an object");
    };
    let mut arguments = json!({"investigation": INVESTIGATION_ID});
    arguments.as_object_mut().unwrap().extend(extra);
    arguments
}

async fn call(
    tool: &str,
    backend: &Fake,
    prior: Option<u64>,
    mut arguments: Json,
) -> CallToolResult {
    if let Some(seq) = prior {
        arguments["seen_seq"] = json!(seq);
    }
    let Json::Object(arguments) = arguments else {
        panic!("arguments are an object");
    };
    trawl_mcp::tools::dispatch(tool, Some(arguments), backend, DisplayZone::Utc)
        .await
        .expect("a known tool")
}

fn request_of(backend: &Fake, method: &str) -> Json {
    let call = backend
        .calls()
        .into_iter()
        .rev()
        .find(|call| call.starts_with(&format!("{method} ")))
        .unwrap_or_else(|| panic!("no {method} call in {:?}", backend.calls()));
    serde_json::from_str(&call[method.len() + 1..]).unwrap()
}

fn assert_valid_output(tool: &str, result: &CallToolResult) {
    let tool = tools().into_iter().find(|t| t.name == tool).unwrap();
    let schema = Json::Object((*tool.output_schema.unwrap()).clone());
    let validator = jsonschema::draft202012::new(&schema).unwrap();
    let mirror = result.structured_content.as_ref().expect("a mirror");
    let errors: Vec<String> = validator
        .iter_errors(mirror)
        .map(|e| e.to_string())
        .collect();
    assert!(errors.is_empty(), "{errors:?}");
}

fn context_facts() -> Correlation {
    Correlation::Context(ContextFacts {
        focus: FocusRow {
            result_id: RESULT_ID.to_owned(),
            row: 3,
            time: "2026-03-14T03:30:00.000000Z".to_owned(),
            env: Some("prod".to_owned()),
            host: Some("web-1".to_owned()),
        },
        scope_used: ScopeUsed {
            env: Some("prod".to_owned()),
            host: Some("web-1".to_owned()),
            seconds: 30,
        },
        groups: ContextGroups {
            earlier: RowRange { start: 0, end: 1 },
            same_time: RowRange { start: 1, end: 3 },
            later: RowRange { start: 3, end: 4 },
        },
        statement: trawl_api::results::CONTEXT_STATEMENT.to_owned(),
    })
}

fn sightings_facts(groups: u64) -> Correlation {
    Correlation::Sightings(SightingsFacts {
        literal: "10.0.4.17".to_owned(),
        matches_total: 20_000,
        captured: 5000,
        attribution_fields: vec![],
        groups: (0..groups)
            .map(|i| SightingGroup {
                env: Some("prod".to_owned()),
                service: Some(format!("service-{i:03}")),
                count: 1000 - i,
                first_seen: "2026-03-14T03:00:00.000000Z".to_owned(),
                last_seen: "2026-03-14T03:59:59.999999Z".to_owned(),
            })
            .collect(),
        fields: vec![FieldSightings {
            field: "client_ip".to_owned(),
            rows: 3999,
        }],
        fields_omitted: 0,
        raw_only_rows: 1,
        denominators: SightingsDenominators {
            field_counts_over: 5000,
            service_counts_over: 20_000,
        },
        follow_ups: vec![
            "\"10.0.4.17\" service=service-000".to_owned(),
            "\"10.0.4.17\"\n| timechart span=1h count() by service".to_owned(),
        ],
    })
}

fn compare_facts() -> Correlation {
    Correlation::Compare(CompareFacts {
        foreground: CompareWindow {
            start: "2026-03-14T03:00:00.000000Z".to_owned(),
            end: "2026-03-14T04:00:00.000000Z".to_owned(),
            duration_ms: 3_600_000,
        },
        baseline: CompareWindow {
            start: "2026-03-14T02:00:00.000000Z".to_owned(),
            end: "2026-03-14T03:00:00.000000Z".to_owned(),
            duration_ms: 3_600_000,
        },
        group_by: vec!["service".to_owned()],
        min_count: 1,
        rate_unit: RateUnit::PerMinute,
        rows_ranked: 4,
        warnings: vec![CompareWarning {
            code: CompareWarningCode::RetentionReach,
            message: "the baseline starts before the oldest stored date".to_owned(),
            field: None,
        }],
    })
}

fn correlated(tool: &str, query: &str) -> (CapturedResult, ResultPage) {
    let (kind, facts) = match tool {
        "context" => (CaptureKind::Context, context_facts()),
        "sightings" => (CaptureKind::Sightings, sightings_facts(3)),
        _ => (CaptureKind::Compare, compare_facts()),
    };
    let mut result = captured(
        query,
        &[("message", ColumnType::String)],
        vec![no_values(4)],
        4,
        4,
    );
    CORRELATED_ID.clone_into(&mut result.id);
    result.kind = kind;
    result.correlation = Some(facts);
    result.investigation_id = Some(id());
    let page = page(&result, vec![vec![s("one")], vec![s("two")]], 0);
    (result, page)
}

fn correlation_backend(
    tool: &str,
    result: CapturedResult,
    page: ResultPage,
    activity: Option<Activity>,
    step_seq: Option<u64>,
) -> Fake {
    let answer = ok(CorrelationResponse {
        result,
        execution: None,
        activity,
        step_seq,
    });
    let mut backend = Fake {
        capabilities: ok(capabilities(None)),
        result_page: ok(page),
        ..Fake::default()
    };
    match tool {
        "context" => backend.context = answer,
        "sightings" => backend.sightings = answer,
        _ => backend.compare = answer,
    }
    backend
}

fn attached_correlation(tool: &str, activity: Option<Activity>, step_seq: u64) -> Fake {
    let (result, page) = correlated(tool, "\"10.0.4.17\"");
    correlation_backend(tool, result, page, activity, Some(step_seq))
}

fn correlation_acknowledgement(tool: &str) -> String {
    format!(
        "Investigation \"{INVESTIGATION_ID}\" recorded this {} as a step and keeps result \
         \"{CORRELATED_ID}\" for it.\n",
        noun(tool)
    )
}

fn line_index(text: &str, prefix: &str) -> usize {
    text.lines()
        .position(|line| line.starts_with(prefix))
        .unwrap_or_else(|| panic!("no line starts with {prefix:?}:\n{text}"))
}

#[tokio::test]
async fn an_attached_context_sends_seen_seq_prints_the_activity_and_advances_seen() {
    let backend = attached_correlation(
        "context",
        Some(Activity {
            entries: vec![note(2, human(), "theirs")],
            through_seq: 2,
            more: false,
        }),
        3,
    );
    let result = call(
        "context",
        &backend,
        Some(1),
        correlation_arguments(
            "context",
            &attached_to(json!({"purpose": "what web-1 did around it"})),
        ),
    )
    .await;
    assert_ne!(result.is_error, Some(true), "{}", text_of(&result));
    assert_eq!(
        backend.methods(),
        ["capabilities", "context", "result_page"]
    );
    assert_eq!(
        request_of(&backend, "context")["investigation"],
        json!({"id": INVESTIGATION_ID, "seen_seq": 1, "purpose": "what web-1 did around it"})
    );
    let text = text_of(&result);
    assert!(
        text.contains(&format!(
            "\ninvestigation: \"{INVESTIGATION_ID}\"; kept result \"{CORRELATED_ID}\"\n\
             activity by other keys since #1, in change order: 1 entry\n\
             #2 note by Zy9x8w7v \"jakub\" at 2026-10-24T09:05:00.000000Z: \"theirs\"\n"
        )),
        "{text}"
    );
    let attached = line_index(text, "investigation: ");
    assert!(line_index(text, "scope used: ") < attached, "{text}");
    assert!(attached < line_index(text, "next: read "), "{text}");
    let mirror = result.structured_content.as_ref().unwrap();
    assert_eq!(mirror["investigation"]["id"], json!(INVESTIGATION_ID));
    assert_eq!(mirror["investigation"]["result_id"], json!(CORRELATED_ID));
    assert_eq!(
        mirror["investigation"]["activity"]["printed_through"],
        json!(2)
    );
    assert_eq!(cursor(&result), Some(2));
    assert_valid_output("context", &result);
}

#[tokio::test]
async fn the_first_attached_compare_follows_its_step_only_after_its_reply_fits() {
    let arguments = correlation_arguments("compare", &attached_to(json!({"max_bytes": 4096})));

    let mut failed_page = attached_correlation("compare", None, 7);
    failed_page.result_page = refuse(503, ErrorCode::ServiceUnavailable, "starting");
    let result = call("compare", &failed_page, None, arguments.clone()).await;
    assert_eq!(result.is_error, Some(true), "{}", text_of(&result));
    assert_eq!(cursor(&result), None, "a failed page");

    let (result, page) = correlated("compare", &format!("service=auth{}", " ".repeat(4096)));
    let unfitted = correlation_backend("compare", result, page, None, Some(7));
    let result = call("compare", &unfitted, None, arguments.clone()).await;
    assert_eq!(result.is_error, Some(true), "{}", text_of(&result));
    assert_eq!(cursor(&result), None, "an unfitted reply");

    let fitted = attached_correlation("compare", None, 7);
    let result = call("compare", &fitted, None, arguments.clone()).await;
    assert_ne!(result.is_error, Some(true), "{}", text_of(&result));
    assert_eq!(
        request_of(&fitted, "compare")["investigation"],
        json!({"id": INVESTIGATION_ID}),
        "the failed calls left nothing to send"
    );
    assert!(
        text_of(&result).contains(&format!(
            "activity: following from this step on; what \
             other keys wrote before it is on the board, which investigation action=read \
             id={INVESTIGATION_ID} since=0 seen_seq=7 prints"
        )),
        "{}",
        text_of(&result)
    );
    assert_eq!(cursor(&result), Some(7), "a fitted reply");
    assert_valid_output("compare", &result);

    let result = call("compare", &fitted, cursor(&result), arguments).await;
    assert_ne!(result.is_error, Some(true), "{}", text_of(&result));
    assert_eq!(
        request_of(&fitted, "compare")["investigation"],
        json!({"id": INVESTIGATION_ID, "seen_seq": 7})
    );
}

#[tokio::test]
async fn an_attached_correlation_answer_for_an_unreadable_or_foreign_result_certifies_nothing() {
    for tool in CORRELATION_TOOLS {
        let noun = noun(tool);
        for (label, result_id, kept_for, reason) in [
            (
                "malformed id",
                MALFORMED_RESULT_ID,
                Some(INVESTIGATION_ID),
                "names a result id that is not 32 lowercase hex digits",
            ),
            (
                "another investigation",
                CORRELATED_ID,
                Some(OTHER_INVESTIGATION_ID),
                "names another investigation as the one the result is kept for",
            ),
            (
                "no investigation",
                CORRELATED_ID,
                None,
                "names no investigation the result is kept for",
            ),
        ] {
            let label = format!("{tool}: {label}");
            let (mut result, page) = correlated(tool, "\"10.0.4.17\"");
            result_id.clone_into(&mut result.id);
            result.investigation_id = kept_for.map(|id| InvestigationId::parse(id).unwrap());
            let backend = correlation_backend(tool, result, page, None, Some(7));
            let answer = call(
                tool,
                &backend,
                Some(4),
                correlation_arguments(tool, &attached_to(json!({}))),
            )
            .await;
            assert_eq!(answer.is_error, Some(true), "{label}: {}", text_of(&answer));
            let text = text_of(&answer);
            assert_eq!(
                text,
                format!(
                    "{tool} with investigation cannot tell what trawld kept: its {tool} answer \
                     {reason}. Investigation \"{INVESTIGATION_ID}\" may hold this {noun} as a \
                     step; investigation action=read id={INVESTIGATION_ID} since=4 seen_seq=4 prints the \
                     entries changed after #4, and a step for this {noun} names the result it \
                     keeps.\nseen_seq=4"
                ),
                "{label}"
            );
            for absent in ["NOT-A-RESULT", OTHER_INVESTIGATION_ID, "keeps result"] {
                assert!(!text.contains(absent), "{label}: {absent:?} in {text}");
            }
            assert!(
                !backend.methods().contains(&"result_page".to_owned()),
                "{label}: {:?}",
                backend.calls()
            );
            assert_eq!(cursor(&answer), Some(4), "{label}");
        }

        let (mut result, page) = correlated(tool, "\"10.0.4.17\"");
        MALFORMED_RESULT_ID.clone_into(&mut result.id);
        result.investigation_id = None;
        let backend = correlation_backend(tool, result, page, None, None);
        let answer = call(
            tool,
            &backend,
            None,
            correlation_arguments(tool, &json!({})),
        )
        .await;
        assert_eq!(
            text_of(&answer),
            format!(
                "{tool} failed: trawld's {tool} answer names a result id that is not 32 \
                 lowercase hex digits, so no read can page the result. Run the {noun} again."
            )
        );
        assert_eq!(backend.methods(), ["capabilities", tool]);
    }
}

#[tokio::test]
async fn a_refused_attached_sightings_names_the_way_back_and_moves_nothing() {
    for (status, code, message, expected) in [
        (
            409,
            ErrorCode::InvestigationClosed,
            "closed",
            vec![
                "sightings was refused: investigation_closed (HTTP 409).".to_owned(),
                format!("investigation action=status id={INVESTIGATION_ID} status=open"),
            ],
        ),
        (
            409,
            ErrorCode::EvidenceBudgetExceeded,
            "evidence budget: 512 MiB used of 512 MiB",
            vec![
                "evidence_budget_exceeded (HTTP 409)".to_owned(),
                "deletes an investigation; waiting does not help".to_owned(),
            ],
        ),
        (
            403,
            ErrorCode::Forbidden,
            "insufficient permissions",
            vec![
                "sightings with investigation needs the query, investigation_read and \
                 investigation_write permissions"
                    .to_owned(),
            ],
        ),
        (
            404,
            ErrorCode::NotFound,
            "no such investigation",
            vec!["investigation action=list lists them".to_owned()],
        ),
    ] {
        let backend = Fake {
            capabilities: ok(capabilities(None)),
            sightings: refuse(status, code, message),
            ..Fake::default()
        };
        let result = call(
            "sightings",
            &backend,
            Some(4),
            correlation_arguments("sightings", &attached_to(json!({}))),
        )
        .await;
        assert_eq!(result.is_error, Some(true));
        let text = text_of(&result);
        for part in expected {
            assert!(text.contains(&part), "{part:?} not in {text}");
        }
        assert_eq!(
            backend.methods(),
            ["capabilities", "sightings"],
            "nothing retries"
        );
        assert_eq!(cursor(&result), Some(4));
    }
}

#[tokio::test]
async fn a_correlation_tool_refuses_a_malformed_attachment_or_a_lone_purpose_before_any_request() {
    let backend = Fake::default();
    for tool in CORRELATION_TOOLS {
        for (extra, expected) in [
            (
                json!({"investigation": "NOT-HEX"}),
                format!(
                    "{tool}: investigation is 32 lowercase hex digits, and \"NOT-HEX\" is not; \
                     investigation action=list lists them."
                ),
            ),
            (
                attached_to(json!({"purpose": "p".repeat(1025)})),
                format!("{tool}: purpose is 1025 bytes; it may hold at most 1024."),
            ),
            (
                attached_to(json!({"purpose": "before\u{0}after"})),
                format!("{tool}: purpose holds a NUL character"),
            ),
            (
                json!({"purpose": "p"}),
                format!("{tool} takes purpose only with investigation"),
            ),
        ] {
            let result = call(tool, &backend, None, correlation_arguments(tool, &extra)).await;
            assert_eq!(result.is_error, Some(true), "{tool} {extra}");
            assert!(
                text_of(&result).starts_with(&expected),
                "{tool} {extra}: {}",
                text_of(&result)
            );
        }
    }
    assert!(backend.calls().is_empty(), "{:?}", backend.calls());
}

#[tokio::test]
async fn an_attached_correlation_read_that_cannot_print_keeps_its_acknowledgement() {
    let mut failed_page = attached_correlation("context", None, 7);
    failed_page.result_page = refuse(503, ErrorCode::ServiceUnavailable, "starting");

    let (result, _) = correlated("context", "\"10.0.4.17\"");
    let mut unencodable_page = page(&result, vec![vec![Value::Integer(1)]], 0);
    unencodable_page.page.columns[0] =
        trawl_api::value::Column::new("message".to_owned(), ColumnType::Boolean);
    let unencodable = correlation_backend("context", result, unencodable_page, None, Some(7));

    let (mut result, page) = correlated("context", "\"10.0.4.17\"");
    result.correlation = None;
    let no_facts = correlation_backend("context", result, page, None, Some(7));

    let (result, page) = correlated("context", &format!("\"x\"{}", " ".repeat(4096)));
    let unfitted = correlation_backend("context", result, page, None, Some(7));

    for (label, backend, says) in [
        ("failed page", failed_page, "service_unavailable (HTTP 503)"),
        ("unencodable", unencodable, "does not fit its column's type"),
        ("no facts", no_facts, "sent no correlation facts"),
        ("unfitted", unfitted, "does not fit max_bytes=4096"),
    ] {
        let result = call(
            "context",
            &backend,
            None,
            correlation_arguments("context", &attached_to(json!({"max_bytes": 4096}))),
        )
        .await;
        assert_eq!(result.is_error, Some(true), "{label}: {}", text_of(&result));
        let text = text_of(&result);
        assert!(
            text.starts_with(&correlation_acknowledgement("context")),
            "{label}: {text}"
        );
        assert!(text.contains(says), "{label}: {text}");
        assert_eq!(cursor(&result), None, "{label}");
    }
}

#[tokio::test]
async fn an_attached_sightings_cuts_activity_entries_before_its_lists() {
    let activity = |count: u64| Activity {
        entries: (2..2 + count)
            .map(|seq| note(seq, human(), &format!("{seq}: {}", "w".repeat(600))))
            .collect(),
        through_seq: 1 + count,
        more: false,
    };
    let sightings = |groups: u64, count: u64| {
        let (mut result, page) = correlated("sightings", "\"10.0.4.17\"");
        result.correlation = Some(sightings_facts(groups));
        correlation_backend("sightings", result, page, Some(activity(count)), Some(40))
    };
    let denominators =
        "field counts are over the 5000 captured matches; service counts are over all 20000";

    let backend = sightings(50, 20);
    let result = call(
        "sightings",
        &backend,
        Some(1),
        correlation_arguments("sightings", &attached_to(json!({}))),
    )
    .await;
    assert_ne!(result.is_error, Some(true), "{}", text_of(&result));
    assert!(used_bytes(&result) <= 16_384, "{}", used_bytes(&result));
    let mirror = result.structured_content.as_ref().unwrap();
    assert_eq!(
        mirror["correlation"]["sightings"]["entries_dropped_to_fit"],
        json!(0),
        "{}",
        text_of(&result)
    );
    let view = &mirror["investigation"]["activity"];
    let printed = view["entries"].as_array().unwrap().len();
    assert!(printed < 20, "{printed}");
    assert_eq!(view["entries_dropped_to_fit"], json!(20 - printed));
    let through = 1 + printed as u64;
    if printed > 0 {
        assert_eq!(view["printed_through"], json!(through));
    }
    assert!(
        text_of(&result).contains(&format!(
            "next: investigation {{\"action\":\"read\",\"id\":\"{INVESTIGATION_ID}\",\"seen_seq\":{through},\"since\":{through}}}"
        )),
        "{}",
        text_of(&result)
    );
    assert_eq!(cursor(&result), Some(through));
    assert_valid_output("sightings", &result);

    let backend = sightings(400, 6);
    let result = call(
        "sightings",
        &backend,
        Some(1),
        correlation_arguments("sightings", &attached_to(json!({"max_bytes": 4096}))),
    )
    .await;
    assert_ne!(result.is_error, Some(true), "{}", text_of(&result));
    assert!(used_bytes(&result) <= 4096, "{}", used_bytes(&result));
    let mirror = result.structured_content.as_ref().unwrap();
    let block = &mirror["correlation"]["sightings"];
    assert!(
        block["entries_dropped_to_fit"].as_u64().unwrap() > 0,
        "{block}"
    );
    let view = &mirror["investigation"]["activity"];
    assert_eq!(view["entries"], json!([]), "{}", text_of(&result));
    assert_eq!(view["entries_dropped_to_fit"], json!(6));
    let text = text_of(&result);
    assert!(text.contains(denominators), "{text}");
    assert!(
        text.contains(&format!(
            "investigation: \"{INVESTIGATION_ID}\"; kept result \"{CORRELATED_ID}\""
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "next: investigation {{\"action\":\"read\",\"id\":\"{INVESTIGATION_ID}\",\"seen_seq\":1,\"since\":1}}"
        )),
        "{text}"
    );
    assert_eq!(cursor(&result), Some(1));
    assert_valid_output("sightings", &result);
}

#[tokio::test]
async fn an_attached_correlation_read_does_not_block_the_board() {
    let gate = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
    let mut backend = attached_correlation("context", None, 7);
    backend.read_investigation = ok(InvestigationRead {
        investigation: investigation(3),
        entries: vec![],
        through_seq: 3,
        more: false,
    });
    backend.correlation_gate = Some(std::sync::Arc::clone(&gate));
    let reading_context = call(
        "context",
        &backend,
        None,
        correlation_arguments("context", &attached_to(json!({}))),
    );
    let reading_board = async {
        while !backend.methods().contains(&"context".to_owned()) {
            tokio::task::yield_now().await;
        }
        let read = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            investigation::run(
                &backend,
                serde_json::from_value(json!({"action": "read", "id": INVESTIGATION_ID})).unwrap(),
            ),
        )
        .await;
        gate.add_permits(1);
        read
    };
    let (context, read) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(reading_context, reading_board)
    })
    .await
    .expect("the context read completes once released");
    let read = read.expect("the board read completes while the context read is held");
    assert_ne!(read.is_error, Some(true), "{}", text_of(&read));
    assert_ne!(context.is_error, Some(true), "{}", text_of(&context));
}

#[tokio::test]
async fn an_attached_sightings_follow_up_carries_the_investigation_not_the_purpose() {
    let backend = attached_correlation("sightings", None, 7);
    let result = call(
        "sightings",
        &backend,
        None,
        correlation_arguments(
            "sightings",
            &attached_to(json!({"purpose": "who else saw it"})),
        ),
    )
    .await;
    assert_ne!(result.is_error, Some(true), "{}", text_of(&result));
    let mirror = result.structured_content.as_ref().unwrap();
    let searches: Vec<&Json> = mirror["next_actions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|action| action["tool"] == json!("search"))
        .collect();
    assert!(!searches.is_empty(), "{}", text_of(&result));
    for search in searches {
        let arguments = search["arguments"].as_object().unwrap();
        assert_eq!(
            arguments["investigation"],
            json!(INVESTIGATION_ID),
            "{search}"
        );
        assert!(!arguments.contains_key("purpose"), "{search}");
        assert_eq!(arguments["seen_seq"], json!(7));
        let query = arguments["query"].as_str().unwrap();
        let parsed = trawl_core::parser::parse(query).expect("a follow-up parses");
        assert_eq!(
            parsed.search.earliest.as_ref().map(|b| b.node.text()),
            Some("2026-03-14T03:00:00.250000Z")
        );
        assert_eq!(
            parsed.search.latest.as_ref().map(|b| b.node.text()),
            Some("2026-03-14T04:00:00.750000Z")
        );
    }
    let text = text_of(&result);
    assert!(
        text.lines()
            .any(|line| line.starts_with("next: search ") && line.contains(INVESTIGATION_ID)),
        "{text}"
    );
    assert_valid_output("sightings", &result);
}

#[tokio::test]
async fn a_kept_sightings_page_passes_the_cursor_on_to_the_proposed_search() {
    let first = attached_correlation("sightings", None, 7);
    let result = call(
        "sightings",
        &first,
        None,
        correlation_arguments("sightings", &attached_to(json!({}))),
    )
    .await;
    let proposed = |reply: &CallToolResult, tool: &str| {
        reply.structured_content.as_ref().unwrap()["next_actions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["tool"] == tool)
            .unwrap()["arguments"]
            .clone()
    };
    let read_args = proposed(&result, "read");
    assert_eq!(read_args["action"], "page");
    let (captured, _) = correlated("sightings", "\"10.0.4.17\"");
    let later = Fake {
        capabilities: ok(capabilities(None)),
        result_page: ok(page(&captured, vec![vec![s("three")], vec![s("four")]], 2)),
        whoami: ok(whoami(&[
            "query",
            "investigation_read",
            "investigation_write",
        ])),
        ..Fake::default()
    };
    let page = call("read", &later, None, read_args.clone()).await;
    assert_ne!(page.is_error, Some(true), "{}", text_of(&page));
    let search_args = proposed(&page, "search");
    let search = attached_backend(None, 57);
    let ran = call("search", &search, None, search_args.clone()).await;
    assert_ne!(ran.is_error, Some(true), "{}", text_of(&ran));
    let capture = captures(&search);
    assert!(
        capture[0].ends_with(&format!(
            "attach {{\"id\":\"{INVESTIGATION_ID}\",\"seen_seq\":7}}"
        )),
        "{capture:?}"
    );
    assert_eq!(read_args["seen_seq"], 7);
    assert_eq!(cursor(&page), Some(7));
    assert_eq!(search_args["seen_seq"], 7);
    assert_eq!(cursor(&ran), Some(7));
    assert_valid_output("read", &page);
}

#[tokio::test]
async fn kept_cells_preserve_the_cursor_even_when_the_budget_creates_the_next_read() {
    let (mut captured, _) = two_rows();
    captured.investigation_id = Some(id());
    let wire = format!("\"{}\"", "z".repeat(12_000));
    let backend = Fake {
        result_page: ok(page(&captured, vec![], 1)),
        capabilities: ok(capabilities(None)),
        result_cell: ok(trawl_client::ResultCell {
            ty: ColumnType::String,
            offset: 0,
            length: wire.len() as u64,
            total_bytes: wire.len() as u64,
            next_offset: None,
            text: wire,
        }),
        ..Fake::default()
    };
    for prior in [None, Some(0), Some(40)] {
        let result = call(
            "read",
            &backend,
            prior,
            json!({
                "action":"cell", "result_id":RESULT_ID, "row":1, "column":0
            }),
        )
        .await;
        assert_ne!(result.is_error, Some(true), "{}", text_of(&result));
        assert_eq!(cursor(&result), prior);
        let mirror = result.structured_content.as_ref().unwrap();
        let arguments = &mirror["next_actions"][0]["arguments"];
        assert_eq!(arguments["action"], "cell");
        assert_eq!(arguments.get("seen_seq").and_then(Json::as_u64), prior);
        assert_valid_output("read", &result);
    }
}

#[tokio::test]
async fn every_abbreviated_cell_on_a_kept_page_names_the_saved_cursor() {
    let (mut captured, _) = two_rows();
    captured.investigation_id = Some(id());
    let long = s(&"a".repeat(900));
    let backend = Fake {
        capabilities: ok(capabilities(None)),
        result_page: ok(page(&captured, vec![vec![long.clone()], vec![long]], 0)),
        ..Fake::default()
    };
    let result = call(
        "read",
        &backend,
        Some(40),
        json!({"action":"page", "result_id": RESULT_ID}),
    )
    .await;
    assert_ne!(result.is_error, Some(true), "{}", text_of(&result));
    assert_eq!(cursor(&result), Some(40));
    let mirror = result.structured_content.as_ref().unwrap();
    // There is a structured next call for just one of the two cells.
    assert_eq!(mirror["next_actions"].as_array().unwrap().len(), 1);
    for row in [1, 0] {
        let hint = format!("read action=cell row={row} column=0 seen_seq=40]");
        let cell = mirror["result"]["rows"][row][0].as_str().unwrap();
        assert!(cell.ends_with(&hint), "{cell}");
        assert!(text_of(&result).contains(&hint));
    }
}

#[tokio::test]
async fn recovering_a_failed_first_page_does_not_request_the_boards_history() {
    let mut first = attached_correlation("sightings", None, 7);
    first.result_page = refuse(503, ErrorCode::ServiceUnavailable, "starting");
    let failed = call(
        "sightings",
        &first,
        None,
        correlation_arguments("sightings", &attached_to(json!({}))),
    )
    .await;
    assert_eq!(failed.is_error, Some(true));
    assert_eq!(cursor(&failed), None);
    assert!(text_of(&failed).contains("read action=page."));
    let (_, page) = correlated("sightings", "\"10.0.4.17\"");
    let later = Fake {
        capabilities: ok(capabilities(None)),
        result_page: ok(page),
        whoami: ok(whoami(&[
            "query",
            "investigation_read",
            "investigation_write",
        ])),
        ..Fake::default()
    };
    let recovered = call(
        "read",
        &later,
        None,
        json!({"action":"page", "result_id":CORRELATED_ID}),
    )
    .await;
    assert_ne!(recovered.is_error, Some(true), "{}", text_of(&recovered));
    let actions = recovered.structured_content.as_ref().unwrap()["next_actions"]
        .as_array()
        .unwrap();
    let search = actions.iter().find(|a| a["tool"] == "search").unwrap();
    let backend = attached_backend(None, 57);
    let ran = call("search", &backend, None, search["arguments"].clone()).await;
    assert_ne!(ran.is_error, Some(true), "{}", text_of(&ran));
    let capture = captures(&backend);
    assert!(
        capture[0].ends_with(&format!("attach {{\"id\":\"{INVESTIGATION_ID}\"}}")),
        "{capture:?}"
    );
    assert_eq!(cursor(&recovered), None);
    assert_eq!(cursor(&ran), Some(57));
}

#[tokio::test]
async fn fields_does_not_restart_paging_without_the_kept_results_cursor() {
    let (captured, _) = correlated("sightings", "\"10.0.4.17\"");
    let backend = Fake {
        result_page: ok(page(&captured, vec![], 0)),
        ..Fake::default()
    };
    let fields = call(
        "fields",
        &backend,
        None,
        json!({
            "source":"result", "result_id":CORRELATED_ID
        }),
    )
    .await;
    assert_ne!(fields.is_error, Some(true), "{}", text_of(&fields));
    let reply = fields.structured_content.as_ref().unwrap();
    assert_eq!(reply["next_actions"], json!([]), "{}", text_of(&fields));
    assert!(text_of(&fields).contains("last seen_seq"));
    assert!(!text_of(&fields).contains("next: read "));
    assert_eq!(cursor(&fields), None);
    assert_valid_output("fields", &fields);
}
