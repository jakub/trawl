// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use crate::common;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, SubsecRound as _, TimeDelta, Utc};
use common::captured;
use indexmap::IndexMap;
use serde_json::json;
use trawl_api::value::Value;
use trawl_config::CaptureConfig;
use trawl_server::config::RateLimitConfig;
use trawl_server::hot_buffer::{HotBuffer, HotBufferConfig};
use trawl_server::ingest::envelope::{EnvelopeContext, canonicalize};
use trawl_server::ingest::pipeline::{PipelineWriter, ServiceBatch};
use trawl_server::ingest::producer::{Derivation, Producer};
use trawl_server::ingest::wal::WalWriter;

async fn assert_cancelled_caller_finishes_insert(
    task: tokio::task::JoinHandle<()>,
    hot: &HotBuffer,
    wal_root: &Path,
    entered: std::sync::mpsc::Receiver<()>,
    release: std::sync::mpsc::Sender<()>,
) {
    tokio::task::spawn_blocking(move || entered.recv_timeout(Duration::from_secs(10)).unwrap())
        .await
        .unwrap();
    let wal_files: Vec<_> = std::fs::read_dir(wal_root.join("prod"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "ndjson"))
        .collect();
    assert_eq!(wal_files.len(), 1, "the paused batch is already durable");
    let rows = std::fs::read_to_string(&wal_files[0])
        .unwrap()
        .lines()
        .count();
    assert_eq!(
        rows, 2,
        "identical accepted payloads remain separate events"
    );
    assert_eq!(hot.event_count(), 0, "the pause precedes hot insertion");

    let publication = hot.publication();
    let reader = tokio::time::timeout(Duration::from_secs(1), publication.read())
        .await
        .expect("ingestion permits concurrent query readers")
        .unwrap();
    drop(reader);

    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let mut writer = Box::pin(publication.write());
    assert!(
        tokio::time::timeout(Duration::from_millis(30), writer.as_mut())
            .await
            .is_err(),
        "cancelling the caller must not admit a compactor before hot insertion"
    );
    release.send(()).unwrap();
    let _writer = tokio::time::timeout(Duration::from_secs(5), writer)
        .await
        .expect("the queued writer must enter after hot insertion");
    assert_eq!(hot.event_count(), rows);
    let batch_id = format!(
        "prod/{}",
        wal_files[0].file_stem().unwrap().to_str().unwrap()
    );
    hot.drain(&[&batch_id]);
    assert_eq!(
        hot.event_count(),
        0,
        "the WAL batch cannot arrive after its drain"
    );
}

#[tokio::test]
async fn cancelled_syslog_caller_keeps_wal_and_hot_insert_together() {
    let root = tempfile::tempdir().unwrap();
    let hot = Arc::new(HotBuffer::new(HotBufferConfig {
        max_events: 100,
        max_bytes: 100_000,
    }));
    let wal = Arc::new(WalWriter::new(root.path().join("wal")));
    let pipeline = Arc::new(PipelineWriter::new(wal.clone(), Some(hot.clone()), None));
    let (entered, release) = pipeline.pause_next_insert_for_test();
    let mut batch = ServiceBatch::default();
    let event = serde_json::json!({"service": "syslog", "message": "same payload"})
        .as_object()
        .unwrap()
        .clone();
    batch.push(event.clone());
    batch.push(event);
    let batches = IndexMap::from([(("prod".into(), "syslog".into()), batch)]);
    let task = tokio::spawn(async move {
        assert_eq!(
            tokio::task::spawn_blocking(move || pipeline.write(pipeline.admit_for_test(batches)))
                .await
                .unwrap(),
            2
        );
    });
    assert_cancelled_caller_finishes_insert(task, &hot, wal.dir(), entered, release).await;
}

#[tokio::test]
async fn cancelled_http_handler_keeps_wal_and_hot_insert_together() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let server = common::setup_in_dir_with_data(
        root.path(),
        data.to_str().unwrap().to_owned(),
        trawl_server::config::RateLimitConfig::default(),
    )
    .await;
    let verified = fleet_auth::KeyStore::from_pool(server.fleet_pool.clone())
        .verify_key(&server.ingest_token)
        .await
        .unwrap();
    let hot = server.state.query.hot_buffer.as_ref().unwrap().clone();
    let wal = server.state.ingest.wal_writer.as_ref().unwrap().clone();
    let pipeline = server.state.ingest.pipeline.as_ref().unwrap();
    let (entered, release) = pipeline.pause_next_insert_for_test();
    let state = server.state.clone();
    let task = tokio::spawn(async move {
        let response = trawl_server::ingest::handler::ingest(
            axum::extract::State(state),
            trawl_server::ingest::handler::IngestKey::new(verified).unwrap(),
            axum::Extension("127.0.0.1:12345".parse().unwrap()),
            axum::http::HeaderMap::new(),
            Ok(axum::body::Bytes::from_static(
                b"{\"service\":\"http\",\"message\":\"same payload\"}\n{\"service\":\"http\",\"message\":\"same payload\"}\n",
            )),
        )
        .await
        .unwrap();
        assert_eq!(response.0.accepted, 2);
    });
    assert_cancelled_caller_finishes_insert(task, &hot, wal.dir(), entered, release).await;
}

fn counter(handle: &metrics_exporter_prometheus::PrometheusHandle, series: &str) -> u64 {
    let rendered = handle.render();
    rendered
        .lines()
        .find_map(|line| {
            let (name, value) = line.rsplit_once(' ')?;
            (name == series).then(|| value.parse().expect("integer counter sample"))
        })
        .unwrap_or_else(|| panic!("missing series {series} in {rendered}"))
}

async fn rendered(error: trawl_server::error::ServerError) -> (axum::http::StatusCode, String) {
    use axum::response::IntoResponse;
    let response = error.into_response();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

async fn assert_redacted_wal_500(error: trawl_server::error::ServerError, private: &[&str]) {
    let (status, body) = rendered(error).await;
    assert_eq!(status, axum::http::StatusCode::INTERNAL_SERVER_ERROR);
    assert!(body.contains("internal server error"), "{body}");
    for text in private {
        assert!(!body.contains(text), "{text:?} leaked into {body}");
    }
}

#[tokio::test]
async fn http_handler_wal_failure_emits_rejections_and_publishes_only_successful_groups() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let server = common::setup_in_dir_with_data(
        root.path(),
        data.to_str().unwrap().to_owned(),
        trawl_server::config::RateLimitConfig::default(),
    )
    .await;
    let verified = fleet_auth::KeyStore::from_pool(server.fleet_pool.clone())
        .verify_key(&server.ingest_token)
        .await
        .unwrap();
    let mut state = server.state.clone();
    state.ingest.envs = vec!["prod".to_owned(), "blocked".to_owned()].into();
    let hot = state.query.hot_buffer.as_ref().unwrap().clone();
    let wal = state.ingest.wal_writer.as_ref().unwrap().clone();
    std::fs::write(wal.dir().join("blocked"), b"retain this obstruction").unwrap();
    assert_eq!(hot.event_count(), 0);

    let metrics = common::test_metrics_handle();
    trawl_server::metrics::init_operational_alert_metrics();
    let rejected_series = "trawl_ingest_events_rejected_total{reason=\"wal_failure\"}";
    let rejected_before = counter(&metrics, rejected_series);
    let discarded_before = counter(
        &metrics,
        trawl_server::metrics::SYSLOG_WAL_EVENTS_DISCARDED_TOTAL,
    );
    let error = trawl_server::ingest::handler::ingest(
        axum::extract::State(state),
        trawl_server::ingest::handler::IngestKey::new(verified).unwrap(),
        axum::Extension("127.0.0.1:12345".parse().unwrap()),
        axum::http::HeaderMap::new(),
        Ok(axum::body::Bytes::from_static(
            b"{\"env\":\"prod\",\"service\":\"before\",\"id\":1}\n\
              {\"env\":\"blocked\",\"service\":\"failed\",\"id\":2}\n\
              {\"env\":\"blocked\",\"service\":\"failed\",\"id\":3}\n\
              {\"env\":\"blocked\",\"service\":\"failed\",\"id\":4}\n\
              {\"env\":\"prod\",\"service\":\"after\",\"id\":5}\n\
              {\"env\":\"prod\",\"service\":\"after\",\"id\":6}\n",
        )),
    )
    .await
    .unwrap_err();
    assert_redacted_wal_500(error, &["blocked", "WAL", "os error"]).await;
    assert_eq!(counter(&metrics, rejected_series) - rejected_before, 3);
    assert_eq!(
        counter(
            &metrics,
            trawl_server::metrics::SYSLOG_WAL_EVENTS_DISCARDED_TOTAL
        ) - discarded_before,
        0
    );

    let mut durable = Vec::new();
    let files: Vec<_> = std::fs::read_dir(wal.dir().join("prod"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(files.len(), 2);
    for path in files {
        assert_eq!(path.extension().unwrap(), "ndjson");
        durable.extend(
            std::fs::read_to_string(path)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()),
        );
    }
    let mut durable_ids: Vec<_> = durable
        .iter()
        .map(|event| event["id"].as_u64().unwrap())
        .collect();
    durable_ids.sort_unstable();
    assert_eq!(durable_ids, [1, 5, 6]);
    assert!(durable.iter().all(|event| event["env"] == "prod"));
    assert_eq!(hot.event_count(), 3);
    let scratch = trawl_server::hot_buffer::TestScratch::new();
    let snapshot = hot.snapshot(&scratch).unwrap().unwrap();
    let mut hot_ids: Vec<_> = std::fs::read_to_string(snapshot.path())
        .unwrap()
        .lines()
        .map(|line| {
            serde_json::from_str::<serde_json::Value>(line).unwrap()["id"]
                .as_u64()
                .unwrap()
        })
        .collect();
    hot_ids.sort_unstable();
    assert_eq!(hot_ids, durable_ids);
    assert_eq!(
        std::fs::read(wal.dir().join("blocked")).unwrap(),
        b"retain this obstruction"
    );
}

async fn ingest_server() -> (
    tempfile::TempDir,
    common::TestServer,
    fleet_auth::VerifiedKey,
) {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let server = common::setup_in_dir_with_data(
        root.path(),
        data.to_str().unwrap().to_owned(),
        trawl_server::config::RateLimitConfig::default(),
    )
    .await;
    let verified = fleet_auth::KeyStore::from_pool(server.fleet_pool.clone())
        .verify_key(&server.ingest_token)
        .await
        .unwrap();
    (root, server, verified)
}

/// The `id` of every event in `hot`, in snapshot order.
fn hot_ids(hot: &HotBuffer) -> Vec<u64> {
    let scratch = trawl_server::hot_buffer::TestScratch::new();
    let Some(snapshot) = hot.snapshot(&scratch).unwrap() else {
        return Vec::new();
    };
    std::fs::read_to_string(snapshot.path())
        .unwrap()
        .lines()
        .map(|line| {
            serde_json::from_str::<serde_json::Value>(line).unwrap()["id"]
                .as_u64()
                .unwrap()
        })
        .collect()
}

/// Every `.ndjson` and `.tmp` file in `dir`.
fn wal_entries(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext == "ndjson" || ext == "tmp")
        })
        .collect()
}

/// Post `body` with every env in `envs` already durable and one directory
/// sync failing, which is the first env's directory sync after its links.
/// That env holds 3 events in two groups, all of them rejected. Returns the
/// hot buffer's event ids.
async fn ingest_with_env_sync_failure(envs: &[&str], body: &'static [u8]) -> Vec<u64> {
    let (_root, server, verified) = ingest_server().await;
    let mut state = server.state.clone();
    state.ingest.envs = envs
        .iter()
        .map(|&env| env.to_owned())
        .collect::<Vec<_>>()
        .into();
    let hot = state.query.hot_buffer.as_ref().unwrap().clone();
    let wal = state.ingest.wal_writer.as_ref().unwrap().clone();
    // A write into a new env syncs the WAL root, which would take the
    // injected failure.
    for env in envs {
        std::fs::remove_file(wal.write(env, "warm", b"{}\n").unwrap()).unwrap();
    }

    let metrics = common::test_metrics_handle();
    trawl_server::metrics::init_operational_alert_metrics();
    let rejected_series = "trawl_ingest_events_rejected_total{reason=\"wal_failure\"}";
    let sync_series = "trawl_wal_durability_failures_total{operation=\"parent_directory_sync\"}";
    let rejected_before = counter(&metrics, rejected_series);
    let sync_before = counter(&metrics, sync_series);
    wal.fail_next_directory_sync_for_test();
    let error = trawl_server::ingest::handler::ingest(
        axum::extract::State(state),
        trawl_server::ingest::handler::IngestKey::new(verified).unwrap(),
        axum::Extension("127.0.0.1:12345".parse().unwrap()),
        axum::http::HeaderMap::new(),
        Ok(axum::body::Bytes::from_static(body)),
    )
    .await
    .unwrap_err();
    assert_redacted_wal_500(error, &["injected", "directory", "failed", "WAL"]).await;
    assert_eq!(counter(&metrics, sync_series) - sync_before, 1);
    assert_eq!(counter(&metrics, rejected_series) - rejected_before, 3);
    let failed = wal_entries(&wal.dir().join(envs[0]));
    assert!(
        failed.is_empty(),
        "the failed env keeps no file: {failed:?}"
    );
    for env in &envs[1..] {
        assert_eq!(wal_entries(&wal.dir().join(env)).len(), 1, "{env}");
    }
    hot_ids(&hot)
}

#[tokio::test]
async fn one_env_sync_failure_rejects_every_group_of_that_env() {
    let published = Box::pin(ingest_with_env_sync_failure(
        &["prod"],
        b"{\"env\":\"prod\",\"service\":\"one\",\"id\":1}\n\
          {\"env\":\"prod\",\"service\":\"two\",\"id\":2}\n\
          {\"env\":\"prod\",\"service\":\"two\",\"id\":3}\n",
    ))
    .await;
    assert!(published.is_empty(), "{published:?}");
}

#[tokio::test]
async fn second_env_survives_an_env_sync_failure() {
    let published = Box::pin(ingest_with_env_sync_failure(
        &["prod", "lab"],
        b"{\"env\":\"prod\",\"service\":\"one\",\"id\":1}\n\
          {\"env\":\"lab\",\"service\":\"kept\",\"id\":4}\n\
          {\"env\":\"prod\",\"service\":\"two\",\"id\":2}\n\
          {\"env\":\"lab\",\"service\":\"kept\",\"id\":5}\n\
          {\"env\":\"prod\",\"service\":\"two\",\"id\":3}\n",
    ))
    .await;
    assert_eq!(published, [4, 5]);
}

#[tokio::test]
async fn a_batch_publishes_in_request_order() {
    use trawl_server::bus::{EventBus as _, EventSubscriber as _};

    let (_root, server, verified) = ingest_server().await;
    let mut state = server.state.clone();
    state.ingest.envs = vec!["prod".to_owned(), "lab".to_owned()].into();
    let hot = state.query.hot_buffer.as_ref().unwrap().clone();
    let mut bus = state.ingest.event_bus.as_ref().unwrap().subscribe();
    let response = trawl_server::ingest::handler::ingest(
        axum::extract::State(state),
        trawl_server::ingest::handler::IngestKey::new(verified).unwrap(),
        axum::Extension("127.0.0.1:12345".parse().unwrap()),
        axum::http::HeaderMap::new(),
        Ok(axum::body::Bytes::from_static(
            b"{\"env\":\"prod\",\"service\":\"a\",\"id\":1}\n\
              {\"env\":\"lab\",\"service\":\"b\",\"id\":2}\n\
              {\"env\":\"prod\",\"service\":\"c\",\"id\":3}\n",
        )),
    )
    .await
    .unwrap();
    assert_eq!(response.0.accepted, 3);
    assert_eq!(hot_ids(&hot), [1, 2, 3]);
    let mut published = Vec::new();
    while let Some(batch) = bus.try_recv() {
        let batch = batch.unwrap();
        let (env, stem) = batch.batch_id.split_once('/').unwrap();
        assert!(stem.starts_with(&format!("{}_", batch.service)), "{stem}");
        published.push(format!("{env}/{}", batch.service));
    }
    assert_eq!(published, ["prod/a", "lab/b", "prod/c"]);
}

#[test]
fn waiting_http_ingest_leaves_blocking_pool_available() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let server = common::setup_in_dir_with_data(
            root.path(),
            data.to_str().unwrap().to_owned(),
            trawl_server::config::RateLimitConfig::default(),
        )
        .await;
        let verified = fleet_auth::KeyStore::from_pool(server.fleet_pool.clone())
            .verify_key(&server.ingest_token)
            .await
            .unwrap();
        let hot = server.state.query.hot_buffer.as_ref().unwrap().clone();
        let publication = hot.publication();
        let writer = publication.write().await;
        let mut request = Box::pin(trawl_server::ingest::handler::ingest(
            axum::extract::State(server.state.clone()),
            trawl_server::ingest::handler::IngestKey::new(verified).unwrap(),
            axum::Extension("127.0.0.1:12345".parse().unwrap()),
            axum::http::HeaderMap::new(),
            Ok(axum::body::Bytes::from_static(
                b"{\"service\":\"http-a\",\"message\":\"wait\"}\n\
                  {\"service\":\"http-b\",\"message\":\"wait\"}\n\
                  {\"service\":\"http-c\",\"message\":\"wait\"}\n",
            )),
        ));
        assert!(
            tokio::time::timeout(Duration::from_millis(30), request.as_mut())
                .await
                .is_err(),
            "ingestion waits for publication"
        );
        tokio::time::timeout(Duration::from_secs(5), tokio::task::spawn_blocking(|| ()))
            .await
            .expect("waiting HTTP requests must leave the only blocking thread available")
            .unwrap();
        drop(writer);
        let response = tokio::time::timeout(Duration::from_secs(5), request)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(response.0.accepted, 3);
        assert_eq!(hot.event_count(), 3);
    });
}

#[tokio::test]
async fn pending_rollup_does_not_reject_ingest() {
    let root = tempfile::tempdir().unwrap();
    let hot = Arc::new(HotBuffer::new(HotBufferConfig {
        max_events: 100,
        max_bytes: 100_000,
    }));
    let publication = hot.publication();
    let marker = root.path().join(".rollup-syslog");
    std::fs::write(&marker, "unfinished").unwrap();
    {
        let _writer = publication.write().await;
        drop(publication.mark_rollup(&marker));
    }
    assert!(publication.read().await.is_err());
    let pipeline = PipelineWriter::new(
        Arc::new(WalWriter::new(root.path().join("wal"))),
        Some(hot.clone()),
        None,
    );
    let mut batch = ServiceBatch::default();
    batch.push(serde_json::Map::new());
    let batches = IndexMap::from([(("prod".into(), "syslog".into()), batch)]);
    assert_eq!(
        tokio::time::timeout(
            Duration::from_secs(5),
            tokio::task::spawn_blocking(move || pipeline.write(pipeline.admit_for_test(batches))),
        )
        .await
        .unwrap()
        .unwrap(),
        1
    );
    assert_eq!(hot.event_count(), 1);
    assert!(publication.read().await.is_err());
}

async fn query_rows(server: &common::TestServer, dsl: &str) -> Vec<Row> {
    let response = common::harness_client_builder()
        .build()
        .unwrap()
        .post(format!("{}/api/v1/query", server.url))
        .bearer_auth(&server.analyst_token)
        .json(&trawl_api::QueryRequest {
            query: dsl.to_owned(),
            limit: Some(10_000),
            offset: None,
            histogram: false,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{dsl}: {:?}", response.text().await);
    let result = response
        .json::<trawl_api::QueryResponse>()
        .await
        .unwrap()
        .result;
    let names: Vec<String> = result.columns.iter().map(|c| c.name.clone()).collect();
    result
        .rows
        .into_iter()
        .map(|row| names.iter().cloned().zip(row).collect())
        .collect()
}

type Row = std::collections::BTreeMap<String, Value>;

fn instant(value: &Value) -> DateTime<Utc> {
    match value {
        Value::String(text) => DateTime::parse_from_rfc3339(text)
            .unwrap_or_else(|e| panic!("{text}: {e}"))
            .to_utc(),
        other => panic!("not a timestamp: {other:?}"),
    }
}

fn repairs(row: &Row) -> Vec<&str> {
    match row.get("_repairs") {
        Some(Value::String(codes)) => codes.split(',').collect(),
        _ => Vec::new(),
    }
}

fn files_named(root: &Path, name: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.file_name().is_some_and(|n| n == name) {
                found.push(path);
            }
        }
    }
    found
}

fn assert_stored_at_arrival(
    rows: &[Row],
    sent: DateTime<Utc>,
    arrived: std::ops::RangeInclusive<DateTime<Utc>>,
    label: &str,
) {
    assert_eq!(rows.len(), 1, "{label}: exactly once: {rows:?}");
    let row = &rows[0];
    assert!(
        arrived.contains(&instant(&row["_time"])),
        "{label}: `_time` is the arrival: {row:?}"
    );
    assert_eq!(row["_time"], row["_ingested"], "{label}: arrival filled it");
    assert!(
        repairs(row).contains(&"time.ahead_of_arrival"),
        "{label}: {row:?}"
    );
    assert_eq!(
        instant(&row["timestamp"]),
        sent,
        "{label}: the sender's time stays as its column"
    );
}

/// The real rollup skips today and compaction has no clock seam, so the
/// day-file leg moves the compacted hourly file to the name the rollup
/// writes, `{day}/{service}.parquet`.
#[tokio::test(flavor = "multi_thread")]
async fn ahead_of_arrival_event_is_found_by_last_after_compaction_and_rollup() {
    let (fixture, server) =
        captured::Restartable::boot(RateLimitConfig::default(), CaptureConfig::default(), |_| {})
            .await;
    let before = Utc::now();
    let sent = DateTime::from_timestamp((before + TimeDelta::hours(3)).timestamp(), 0).unwrap();
    captured::ingest(
        &server,
        &[
            json!({"service": "ahead", "host": "h", "message": "m",
                   "timestamp": sent.format("%Y-%m-%dT%H:%M:%SZ").to_string()}),
            json!({"service": "recent", "host": "h", "message": "r"}),
        ],
    )
    .await;
    let arrived = before..=Utc::now();
    captured::compact(&server, &fixture.disk).await;
    let hot = server.state.query.hot_buffer.as_ref().unwrap();
    assert_eq!(hot.event_count(), 0, "both events are stored, not hot");

    let rows = query_rows(&server, "service=ahead last=15m").await;
    assert_stored_at_arrival(&rows, sent, arrived.clone(), "hourly");

    let prod = Path::new(&fixture.disk.data).join("prod");
    let [hourly] = files_named(&prod, "ahead.parquet").try_into().unwrap();
    let hour_dir = hourly.parent().unwrap();
    assert!(
        hour_dir.join("recent.parquet").exists(),
        "the recent directory"
    );
    let daily = hour_dir.parent().unwrap().join("ahead.parquet");
    std::fs::rename(&hourly, &daily).unwrap();

    let rows = query_rows(&server, "service=ahead last=15m").await;
    assert_stored_at_arrival(&rows, sent, arrived, "daily");
    let rows = query_rows(&server, "last=15m").await;
    for service in ["ahead", "recent"] {
        let found = rows
            .iter()
            .filter(|row| row["service"] == Value::String(service.to_owned()))
            .count();
        assert_eq!(found, 1, "{service} once from the day's mixed files");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn preexisting_future_time_is_not_rewritten() {
    let now = Utc::now().trunc_subsecs(6);
    let future = now + TimeDelta::hours(3);
    let planted = future.to_rfc3339_opts(SecondsFormat::Micros, true);
    let (fixture, server) = captured::Restartable::boot(
        RateLimitConfig::default(),
        CaptureConfig::default(),
        |data| {
            let arrival = now.to_rfc3339_opts(SecondsFormat::Micros, true);
            let envs = ["prod".to_owned()];
            let derivation = Derivation::defaults();
            let ctx = EnvelopeContext {
                arrival: &arrival,
                arrival_instant: now,
                envs: &envs,
                default_env: "prod",
                producer: Producer::Http {
                    peer_host: "10.0.4.55",
                    peer_is_trusted_relay: false,
                },
                derivation: &derivation,
            };
            let event = json!({"service": "planted", "env": "prod", "host": "h",
                               "message": "m", "_time": arrival});
            let mut canonical = canonicalize(event.as_object().unwrap(), &ctx).unwrap();
            assert!(canonical.repairs.is_empty(), "{:?}", canonical.repairs);
            canonical.obj.insert("_time".into(), json!(planted));
            let mut batch = ServiceBatch::default();
            batch.push(canonical.obj);
            let wal = Path::new(data).parent().unwrap().join("wal");
            let pipeline = PipelineWriter::new(Arc::new(WalWriter::new(wal)), None, None);
            let batches = IndexMap::from([(("prod".into(), "planted".into()), batch)]);
            assert_eq!(pipeline.write(pipeline.admit_for_test(batches)), 1);

            captured::seed_partition(
                data,
                &format!("prod/{}", now.format("%Y-%m-%d/%H")),
                "stored",
                &[captured::Event {
                    time: future,
                    host: "h".into(),
                    message: "stored".into(),
                }],
            );
        },
    )
    .await;
    let hot = server.state.query.hot_buffer.as_ref().unwrap();
    assert_eq!(hot.event_count(), 1, "hydration took the planted batch");

    let kept = |rows: &[Row], label: &str| {
        assert_eq!(rows.len(), 1, "{label}: {rows:?}");
        assert_eq!(rows[0]["_time"], Value::String(planted.clone()), "{label}");
        assert!(
            !repairs(&rows[0]).contains(&"time.ahead_of_arrival"),
            "{label}: {rows:?}"
        );
    };
    kept(
        &query_rows(&server, "service=planted last=15m").await,
        "hydrated",
    );
    captured::compact(&server, &fixture.disk).await;
    assert_eq!(hot.event_count(), 0, "the planted batch is stored, not hot");
    kept(
        &query_rows(&server, "service=planted last=15m").await,
        "compacted",
    );
    kept(
        &query_rows(&server, "service=stored last=15m").await,
        "parquet",
    );
}
