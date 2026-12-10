// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! App-side mapping of trawl's domain vocabularies onto fleet-ui's
//! generic tone enums (ADR-0002).
//!
//! Only the wasm32 build consumes these mappers — on native they exist
//! purely so their tests run under plain `cargo test`.

#![cfg_attr(
    not(target_arch = "wasm32"),
    allow(
        dead_code,
        reason = "pages/nets.rs, pages/runs.rs and pages/health.rs call these on wasm32; the native binary's main only prints a message, so on native only the unit tests use them"
    )
)]

pub(crate) fn run_status_tone(status: &str) -> fleet_ui::StatusTone {
    match status {
        "success" => fleet_ui::StatusTone::Success,
        // `timeout` is a failed execution, not a soft warning, so it shares
        // the red `Error` tone. Do not split it onto its own yellow tone.
        "error" | "timeout" => fleet_ui::StatusTone::Error,
        "running" => fleet_ui::StatusTone::Running,
        _ => fleet_ui::StatusTone::Neutral,
    }
}

pub(crate) fn run_status_label(status: &str) -> &str {
    match status {
        "running" => "Running",
        "success" => "Succeeded",
        "error" => "Failed",
        "timeout" => "Timed out",
        _ => status,
    }
}

pub(crate) fn run_origin_label(origin: Option<&str>) -> Option<&str> {
    match origin? {
        "manual" => Some("Manual"),
        "scheduled" => None,
        other => Some(other),
    }
}

pub(crate) fn run_badge_tone(status: &str) -> fleet_ui::Tone {
    match run_status_tone(status) {
        fleet_ui::StatusTone::Success => fleet_ui::Tone::Success,
        fleet_ui::StatusTone::Error => fleet_ui::Tone::Danger,
        fleet_ui::StatusTone::Running => fleet_ui::Tone::Info,
        fleet_ui::StatusTone::Neutral => fleet_ui::Tone::Neutral,
    }
}

/// Callers sanitize the returned text before displaying unknown wire values.
pub(crate) fn repin_status_label(status: &str) -> &str {
    match status {
        "running" => "Running",
        "succeeded" => "Succeeded",
        "refused_needs_force" => "Refused: force required",
        "failed" => "Failed",
        "blocked" => "Blocked",
        _ => status,
    }
}
