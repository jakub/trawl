// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Accessible names for sort-header buttons (ADR-0029).

#![cfg_attr(
    not(target_arch = "wasm32"),
    allow(
        dead_code,
        reason = "components/sort_th.rs call these on wasm32; the native binary's main only prints a message, so on native only the unit tests use them"
    )
)]

/// `direction` is `None` when the column is not the sorted one, else
/// `Some(desc)` matching the sort tuple's descending flag.
pub fn sort_button_name(label: &str, direction: Option<bool>) -> String {
    match direction {
        None => format!("Sort by {label}"),
        Some(true) => format!("Sort by {label}, descending"),
        Some(false) => format!("Sort by {label}, ascending"),
    }
}

/// The glyph beside the label on the sorted column, `None` elsewhere.
/// Hidden from assistive technology: [`sort_button_name`] already says
/// the direction in words.
pub fn sort_arrow(direction: Option<bool>) -> Option<&'static str> {
    direction.map(|desc| if desc { "↓" } else { "↑" })
}
