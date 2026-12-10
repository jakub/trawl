// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

mod common;

#[path = "request_limit/body_work.rs"]
mod body_work;
#[path = "request_limit/edge.rs"]
mod edge;
#[path = "request_limit/listener.rs"]
mod listener;
#[path = "request_limit/routes.rs"]
mod routes;
#[path = "request_limit/support.rs"]
mod support;
#[path = "request_limit/transport.rs"]
mod transport;

#[path = "observability_pg_suite/connection_budget.rs"]
mod connection_budget;
#[path = "observability_pg_suite/doctor_pg.rs"]
mod doctor_pg;
#[path = "observability_pg_suite/http_failure.rs"]
mod http_failure;
#[path = "observability_pg_suite/listener_timeouts.rs"]
mod listener_timeouts;
#[path = "observability_pg_suite/query_timing_roundtrip.rs"]
mod query_timing_roundtrip;
#[path = "observability_pg_suite/retained_event_debug.rs"]
mod retained_event_debug;
#[path = "observability_pg_suite/retained_event_redaction.rs"]
mod retained_event_redaction;
#[path = "observability_pg_suite/span_context.rs"]
mod span_context;

#[test]
fn common_sweep_guards_parse_own_database_name() {
    common::test_sweep_guards_parse_own_database_name();
}

#[test]
fn common_a_sweep_drops_one_batch_of_a_backlog() {
    common::test_a_sweep_drops_one_batch_of_a_backlog();
}

#[test]
fn common_publish_dir_once_has_one_winner_under_thread_contention() {
    common::test_publish_dir_once_has_one_winner_under_thread_contention();
}
