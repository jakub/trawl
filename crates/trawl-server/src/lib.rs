// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! trawl-server: the trawld daemon.
#![cfg_attr(
    test,
    allow(
        clippy::too_many_lines,
        reason = "long unit-test items are case tables, such as source's service_pins_boolean_matrix, or one end-to-end scenario per test"
    )
)]

pub mod admission;
pub mod audit;
pub mod boot;
pub mod bus;
pub mod capabilities;
pub mod capacity;
pub mod catalog;
pub mod config;
pub mod config_check;
pub mod deadline;
pub mod doctor;
pub mod engine_sample;
pub(crate) mod env_dirs;
pub mod epoch;
pub mod error;
pub(crate) mod from_saved;
pub mod handlers;
pub mod histogram;
mod history_params;
pub mod hot_buffer;
pub mod ingest;
pub mod investigations;
#[cfg(test)]
mod layout_guard;
pub mod live;
pub mod metrics;
pub mod monitor;
#[cfg(unix)]
pub mod owner_only;
pub(crate) mod ping;
pub mod policy;
pub mod pool;
pub mod prepare;
pub mod publication;
pub mod query_log;
pub mod query_timing;
pub mod rate_limit;
pub mod repin;
pub mod report_window;
pub mod results;
pub mod retention;
pub mod scheduler;
pub mod schema_refresh;
pub(crate) mod shape;
pub mod shutdown;
mod skills;
pub(crate) mod source;
pub mod state;
pub mod stats;
pub mod store;
pub mod syslog;
pub mod telemetry;
#[cfg(test)]
pub(crate) mod test_events;
#[cfg(any(test, feature = "test-support"))]
pub mod test_timing;
pub mod tls;
pub mod tracker;
pub mod transport;

#[cfg(test)]
#[path = "../../fleet-auth/tests/support/answer_hold.rs"]
pub(crate) mod answer_hold;
