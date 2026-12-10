// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StatusTone {
    /// Bare `.status-dot` — an unknown/other status. Renders as an
    /// invisible spacer dot.
    #[default]
    Neutral,
    Success,
    Error,
    Running,
}

impl StatusTone {
    #[must_use]
    pub fn css_suffix(self) -> Option<&'static str> {
        match self {
            Self::Neutral => None,
            Self::Success => Some("success"),
            Self::Error => Some("error"),
            Self::Running => Some("running"),
        }
    }
}

#[must_use]
pub fn dot_class(tone: StatusTone) -> String {
    match tone.css_suffix() {
        Some(suffix) => format!("status-dot {suffix}"),
        None => "status-dot".to_string(),
    }
}
