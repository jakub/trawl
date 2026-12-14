// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

mod common;

#[path = "http_api_suite/capabilities.rs"]
mod capabilities;
#[expect(
    clippy::too_many_lines,
    reason = "capacity_metrics_endpoint_exposes_query_scratch_and_role_series_only is one end-to-end scenario"
)]
#[path = "http_api_suite/capacity_metrics.rs"]
mod capacity_metrics;
#[expect(
    clippy::too_many_lines,
    reason = "the long tests run end to end over HTTPS against a booted trawld; every_handlers_route_judges_authority_before_request_shape is a route-by-authority matrix"
)]
#[path = "http_api_suite/core_http_api.rs"]
mod core_http_api;
#[path = "http_api_suite/dashboard_storage.rs"]
mod dashboard_storage;
#[path = "http_api_suite/dsl_admission.rs"]
mod dsl_admission;
#[expect(
    clippy::too_many_lines,
    reason = "pinned_where_let_hot_cold_and_stream_agree and severity_pin_agrees_hot_cold_and_stream each run a table of DSL cases"
)]
#[path = "http_api_suite/hot_query.rs"]
mod hot_query;
#[path = "http_api_suite/multi_service_source.rs"]
mod multi_service_source;
#[path = "http_api_suite/query_histogram.rs"]
mod query_histogram;
#[expect(
    clippy::too_many_lines,
    reason = "the child bodies regex_reservation_child and regex_batch_re2_child are one end-to-end scenario each"
)]
#[path = "http_api_suite/query_resources.rs"]
mod query_resources;
#[path = "http_api_suite/run_parquet_types.rs"]
mod run_parquet_types;
#[path = "http_api_suite/skills.rs"]
mod skills;
#[path = "http_api_suite/stream_caps.rs"]
mod stream_caps;
#[path = "http_api_suite/stream_typed.rs"]
mod stream_typed;
#[expect(
    clippy::too_many_lines,
    reason = "trigger_variants_survive_ingest_compact_query is one end-to-end scenario"
)]
#[path = "http_api_suite/timestamp_repair.rs"]
mod timestamp_repair;
#[path = "http_api_suite/typed_results.rs"]
mod typed_results;
#[path = "http_api_suite/unavailable_run_result.rs"]
mod unavailable_run_result_cases;
