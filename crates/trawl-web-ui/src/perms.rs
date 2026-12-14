// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Permission predicates for the SPA (ADR-0006).

#![cfg_attr(
    not(target_arch = "wasm32"),
    allow(
        dead_code,
        reason = "pages/layout.rs and pages/search.rs call these on wasm32; the native binary's main only prints a message, so on native only the unit tests use them"
    )
)]

const SERVER_MANAGE: &str = "server_manage";

const SCHEMA_READ: &str = "schema_read";

const SCHEMA_WRITE: &str = "schema_write";

const INVESTIGATION_READ: &str = "investigation_read";

const INVESTIGATION_WRITE: &str = "investigation_write";

pub fn is_trawl_admin(permissions: &[String]) -> bool {
    permissions.iter().any(|p| p == SERVER_MANAGE)
}

pub fn can_schema_read(permissions: &[String]) -> bool {
    permissions.iter().any(|p| p == SCHEMA_READ)
}

pub fn can_schema_write(permissions: &[String]) -> bool {
    permissions.iter().any(|p| p == SCHEMA_WRITE)
}

pub fn can_publish_skills(permissions: &[String]) -> bool {
    permissions.iter().any(|p| p == "skill_write")
}

pub fn can_query(permissions: &[String]) -> bool {
    permissions.iter().any(|p| p == "query")
}

/// Whether the session may run a saved query now and read a run's stored
/// rows (ADR-0018).
pub fn can_run_saved(permissions: &[String]) -> bool {
    can_query(permissions) && permissions.iter().any(|p| p == "saved_query")
}

pub fn can_read_investigations(permissions: &[String]) -> bool {
    can_query(permissions) && permissions.iter().any(|p| p == INVESTIGATION_READ)
}

pub fn can_write_investigations(permissions: &[String]) -> bool {
    can_read_investigations(permissions) && permissions.iter().any(|p| p == INVESTIGATION_WRITE)
}

/// Ownership is server-computed for each row, never inferred from names.
pub fn can_cancel_query(permissions: &[String], own: bool) -> bool {
    is_trawl_admin(permissions) || (own && permissions.iter().any(|p| p == "query_cancel"))
}

#[cfg(test)]
mod tests {
    use super::{can_schema_read, can_schema_write, is_trawl_admin};

    #[test]
    fn admin_requires_server_manage() {
        assert!(is_trawl_admin(&["server_manage".to_string()]));
        assert!(is_trawl_admin(&[
            "query_read".to_string(),
            "server_manage".to_string()
        ]));
        assert!(!is_trawl_admin(&["query_read".to_string()]));
        assert!(!is_trawl_admin(&[]));
    }

    #[test]
    fn schema_read_is_its_own_permission() {
        assert!(can_schema_read(&["schema_read".to_string()]));
        assert!(can_schema_read(&[
            "query_read".to_string(),
            "schema_read".to_string()
        ]));
        assert!(!can_schema_read(&["server_manage".to_string()]));
        assert!(!can_schema_read(&["schema_write".to_string()]));
        assert!(!can_schema_read(&[]));
    }

    #[test]
    fn schema_write_is_its_own_permission() {
        assert!(can_schema_write(&["schema_write".to_string()]));
        assert!(!can_schema_write(&["schema_read".to_string()]));
        assert!(!can_schema_write(&["server_manage".to_string()]));
        assert!(!can_schema_write(&[]));
    }
}

#[cfg(test)]
mod query_tests {
    use super::*;
    #[test]
    fn query_and_cancel_permissions_are_independent() {
        for admin in [false, true] {
            for query in [false, true] {
                for cancel in [false, true] {
                    let p = [
                        (admin, "server_manage"),
                        (query, "query"),
                        (cancel, "query_cancel"),
                    ]
                    .into_iter()
                    .filter(|(enabled, _)| *enabled)
                    .map(|(_, p)| p.to_owned())
                    .collect::<Vec<_>>();
                    assert_eq!(can_query(&p), query);
                    for own in [false, true] {
                        assert_eq!(can_cancel_query(&p, own), admin || (cancel && own));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod investigation_tests {
    use super::*;

    #[test]
    fn investigation_access_needs_query_and_write_needs_read() {
        for query in [false, true] {
            for read in [false, true] {
                for write in [false, true] {
                    for admin in [false, true] {
                        let p = [
                            (query, "query"),
                            (read, "investigation_read"),
                            (write, "investigation_write"),
                            (admin, "server_manage"),
                        ]
                        .into_iter()
                        .filter(|(enabled, _)| *enabled)
                        .map(|(_, p)| p.to_owned())
                        .collect::<Vec<_>>();
                        assert_eq!(can_read_investigations(&p), query && read, "{p:?}");
                        assert_eq!(
                            can_write_investigations(&p),
                            query && read && write,
                            "{p:?}"
                        );
                    }
                }
            }
        }
    }
}
