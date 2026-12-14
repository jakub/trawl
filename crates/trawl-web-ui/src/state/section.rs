// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The sidebar's destinations, grouped.

#![cfg_attr(
    not(target_arch = "wasm32"),
    allow(
        dead_code,
        reason = "pages/layout.rs calls these on wasm32; on native, only the tests consume `items_for` / `default_for`"
    )
)]

use fleet_ui::Icon;
#[cfg(target_arch = "wasm32")]
use leptos::prelude::*;
#[cfg(target_arch = "wasm32")]
use leptos_router::hooks::use_location;

use crate::state::app_mode::AppMode;

#[derive(Debug, Clone, Copy)]
pub struct RailItem {
    pub id: &'static str,
    pub label: &'static str,
    pub icon: Icon,
    pub path: &'static str,
    pub requires: Option<fn(&[String]) -> bool>,
}

impl RailItem {
    #[must_use]
    pub fn visible_to(&self, permissions: &[String]) -> bool {
        self.requires.is_none_or(|allowed| allowed(permissions))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SidebarGroupSpec {
    pub label: Option<&'static str>,
    pub mode: AppMode,
    pub items: &'static [RailItem],
}

const GROUPS: &[SidebarGroupSpec] = &[
    SidebarGroupSpec {
        label: None,
        mode: AppMode::Search,
        items: &[
            RailItem {
                id: "search",
                label: "Search",
                icon: Icon::Search,
                path: "/search",
                requires: None,
            },
            RailItem {
                id: "history",
                label: "History",
                icon: Icon::Clock,
                path: "/search/history",
                requires: None,
            },
            RailItem {
                id: "schema",
                label: "Schema",
                icon: Icon::Database,
                path: "/search/schema",
                requires: None,
            },
            // `/investigations` falls to the Search mode in `app_mode`.
            RailItem {
                id: "investigations",
                label: "Investigations",
                icon: Icon::Document,
                path: "/investigations",
                requires: Some(crate::perms::can_read_investigations),
            },
        ],
    },
    SidebarGroupSpec {
        label: Some("Scheduled work"),
        mode: AppMode::Jobs,
        items: &[
            RailItem {
                id: "nets",
                label: "Nets",
                icon: Icon::Database,
                path: "/jobs/nets",
                requires: None,
            },
            RailItem {
                id: "runs",
                label: "Runs",
                icon: Icon::Chart,
                path: "/jobs/runs",
                requires: None,
            },
        ],
    },
    SidebarGroupSpec {
        label: Some("Operations"),
        mode: AppMode::Settings,
        items: &[
            RailItem {
                id: "health",
                label: "Health",
                icon: Icon::Chart,
                path: "/settings/health",
                requires: None,
            },
            RailItem {
                id: "agent-skills",
                label: "Agent skills",
                icon: Icon::News,
                path: "/settings/agent-skills",
                requires: Some(crate::perms::can_publish_skills),
            },
        ],
    },
];

#[must_use]
pub fn groups() -> &'static [SidebarGroupSpec] {
    GROUPS
}

/// The destinations of the group a mode owns. Every mode owns exactly
/// one group, so the empty fallback is unreachable — and pinned so by
/// `every_mode_has_a_non_empty_rail_with_a_valid_default`.
#[must_use]
pub fn items_for(mode: AppMode) -> &'static [RailItem] {
    groups()
        .iter()
        .find(|group| group.mode == mode)
        .map_or(&[][..], |group| group.items)
}

#[must_use]
pub fn default_for(mode: AppMode) -> &'static str {
    items_for(mode)[0].id
}

#[cfg(target_arch = "wasm32")]
#[must_use]
pub fn from_url(mode: Memo<AppMode>) -> Memo<String> {
    let location = use_location();
    Memo::new(move |_| {
        let m = mode.get();
        let path = location.pathname.get();
        let valid: &[RailItem] = items_for(m);

        if let Some(item) = valid.iter().find(|item| path == item.path) {
            return item.id.to_string();
        }
        // Longest prefix match — sort by path length descending so
        // /search/history beats /search for /search/history/... paths.
        let mut by_len: Vec<&RailItem> = valid.iter().collect();
        by_len.sort_by_key(|item| std::cmp::Reverse(item.path.len()));
        if let Some(item) = by_len
            .iter()
            .find(|item| path.starts_with(&format!("{}/", item.path)))
        {
            return item.id.to_string();
        }
        default_for(m).to_string()
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn groups_carry_the_three_modes_in_order_and_schema_once() {
        assert_eq!(
            groups().iter().map(|g| g.label).collect::<Vec<_>>(),
            vec![None, Some("Scheduled work"), Some("Operations")]
        );
        assert_eq!(
            groups().iter().map(|g| g.mode).collect::<Vec<_>>(),
            AppMode::ALL.to_vec()
        );
        let schema = groups()
            .iter()
            .flat_map(|g| g.items.iter())
            .filter(|item| item.path == "/search/schema")
            .count();
        assert_eq!(schema, 1, "/search/schema must appear in exactly one group");
    }

    #[test]
    fn investigations_and_skill_publication_have_independent_gates() {
        let gated: Vec<&RailItem> = groups()
            .iter()
            .flat_map(|g| g.items.iter())
            .filter(|item| item.requires.is_some())
            .collect();
        assert_eq!(
            gated.iter().map(|item| item.path).collect::<Vec<_>>(),
            vec!["/investigations", "/settings/agent-skills"]
        );
        let item = gated[0];
        let perms = |names: &[&str]| names.iter().map(|&n| n.to_owned()).collect::<Vec<_>>();
        assert!(item.visible_to(&perms(&["query", "investigation_read"])));
        assert!(!item.visible_to(&perms(&["investigation_read"])));
        assert!(!item.visible_to(&perms(&["query", "server_manage"])));
        assert!(!item.visible_to(&[]));
        assert!(!item.visible_to(&perms(&["skill_write"])));
        assert!(gated[1].visible_to(&perms(&["skill_write"])));
        assert!(!gated[1].visible_to(&perms(&["query", "server_manage"])));
        assert!(!gated[1].visible_to(&[]));
        for item in groups().iter().flat_map(|g| g.items.iter()) {
            if item.requires.is_none() {
                assert!(item.visible_to(&[]), "{}", item.id);
            }
        }
        for mode in AppMode::ALL {
            assert!(items_for(mode)[0].requires.is_none(), "{mode:?}");
        }
    }

    #[test]
    fn every_mode_has_a_non_empty_rail_with_a_valid_default() {
        for mode in AppMode::ALL {
            let items = items_for(mode);
            assert!(!items.is_empty(), "{mode:?} has no rail items");

            assert_eq!(
                default_for(mode),
                items[0].id,
                "{mode:?} default should be its first item's id",
            );

            let mut ids = HashSet::new();
            let mut paths = HashSet::new();
            for item in items {
                assert!(
                    paths.insert(item.path),
                    "{mode:?} has a duplicate rail path: {}",
                    item.path,
                );
                assert!(
                    ids.insert(item.id),
                    "{mode:?} has a duplicate rail item id: {}",
                    item.id,
                );
            }
        }
    }
}
