// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#[path = "duckdb_parity/complexity_emission_bounds.rs"]
mod complexity_emission_bounds;
#[path = "duckdb_parity/correlate_compose.rs"]
mod correlate_compose;
#[expect(
    clippy::too_many_lines,
    reason = "ADR-0071 exempts test code from clippy::too_many_lines"
)]
#[path = "duckdb_parity/filter_parity.rs"]
mod filter_parity;
#[path = "duckdb_parity/fold_table.rs"]
mod fold_table;
#[path = "duckdb_parity/pin_stage_parity.rs"]
mod pin_stage_parity;
#[path = "duckdb_parity/regex_class_parity.rs"]
mod regex_class_parity;
#[expect(
    clippy::too_many_lines,
    reason = "ADR-0071 exempts test code from clippy::too_many_lines"
)]
#[path = "duckdb_parity/scalar_parity.rs"]
mod scalar_parity;
#[path = "duckdb_parity/stage_parity.rs"]
mod stage_parity;
#[path = "duckdb_parity/timechart_on.rs"]
mod timechart_on_cases;
