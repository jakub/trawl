// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The Atmosphere knobs site.

use crate::theme::Theme;

pub const SHADER: &str = "meshGradient";

/// Light mesh stops: the floor plane (`--bg` `oklch(95.4% .005 248)` ≈
/// `#edf0f3`, ADR-0032), two panel-derived blue washes, and the
/// `--accent` / `--accent-soft` literals (#2a5c8a / #7ea6cc).
pub const LIGHT_COLORS: [&str; 5] = ["#edf0f3", "#e9eff6", "#c8d9ea", "#7ea6cc", "#2a5c8a"];

/// Dark mesh stops: the floor plane (`--bg` `oklch(18.9% .012 254)` ≈
/// `#101419`, ADR-0032), two deep blue washes, and the dark `--accent` /
/// `--accent-soft` literals (#5a9fd4 / #8fb8dc).
pub const DARK_COLORS: [&str; 5] = ["#101419", "#12202e", "#1d3a57", "#5a9fd4", "#8fb8dc"];

pub const SPEED: f64 = 0.15;

pub const DISTORTION: f64 = 0.8;

pub const SWIRL: f64 = 0.1;

pub const GRAIN_MIXER: f64 = 0.0;

pub const GRAIN_OVERLAY: f64 = 0.0;

#[must_use]
pub fn colors(theme: Theme) -> &'static [&'static str] {
    match theme {
        Theme::Light => &LIGHT_COLORS,
        Theme::Dark => &DARK_COLORS,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_plain_hex(s: &str) -> bool {
        s.len() == 7
            && s.starts_with('#')
            && s[1..]
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
    }

    #[test]
    fn every_stop_is_lowercase_six_digit_hex() {
        for stop in LIGHT_COLORS.iter().chain(DARK_COLORS.iter()) {
            assert!(
                is_plain_hex(stop),
                "palette stop `{stop}` must be lowercase #rrggbb — the \
                 vendored color parser has no oklch()/color-mix() path"
            );
        }
    }

    #[test]
    fn stop_counts_fit_the_mesh_gradient_uniform() {
        // meshGradientMeta.maxColorCount is 10; below 3 the mesh
        // degenerates into a flat wash.
        for palette in [&LIGHT_COLORS[..], &DARK_COLORS[..]] {
            assert!(
                (3..=10).contains(&palette.len()),
                "mesh palettes must carry 3..=10 stops, got {}",
                palette.len()
            );
        }
    }
}
