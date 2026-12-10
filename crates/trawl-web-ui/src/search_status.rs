// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Footer status and count, derived from the active result source.
//!
//! Only the wasm32 build consumes these helpers — on native they exist
//! purely so their tests run under plain `cargo test`.

#![cfg_attr(
    not(target_arch = "wasm32"),
    allow(
        dead_code,
        reason = "components/status_bar.rs and pages/search.rs call these on wasm32; the native binary's main only prints a message, so on native only the unit tests use them"
    )
)]

#[must_use]
pub fn execution_started(raw: &str) -> Option<String> {
    chrono::DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|started| {
            started
                .with_timezone(&chrono::Utc)
                .format("%Y-%m-%d %H:%M:%S UTC")
                .to_string()
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusKind {
    Connected,
    Hauling,
    Live,
    /// The server refused the snapshot as `corpus_recovering`: it cannot
    /// yet count every stored event once. The results region shows the
    /// recovering notice, which names a passing state, not a fault.
    Recovering,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "six independent predicates read off the page, not a state machine hiding in a struct: the precedence between them IS `search_status`"
)]
pub struct StatusInputs {
    /// The link's structured state could not be read, so nothing ran.
    pub unreadable: bool,
    pub live: bool,
    /// The live stream is disconnected, unavailable, or delivered an
    /// unreadable frame.
    pub stream_failed: bool,
    pub snapshot_failed: bool,
    pub snapshot_recovering: bool,
    pub snapshot_pending: bool,
}

/// Precedence, highest first:
/// 1. An unreadable link ran nothing, so there is no source to describe:
///    `Connected` even when a stale failure is still on the page.
/// 2. A snapshot refused as `corpus_recovering` is `Recovering`, or
///    `Hauling` while a request is in flight: the recovering notice
///    leaves the region while its Retry runs.
/// 3. The active source's failure. A resource keeps its previous `Some(Err)`
///    while a refetch is pending, so failed-and-pending reads `Error`, not
///    `Hauling`.
/// 4. Then a pending snapshot is `Hauling`, live is `Live`, else `Connected`.
#[must_use]
pub fn search_status(i: StatusInputs) -> StatusKind {
    if i.unreadable {
        return StatusKind::Connected;
    }
    if !i.live && i.snapshot_recovering {
        return if i.snapshot_pending {
            StatusKind::Hauling
        } else {
            StatusKind::Recovering
        };
    }
    if (i.live && i.stream_failed) || (!i.live && i.snapshot_failed) {
        return StatusKind::Error;
    }
    if !i.live && i.snapshot_pending {
        return StatusKind::Hauling;
    }
    if i.live {
        StatusKind::Live
    } else {
        StatusKind::Connected
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CountSource {
    Last,
    /// Raw events delivered since the stream opened, including those
    /// that rolled off the ring.
    Received,
    Updates,
}

/// The footer's count and the source it names. `value` is `None` before
/// anything has run — the shell's own default, and what a non-search
/// page carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FooterCount {
    pub source: CountSource,
    pub value: Option<u64>,
}

impl FooterCount {
    #[must_use]
    pub const fn last(value: Option<u64>) -> Self {
        Self {
            source: CountSource::Last,
            value,
        }
    }
}

#[must_use]
pub fn footer_count_label(count: &FooterCount) -> (&'static str, String) {
    let label = match count.source {
        CountSource::Last => "Last",
        CountSource::Received => "Received",
        CountSource::Updates => "Updates",
    };
    (
        label,
        count
            .value
            .map_or_else(|| "—".to_string(), |value| value.to_string()),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        CountSource, FooterCount, StatusInputs, StatusKind, footer_count_label, search_status,
    };

    #[test]
    fn execution_start_is_full_utc_seconds() {
        assert_eq!(
            super::execution_started("2026-09-15T12:34:56.789Z").as_deref(),
            Some("2026-09-15 12:34:56 UTC")
        );
        assert_eq!(
            super::execution_started("2026-09-15T05:34:56-07:00").as_deref(),
            Some("2026-09-15 12:34:56 UTC")
        );
        assert_eq!(super::execution_started("not a timestamp"), None);
        assert_eq!(super::execution_started("2026-09-15 12:34:56"), None);
    }

    const IDLE: StatusInputs = StatusInputs {
        unreadable: false,
        live: false,
        stream_failed: false,
        snapshot_failed: false,
        snapshot_recovering: false,
        snapshot_pending: false,
    };

    const RECOVERING: StatusInputs = StatusInputs {
        snapshot_failed: true,
        snapshot_recovering: true,
        ..IDLE
    };

    #[test]
    fn search_status_truth_table() {
        let mk = |unreadable,
                  live,
                  stream_failed,
                  snapshot_failed,
                  snapshot_recovering,
                  snapshot_pending| {
            StatusInputs {
                unreadable,
                live,
                stream_failed,
                snapshot_failed,
                snapshot_recovering,
                snapshot_pending,
            }
        };
        let cases = [
            ("idle", IDLE, StatusKind::Connected),
            ("recovering", RECOVERING, StatusKind::Recovering),
            (
                "recovering + pending retry",
                StatusInputs {
                    snapshot_pending: true,
                    ..RECOVERING
                },
                StatusKind::Hauling,
            ),
            (
                "stale recovering under live",
                StatusInputs {
                    live: true,
                    ..RECOVERING
                },
                StatusKind::Live,
            ),
            (
                "unreadable over recovering",
                StatusInputs {
                    unreadable: true,
                    ..RECOVERING
                },
                StatusKind::Connected,
            ),
            (
                "unreadable over all failures",
                mk(true, true, true, true, false, true),
                StatusKind::Connected,
            ),
            (
                "failed stream in live",
                StatusInputs {
                    live: true,
                    stream_failed: true,
                    ..IDLE
                },
                StatusKind::Error,
            ),
            (
                "failed snapshot",
                StatusInputs {
                    snapshot_failed: true,
                    ..IDLE
                },
                StatusKind::Error,
            ),
            (
                "failed snapshot still pending",
                StatusInputs {
                    snapshot_failed: true,
                    snapshot_pending: true,
                    ..IDLE
                },
                StatusKind::Error,
            ),
            (
                "stale snapshot failure under live",
                StatusInputs {
                    live: true,
                    snapshot_failed: true,
                    ..IDLE
                },
                StatusKind::Live,
            ),
            (
                "stale stream failure in snapshot",
                StatusInputs {
                    stream_failed: true,
                    ..IDLE
                },
                StatusKind::Connected,
            ),
            (
                "pending snapshot",
                StatusInputs {
                    snapshot_pending: true,
                    ..IDLE
                },
                StatusKind::Hauling,
            ),
            (
                "healthy stream",
                StatusInputs { live: true, ..IDLE },
                StatusKind::Live,
            ),
            (
                "pending snapshot under live",
                StatusInputs {
                    live: true,
                    snapshot_pending: true,
                    ..IDLE
                },
                StatusKind::Live,
            ),
        ];
        for (label, inputs, expected) in cases {
            assert_eq!(search_status(inputs), expected, "{label}");
        }
    }

    #[test]
    fn every_count_source_renders_its_own_label() {
        let cases = [
            (FooterCount::last(Some(42)), ("Last", "42")),
            (FooterCount::last(None), ("Last", "—")),
            (
                FooterCount {
                    source: CountSource::Received,
                    value: Some(6000),
                },
                ("Received", "6000"),
            ),
            (
                FooterCount {
                    source: CountSource::Updates,
                    value: Some(2),
                },
                ("Updates", "2"),
            ),
        ];
        for (count, (label, value)) in cases {
            let rendered = footer_count_label(&count);
            assert_eq!(rendered, (label, value.to_string()), "for {count:?}");
        }
    }
}
