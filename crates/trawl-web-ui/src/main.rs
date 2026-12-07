// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#![cfg_attr(
    test,
    allow(
        clippy::too_many_lines,
        reason = "ADR-0071 exempts test code from clippy::too_many_lines"
    )
)]

// Pure modules that don't touch Leptos/web-sys — keep them ungated so
// their tests run under plain `cargo test` on native.
mod api_error;
mod auth_return;
mod capacity_copy;
mod categorical;
mod chart_hint;
mod completion;
mod context_query;
mod dashboard_state;
mod drawer_query;
mod evidence_queue;
mod facets;
mod fetch_plan;
mod histogram;
pub mod history_export;
mod investigation_live;
mod investigation_log;
mod live_cap_copy;
mod notice_key;
mod offset;
mod perms;
mod query_error;
mod query_merge;
mod repin_flow;
mod repin_hint;
mod response_policy;
mod result_actions;
mod results_layout;
mod run_read;
mod schedule_edit;
mod schema_nav;
mod search_status;
mod search_url;
mod send_investigation;
mod series;
mod service_card_fmt;
mod severity_cell;
mod sort_label;
mod tone_vocab;

#[cfg(target_arch = "wasm32")]
mod api;

#[cfg(target_arch = "wasm32")]
mod download;

#[cfg(target_arch = "wasm32")]
mod app;

#[cfg(target_arch = "wasm32")]
mod components;

#[cfg(target_arch = "wasm32")]
mod interop;

#[cfg(target_arch = "wasm32")]
mod pages;

// `state` is ungated: its `app_mode` + `section` submodules are exercised
// by native `cargo test`; the leptos-backed submodules stay wasm32-gated.
mod state;

#[cfg(target_arch = "wasm32")]
fn main() {
    console_error_panic_hook::set_once();
    leptos::mount::mount_to_body(app::App);
}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    eprintln!(
        "trawl-web-ui is a wasm-only crate — build with `trunk build` or \
         `cargo check -p trawl-web-ui --target wasm32-unknown-unknown`"
    );
}
