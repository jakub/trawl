// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

mod common;

#[expect(
    clippy::too_many_lines,
    reason = "read_commands_render_populated_output and the_ack_audit_records_the_actor_and_never_the_note are one end-to-end scenario each"
)]
#[path = "catalog_pg_suite/catalog_surface.rs"]
mod catalog_surface;
#[path = "catalog_pg_suite/field_catalog.rs"]
mod field_catalog;
#[expect(
    clippy::too_many_lines,
    reason = "gc_dry_run_mutates_nothing_and_execution_audits_every_deleted_pin is one end-to-end scenario"
)]
#[path = "catalog_pg_suite/gc_pins.rs"]
mod gc_pins;
