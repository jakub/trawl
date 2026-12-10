// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#[path = "pure_suite_suite/canonicalize_no_tracing.rs"]
mod canonicalize_no_tracing;
#[path = "pure_suite_suite/check_config.rs"]
mod check_config;
#[path = "pure_suite_suite/ingest_rejection_alert_contract.rs"]
mod ingest_rejection_alert_contract;
#[path = "pure_suite_suite/live_chunk_calibration.rs"]
mod live_chunk_calibration;
#[path = "pure_suite_suite/no_exec_after_seal.rs"]
mod no_exec_after_seal;
#[path = "pure_suite_suite/panic_hook.rs"]
mod panic_hook;
#[path = "pure_suite_suite/profile_fuzz.rs"]
mod profile_fuzz;
#[cfg(unix)]
#[path = "pure_suite_suite/results_root.rs"]
mod results_root;
#[path = "pure_suite_suite/route_shape_guard.rs"]
mod route_shape_guard;
#[path = "pure_suite_suite/schema_probe_guard.rs"]
mod schema_probe_guard;
#[path = "pure_suite_suite/syslog_host_tz.rs"]
mod syslog_host_tz;
#[path = "pure_suite_suite/vector_service_gate_contract.rs"]
mod vector_service_gate_contract;
