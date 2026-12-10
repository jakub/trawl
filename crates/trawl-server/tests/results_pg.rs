// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

mod common;

#[expect(
    clippy::too_many_lines,
    reason = "the helpers a_dropped_capture_holds_its_charges_* and a_capture_dropped_while_duckdb_executes_* are one scenario each"
)]
#[path = "results_pg_suite/results_abort.rs"]
mod results_abort;
#[path = "results_pg_suite/results_admission.rs"]
mod results_admission;
#[path = "results_pg_suite/results_cap.rs"]
mod results_cap;
#[expect(
    clippy::too_many_lines,
    reason = "a_queued_capture_is_cancellable_by_its_owner is one end-to-end scenario"
)]
#[path = "results_pg_suite/results_capture.rs"]
mod results_capture;
#[path = "results_pg_suite/results_compare.rs"]
mod results_compare;
#[path = "results_pg_suite/results_context.rs"]
mod results_context;
#[expect(
    clippy::too_many_lines,
    reason = "a_capture_whose_commit_is_undecided_at_shutdown_survives_the_restart is one end-to-end scenario"
)]
#[path = "results_pg_suite/results_lifecycle.rs"]
mod results_lifecycle;
#[path = "results_pg_suite/results_read.rs"]
mod results_read;
#[path = "results_pg_suite/results_sightings.rs"]
mod results_sightings;
#[path = "results_pg_suite/results_stable.rs"]
mod results_stable;
