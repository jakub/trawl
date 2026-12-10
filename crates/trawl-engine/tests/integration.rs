// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

mod common;

#[path = "integration_suite/capture_parquet.rs"]
mod capture_parquet;
#[path = "integration_suite/core_integration.rs"]
mod core_integration;
#[path = "integration_suite/extract_struct.rs"]
mod extract_struct;
#[path = "integration_suite/fixed_regex_sites.rs"]
mod fixed_regex_sites;
#[path = "integration_suite/footgun_hints.rs"]
mod footgun_hints;
#[path = "integration_suite/formatting_preserves_sql_results.rs"]
mod formatting_preserves_sql_results;
#[path = "integration_suite/glob_parity.rs"]
mod glob_parity;
#[path = "integration_suite/kv_tail_order.rs"]
mod kv_tail_order;
#[path = "integration_suite/kv_tail_timestamps.rs"]
mod kv_tail_timestamps;
#[path = "integration_suite/list_source_gate.rs"]
mod list_source_gate;
#[path = "integration_suite/parse_emit_prepare.rs"]
mod parse_emit_prepare;
#[expect(
    clippy::too_many_lines,
    reason = "every_column_type_is_stored_exactly_and_reads_back is one scenario whose 13-column fixture is written inline"
)]
#[path = "integration_suite/result_parquet.rs"]
mod result_parquet;
#[path = "integration_suite/row_cap.rs"]
mod row_cap;
#[path = "integration_suite/rust_tail_specials.rs"]
mod rust_tail_specials;
#[path = "integration_suite/schema_probe.rs"]
mod schema_probe;
#[path = "integration_suite/tree_depth.rs"]
mod tree_depth;
#[path = "integration_suite/typed_columns.rs"]
mod typed_columns;
