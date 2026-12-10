// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tone {
    #[default]
    Neutral,
    Info,
    Success,
    Warn,
    Danger,
}

impl Tone {
    #[must_use]
    pub fn css_class(self) -> &'static str {
        match self {
            Self::Neutral => "neutral",
            Self::Info => "info",
            Self::Success => "success",
            Self::Warn => "warn",
            Self::Danger => "danger",
        }
    }
}

/// The base class is `bdg`, not `badge`, because fleet-ui.css already owns a
/// `.rail .it .badge` rule (the rail count chip) and a top-level `.badge`
/// rule would leak `display` / `text-transform` / `letter-spacing` into
/// that chip through the cascade.
#[must_use]
pub fn badge_class(tone: Tone) -> String {
    format!("bdg {}", tone.css_class())
}
