// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

mod common;

#[path = "request_limit/support.rs"]
mod support;

#[expect(
    clippy::too_many_lines,
    reason = "the two authority-before-shape tests are route tables; the two overwrite tests are one end-to-end scenario each"
)]
#[path = "investigations_pg_suite/investigations_api.rs"]
mod investigations_api;
#[expect(
    clippy::too_many_lines,
    reason = "a_key_whose_outcomes_wait_for_the_writer_* and a_keys_refused_captures_* are one end-to-end scenario each"
)]
#[path = "investigations_pg_suite/investigations_attach.rs"]
mod investigations_attach;
#[path = "investigations_pg_suite/investigations_evidence.rs"]
mod investigations_evidence;
#[path = "investigations_pg_suite/investigations_retention.rs"]
mod investigations_retention;
