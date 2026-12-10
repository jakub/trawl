// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Native drift guard for the Playwright harness's wire fixtures (`e2e/harness/wire/*.json`).

use std::path::Path;

use trawl_api::capabilities::CapabilitiesResponse;
use trawl_api::investigations::{InvestigationList, InvestigationRead};
use trawl_api::results::{CaptureResponse, ResultPage};
use trawl_api::stream::{SnapshotCap, SnapshotCapKind, SnapshotFrame};
use trawl_api::value::{Column, ColumnType, QueryResult};
use trawl_api::{
    CancelResponse, CatalogFieldResponse, DashboardSnapshot, ErrorCode, ErrorDetail, ErrorResponse,
    ErrorSpan, HealthResponse, HistoryResponse, ListAllRunsResponse, ListReportRunsResponse,
    ListSavedResponse, QueriesResponse, QueryResponse, RepinStatusResponse, ReportRunResponse,
    ReportRunSummary, RunsStatsResponse, SavedQueryResponse, ScheduleResponse,
    ServiceSchemaResponse, StatsResponse,
};

fn decode<T: serde::de::DeserializeOwned>(name: &str, text: &str) -> T {
    serde_json::from_str::<T>(text).unwrap_or_else(|e| {
        panic!("e2e/harness/wire/{name} no longer decodes as its trawl-api type: {e}")
    })
}

fn wire_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("e2e/harness/wire")
}

fn decode_ok<T: serde::de::DeserializeOwned>(name: &str, text: &str) {
    let _: T = decode(name, text);
}

fn check_wire_fixture(name: &str, file: &str, text: &str) {
    match name {
        "capabilities" => decode_ok::<CapabilitiesResponse>(file, text),
        "capture-attached" => decode_ok::<CaptureResponse>(file, text),
        "catalog-field" => {
            let r: CatalogFieldResponse = decode(file, text);
            assert!(!r.data_type.is_empty(), "{file}: missing `type`");
        }
        "health-cancel-accepted" | "health-cancel-finished" => {
            decode_ok::<CancelResponse>(file, text);
        }
        "health-dashboard" => decode_ok::<DashboardSnapshot>(file, text),
        n if n.starts_with("health-capacity-") => {
            let mut merged: serde_json::Value = serde_json::from_str(
                &std::fs::read_to_string(wire_dir().join("health-dashboard.json")).unwrap(),
            )
            .unwrap();
            let patch: serde_json::Value = serde_json::from_str(text).unwrap();
            for (k, v) in patch.as_object().expect("capacity patch is an object") {
                merged.as_object_mut().unwrap().insert(k.clone(), v.clone());
            }
            decode_ok::<DashboardSnapshot>(file, &merged.to_string());
        }
        "health-ok" | "health-ingest-refusing" | "health-unavailable" => {
            decode_ok::<HealthResponse>(file, text);
        }
        "health-queries" => decode_ok::<QueriesResponse>(file, text),
        "health-stats" => decode_ok::<StatsResponse>(file, text),
        "history" | "history-export" => decode_ok::<HistoryResponse>(file, text),
        "history-error"
        | "investigation-closed"
        | "investigation-sequence-conflict"
        | "query-corpus-recovering"
        | "query-execution-error"
        | "query-parse-error"
        | "query-parse-errors-two"
        | "query-resource-exhausted"
        | "query-validation-hint"
        | "query-validation-no-hint"
        | "result-gone"
        | "run-refused"
        | "schedule-conflict" => decode_ok::<ErrorResponse>(file, text),
        "investigations-list" => decode_ok::<InvestigationList>(file, text),
        n if n.starts_with("investigation-read") => decode_ok::<InvestigationRead>(file, text),
        "live-data-tick" => {
            let frame: QueryResult = decode(file, text);
            assert_eq!(frame.rows.len(), 1, "{file}: a data frame is one event");
        }
        "live-snapshot-capped" => decode_ok::<SnapshotFrame>(file, text),
        "net-runs" | "pagination-net-runs" | "schedule-net-runs" => {
            decode_ok::<ListReportRunsResponse>(file, text);
        }
        "runs-all" | "pagination-runs-all" | "runs-sort" => {
            decode_ok::<ListAllRunsResponse>(file, text);
        }
        "runs-stats" | "pagination-runs-stats" => decode_ok::<RunsStatsResponse>(file, text),
        "run-started" => decode_ok::<ReportRunSummary>(file, text),
        n if n.starts_with("run-result") => decode_ok::<ReportRunResponse>(file, text),
        n if n.starts_with("repin-status-") => decode_ok::<RepinStatusResponse>(file, text),
        "saved-created" => decode_ok::<SavedQueryResponse>(file, text),
        n if n.starts_with("saved-queries") => decode_ok::<ListSavedResponse>(file, text),
        "schedule-saved" => decode_ok::<ScheduleResponse>(file, text),
        n if n.starts_with("service-schema") => decode_ok::<ServiceSchemaResponse>(file, text),
        n if n.starts_with("result-page") => decode_ok::<ResultPage>(file, text),
        n if n.starts_with("query-") || n == "result-actions" => {
            decode_ok::<QueryResponse>(file, text);
        }
        other => panic!("unclassified wire fixture {other}.json — add its trawl-api type"),
    }
}

#[test]
fn every_wire_fixture_decodes_as_its_trawl_api_type() {
    let dir = wire_dir();
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .expect("the wire directory")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter_map(|f| f.strip_suffix(".json").map(str::to_owned))
        .collect();
    names.sort();
    assert!(!names.is_empty(), "found no wire fixtures");

    for name in &names {
        let file = format!("{name}.json");
        let text = std::fs::read_to_string(dir.join(&file)).unwrap();
        check_wire_fixture(name, &file, &text);
    }
}

#[test]
fn every_result_fixture_round_trips_canonical_typed_cells() {
    let dir = wire_dir();
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .expect("the wire directory")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter_map(|f| f.strip_suffix(".json").map(str::to_owned))
        .collect();
    names.sort();

    let mut checked = 0usize;
    for name in &names {
        let file = format!("{name}.json");
        let text = std::fs::read_to_string(dir.join(&file)).unwrap();
        let body: serde_json::Value = serde_json::from_str(&text).unwrap();
        let part = if body.get("columns").is_some() {
            Some(&body)
        } else if let Some(page) = body.get("page").filter(|p| p.get("columns").is_some()) {
            Some(page)
        } else {
            body.get("result")
                .filter(|r| r.get("columns").is_some() && r.get("rows").is_some())
        };
        let Some(part) = part else { continue };

        let result: QueryResult = if name.starts_with("query-") || name == "result-actions" {
            decode::<QueryResponse>(&file, &text).result
        } else if name.starts_with("result-page") {
            decode::<ResultPage>(&file, &text).page
        } else if name.starts_with("run-result") {
            decode::<ReportRunResponse>(&file, &text)
                .result
                .expect("run-result carries result")
        } else if name.starts_with("live-snapshot") {
            decode::<SnapshotFrame>(&file, &text).result
        } else if name.starts_with("live-data") {
            decode(&file, &text)
        } else {
            panic!("{file} carries result columns but names no result kind")
        };

        let encoded = serde_json::to_value(&result).unwrap();
        assert_eq!(
            (&encoded["columns"], &encoded["rows"]),
            (&part["columns"], &part["rows"]),
            "{file} is not in the encoder's canonical spelling"
        );
        checked += 1;
    }
    assert!(checked >= 8, "expected >=8 result fixtures, got {checked}");
}

#[test]
fn query_error_fixtures_match_parser_and_emitter_output() {
    let dir = wire_dir();
    let json_val = |d: &[ErrorDetail]| serde_json::to_value(d).expect("serialize");

    for (file, effective) in [
        (
            "query-parse-error.json",
            "last=15m service=kubelet | stats count( by host",
        ),
        ("query-parse-errors-two.json", "last=15m f=#a,#b"),
    ] {
        let text = std::fs::read_to_string(dir.join(file)).unwrap();
        let body: ErrorResponse = decode(file, &text);
        let expected: Vec<ErrorDetail> = trawl_core::parser::parse(effective)
            .expect_err("fixture does not parse")
            .iter()
            .map(|e| ErrorDetail {
                message: e.message.clone(),
                span: Some(ErrorSpan {
                    start: e.span.start,
                    end: e.span.end,
                }),
                label: e.label.clone(),
                hint: e.hint.clone(),
            })
            .collect();
        assert_eq!(body.error.code, ErrorCode::ParseError, "{file}");
        assert_eq!(body.error.message, expected[0].message, "{file}");
        assert_eq!(json_val(&body.error.details), json_val(&expected), "{file}");
    }

    for (file, error) in [
        (
            "query-validation-hint.json",
            trawl_core::emitter::EmitError::UnknownFunction {
                name: "countt".into(),
                suggestion: Some("count".into()),
            },
        ),
        (
            "query-validation-no-hint.json",
            trawl_core::emitter::EmitError::UnknownFunction {
                name: "nosuchfunc".into(),
                suggestion: None,
            },
        ),
    ] {
        let text = std::fs::read_to_string(dir.join(file)).unwrap();
        let body: ErrorResponse = decode(file, &text);
        assert_eq!(body.error.code, ErrorCode::ValidationError, "{file}");
        assert_eq!(body.error.message, error.to_string(), "{file}");
        assert_eq!(
            json_val(&body.error.details),
            json_val(&[ErrorDetail {
                message: error.message(),
                span: None,
                label: None,
                hint: error.hint(),
            }]),
            "{file}"
        );
    }
}

#[test]
fn live_snapshot_capped_fixture_matches_stream_aggregator_cap() {
    use trawl_core::stream::{AggregationCap, StreamPlan, compile_stream_plan};

    let text = std::fs::read_to_string(wire_dir().join("live-snapshot-capped.json")).unwrap();
    let frame: SnapshotFrame = decode("live-snapshot-capped.json", &text);
    let limit = AggregationCap::Groups.limit();
    assert_eq!(
        frame.capped,
        vec![SnapshotCap {
            cap: SnapshotCapKind::Groups,
            limit: u64::try_from(limit).unwrap(),
        }]
    );
    assert_eq!(
        frame.result.columns,
        [
            Column::new("service", ColumnType::String),
            Column::new("count", ColumnType::Integer),
        ]
    );

    let pipeline = trawl_core::parser::parse("* | stats count() by service")
        .unwrap()
        .pipeline;
    let StreamPlan::Aggregate {
        mut aggregation, ..
    } = compile_stream_plan(
        &pipeline,
        &trawl_core::pin_scope::PinScope::unpinned(),
        None,
    )
    .unwrap()
    else {
        panic!("stats compiles to an aggregate plan");
    };
    let ctx = trawl_core::context::EvalContext::capture();
    for i in 0..=limit {
        let event = serde_json::json!({ "service": format!("svc-{i}") });
        aggregation.feed_event(
            &trawl_core::row::from_json(event.as_object().unwrap()),
            &ctx,
        );
    }
    assert_eq!(aggregation.capped(), vec![AggregationCap::Groups]);
}
