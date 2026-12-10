// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Native contract test for the "move, not copy" split between the two
//! stylesheets. The chrome that fleet-ui components render lives in
//! `fleet-ui.css` alone: `main.css` may keep more-specific app overrides
//! (`.tabs .action`, `.svc-cell .status-dot`) but must not re-declare a
//! base rule or collide on a custom property. `css_chrome_parity.rs`
//! (in fleet-ui) guards the fleet-side presence of those rules; this
//! guards the app-side absence, which fleet-ui cannot see without
//! reaching into its own consumer.

use std::collections::BTreeSet;

const APP_CSS: &str = include_str!("../../styles/main.css");
const FLEET_CSS: &str = include_str!("../../../fleet-ui/styles/fleet-ui.css");

/// A rule-opening line begins at column 0 with a selector char and
/// contains its `{` on the same line. Continuation
/// lines of a multi-line selector group don't open a brace at column 0
/// and are skipped.
fn top_level_selectors(css: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for line in css.lines() {
        let Some(first) = line.chars().next() else {
            continue;
        };
        if !(first.is_ascii_alphabetic() || matches!(first, '.' | '#' | ':' | '*' | '[')) {
            continue;
        }
        let Some((prefix, _)) = line.split_once('{') else {
            continue;
        };
        for sel in prefix.split(',') {
            let sel = sel.trim();
            if !sel.is_empty() {
                out.insert(sel.to_owned());
            }
        }
    }
    out
}

/// Custom-property names (`--foo`) declared anywhere in a stylesheet.
fn custom_properties(css: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for line in css.lines() {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix("--") else {
            continue;
        };
        let name: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        // Must be a declaration (`--name:`), not a `var(--name)` usage.
        let after = rest[name.len()..].trim_start();
        if !name.is_empty() && after.starts_with(':') {
            out.insert(format!("--{name}"));
        }
    }
    out
}

#[test]
fn no_selector_defined_in_both_stylesheets() {
    let app = top_level_selectors(APP_CSS);
    let fleet = top_level_selectors(FLEET_CSS);
    assert!(!app.is_empty(), "parsed no selectors from main.css");
    assert!(!fleet.is_empty(), "parsed no selectors from fleet-ui.css");
    let dups: Vec<&String> = app.intersection(&fleet).collect();
    assert!(
        dups.is_empty(),
        "top-level selectors defined in BOTH fleet-ui.css and main.css \
         (the split must be a move, not a copy): {dups:?}"
    );
}

#[test]
fn no_custom_property_defined_in_both_stylesheets() {
    let app = custom_properties(APP_CSS);
    let fleet = custom_properties(FLEET_CSS);
    // fleet-ui.css owns the design tokens; a parser that stops matching
    // would let a real collision slip through as a vacuous pass.
    assert!(
        !fleet.is_empty(),
        "parsed no custom properties from fleet-ui.css"
    );
    let dups: Vec<&String> = app.intersection(&fleet).collect();
    assert!(
        dups.is_empty(),
        "custom properties defined in BOTH fleet-ui.css and main.css \
         (collisions risk cross-stylesheet override drift): {dups:?}"
    );
}

#[test]
fn app_control_fills_read_the_fill_token() {
    // fleet-ui's dark `--line` is a 10%-alpha white overlay and
    // `color-mix(<colour>, transparent)` multiplies alphas, so an app-side
    // fill written as `color-mix(in oklab, var(--line) N%, transparent)`
    // renders at .10 x N in dark mode (a 20% fill lands at 2%). App fills
    // read fleet-ui's per-theme `--fill` / `--fill-2` tokens instead.
    assert!(
        APP_CSS.contains("var(--fill)") || APP_CSS.contains("var(--fill-2)"),
        "expected the app control fills to read fleet-ui's --fill / --fill-2 tokens"
    );
    let strays: Vec<&str> = APP_CSS
        .match_indices("var(--line) ")
        .filter_map(|(i, m)| {
            let rest = &APP_CSS[i + m.len()..];
            let end = rest.find(')')?;
            rest[..end]
                .contains("transparent")
                .then(|| APP_CSS[i..i + m.len() + end].trim())
        })
        .collect();
    assert!(
        strays.is_empty(),
        "these mix fleet-ui's alpha dark `--line` against `transparent`, \
         collapsing the fill to a few percent in dark mode — read \
         `var(--fill)` / `var(--fill-2)` instead: {strays:#?}"
    );
}
