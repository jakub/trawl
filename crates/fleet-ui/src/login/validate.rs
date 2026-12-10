// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure `<Login/>` logic: key validation + error precedence.

pub const KEY_REQUIRED: &str = "API key is required";

/// # Errors
/// Returns [`KEY_REQUIRED`] if `key` is empty or all whitespace.
pub fn validate_key(key: &str) -> Result<(), &'static str> {
    if key.trim().is_empty() {
        Err(KEY_REQUIRED)
    } else {
        Ok(())
    }
}

/// Combine the local (client-side validation) error with the external
/// (caller/server) error. Local wins: after a failed submit the user
/// must see the fresh validation message, not a stale server one.
#[must_use]
pub fn combined(local: Option<String>, external: Option<String>) -> Option<String> {
    local.or(external)
}
