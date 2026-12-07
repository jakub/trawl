// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! [`repin_command_hint`] mirrors `trawl-cli/src/schema.rs`'s
//! `render_verdict` remedy line, down to the refusal rule.
//! [`repin_is_running`] / [`repin_is_terminal`] mirror the closed
//! status vocabulary in `crates/trawl-server/src/store/repin.rs`
//! (`RepinJobStatus`), which is the authority.

#![cfg_attr(
    not(target_arch = "wasm32"),
    allow(
        dead_code,
        reason = "components/field_case_drawer.rs call these on wasm32; the native binary's main only prints a message, so on native only the unit tests use them"
    )
)]

use trawl_core::sanitize::sanitize_display_text;

/// The one non-terminal status. Every other spelling — including a
/// status a future server adds — is terminal, so an unknown value stops
/// polling and renders verbatim rather than spinning forever.
const STATUS_RUNNING: &str = "running";

/// Mirrors the CLI's sentence, minus its `trawl schema field` pointer.
pub const REPIN_HINT_REFUSED: &str = "This field's name cannot be safely embedded in a command \
     line (it does not survive display sanitisation, or it begins with `-` and would be read as a \
     flag), so no repin command is shown — take the exact name from GET /api/v1/schema/field \
     before running `trawl schema repin`.";

/// Two names get no command, matching the CLI exactly:
/// - one that does not survive display sanitisation, because the
///   sanitised spelling is a different string and would repin something
///   else (or nothing);
/// - one starting with `-`, which the argument parser reads as a flag
///   however it is quoted.
#[must_use]
pub fn repin_command_hint(field: &str, suggested_to: &str) -> Option<String> {
    let shown = sanitize_display_text(field);
    if shown != field || field.starts_with('-') {
        return None;
    }
    Some(format!(
        "trawl schema repin {} --to {} --dry-run",
        shell_quote(&shown),
        suggested_to.to_ascii_lowercase()
    ))
}

#[must_use]
pub fn repin_is_running(status: &str) -> bool {
    status == STATUS_RUNNING
}

#[must_use]
pub fn repin_is_terminal(status: &str) -> bool {
    !repin_is_running(status)
}

/// One hint string split into display segments: `(is_code, text)`, where
/// a backtick-delimited run is code and the ticks themselves are gone.
#[must_use]
pub fn hint_segments(hint: &str) -> Vec<(bool, String)> {
    let mut segments = Vec::new();
    let mut rest = hint;
    while let Some(open) = rest.find('`') {
        let Some(close) = rest[open + 1..].find('`').map(|i| open + 1 + i) else {
            break;
        };
        if open > 0 {
            segments.push((false, rest[..open].to_string()));
        }
        segments.push((true, rest[open + 1..close].to_string()));
        rest = &rest[close + 1..];
    }
    if !rest.is_empty() {
        segments.push((false, rest.to_string()));
    }
    segments
}

/// Mirrors the CLI's `shell_quote`.
fn shell_quote(arg: &str) -> String {
    let bare = !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if bare {
        arg.to_owned()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        REPIN_HINT_REFUSED, hint_segments, repin_command_hint, repin_is_running, repin_is_terminal,
    };

    #[test]
    fn hint_segments_lift_the_ticks_out_of_the_text() {
        assert_eq!(
            hint_segments("no markup here"),
            vec![(false, "no markup here".to_string())]
        );
        assert_eq!(
            hint_segments("run `trawl schema repin` first"),
            vec![
                (false, "run ".to_string()),
                (true, "trawl schema repin".to_string()),
                (false, " first".to_string()),
            ]
        );
        assert!(REPIN_HINT_REFUSED.contains('`'));
        let segments = hint_segments(REPIN_HINT_REFUSED);
        assert!(segments.iter().any(|(code, _)| *code), "no code run found");
        for (_, text) in &segments {
            assert!(!text.contains('`'), "a tick survived into {text:?}");
        }
        let flattened: String = segments.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(flattened, REPIN_HINT_REFUSED.replace('`', ""));
        assert_eq!(
            hint_segments("a `dangling tick"),
            vec![(false, "a `dangling tick".to_string())]
        );
    }

    #[test]
    fn ordinary_names_get_a_bare_command() {
        assert_eq!(
            repin_command_hint("duration", "VARCHAR").as_deref(),
            Some("trawl schema repin duration --to varchar --dry-run")
        );
        assert_eq!(
            repin_command_hint("http.status_code", "BIGINT").as_deref(),
            Some("trawl schema repin http.status_code --to bigint --dry-run")
        );
    }

    #[test]
    fn shell_active_names_are_quoted() {
        assert_eq!(
            repin_command_hint("a b", "varchar").as_deref(),
            Some("trawl schema repin 'a b' --to varchar --dry-run")
        );
        assert_eq!(
            repin_command_hint("a;rm -rf /", "varchar").as_deref(),
            Some("trawl schema repin 'a;rm -rf /' --to varchar --dry-run")
        );
        assert_eq!(
            repin_command_hint("it's", "varchar").as_deref(),
            Some(r"trawl schema repin 'it'\''s' --to varchar --dry-run")
        );
    }

    #[test]
    fn unrenderable_or_flag_shaped_names_get_no_command() {
        assert_eq!(repin_command_hint("dur\u{202e}ation", "varchar"), None);
        assert_eq!(repin_command_hint("dur\u{200b}ation", "varchar"), None);
        assert_eq!(repin_command_hint("-x", "varchar"), None);
        assert_eq!(repin_command_hint("--to", "varchar"), None);
    }

    #[test]
    fn only_running_is_non_terminal() {
        for status in [
            "succeeded",
            "failed",
            "refused_needs_force",
            "blocked",
            "cancelled",
            // not in the vocabulary — a future server's spelling
            "something_new",
        ] {
            assert!(!repin_is_running(status), "{status}");
            assert!(repin_is_terminal(status), "{status}");
        }
        assert!(repin_is_running("running"));
        assert!(!repin_is_terminal("running"));
    }
}
