// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The boot steps that make the corpus ready to serve (ADR-0041 slice 2),
//! and the captured results with it (ADR-0057).
//!
//! They run after publication recovery and state construction, and before
//! self-telemetry, compaction, the other workers, the scheduler and the
//! listener start.

use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use crate::catalog::conform::{self, ArchiveIdentity};
use crate::config::Config;
use crate::error::join_failure_text;
use crate::state::AppState;

/// Prepare the corpus and the captured results for serving.
///
/// Self-telemetry must not be active yet. A WAL file it wrote before step 3
/// would be inserted once and hydrated a second time.
///
/// # Errors
///
/// Each stops the boot: a failed reconciliation of the results root, a
/// failed interruption of the steps left running, a failed marking of the
/// report runs left running, a failed conformance pass (a per-path failure
/// is skipped inside the pass, not an error), an archive that names another
/// catalog, a hydration error, or a gate that was not born starting. The
/// last two are boot bugs, never properties of the WAL.
pub async fn prepare_corpus(state: &AppState, config: &Config) -> Result<(), String> {
    crate::results::sweep::reconcile_at_boot(&state.results).await?;
    interrupt_running_steps(state).await?;
    mark_stale_report_runs(state).await?;
    if !config.ingest.enabled {
        return prepare_query_only(state, config).await;
    }
    let hot = state
        .query
        .hot_buffer
        .clone()
        .ok_or("ingest is enabled but the app state has no hot buffer")?;
    let gate = hot.publication();

    {
        let gate = Arc::clone(&gate);
        tokio::task::spawn_blocking(move || {
            crate::ingest::compaction::recover_rollups_at_boot(&gate);
        })
        .await
        .map_err(|e| join_failure_text("boot rollup recovery", e))?;
    }

    // Fatal on failure, like the epoch gate. A bad or claimed path is not a
    // failure: the pass skips and counts it, so one bad file cannot keep the
    // daemon down.
    let summary = conform::ensure_conformance(
        &state.storage.catalog,
        &state.query.field_catalog,
        &config.data.base_dir(),
        &config.wal_dir(),
        gate.removal_sync_owed_days(),
        &config.ingest.compaction_memory_limit,
    )
    .await?;
    tracing::info!(
        event_type = "catalog_conform",
        ran = summary.ran,
        scanned = summary.scanned,
        rewritten = summary.rewritten,
        skipped = summary.skipped,
        observed = summary.observed,
        "boot conformance pass finished"
    );

    let wal_dir = config.wal_dir();
    let report = tokio::task::spawn_blocking(move || {
        let (removed, failed) = remove_staging_leftovers(&wal_dir);
        if failed == 0 {
            tracing::info!(
                event_type = "wal_staging_swept",
                removed,
                failed,
                "boot removed WAL staging leftovers"
            );
        } else {
            tracing::warn!(
                event_type = "wal_staging_swept",
                removed,
                failed,
                "boot removed WAL staging leftovers, and some paths could not be listed or removed"
            );
        }
        crate::ingest::hydration::hydrate_at_boot(&wal_dir, &hot, SystemTime::now())
    })
    .await
    .map_err(|e| join_failure_text("boot hydration", e))?
    .map_err(|e| format!("boot hydration failed: {e}"))?;
    gate.finish_hydration(report.overhang)
        .map_err(|e| format!("boot hydration: {e}"))
}

/// Remove the staging files the WAL writer itself names, from every env
/// directory, and return how many were removed and how many could not be.
/// A listing that fails, of the WAL root, an env directory or one entry,
/// counts as one that could not be: the sweep did not look there.
///
/// A file goes only if it is a regular file named `{wal name stem}.tmp`.
/// Marker staging files, `.merged` files, directories, symlinks and every
/// other name stay.
fn remove_staging_leftovers(wal_dir: &Path) -> (u64, u64) {
    let (mut removed, mut failed) = (0, 0);
    let mut sweep_failed = |path: &Path, error: &dyn std::fmt::Display| {
        failed += 1;
        tracing::debug!(
            event_type = "wal_staging_sweep_failed",
            path = %path.display(),
            error = %error,
            "WAL staging sweep could not list or remove a path at boot"
        );
    };
    let mut skipped_env_entries = 0;
    let envs = match crate::env_dirs::try_list_env_dirs_observed(wal_dir, || {
        skipped_env_entries += 1;
    }) {
        Ok(envs) => envs,
        Err(e) => {
            sweep_failed(wal_dir, &e);
            Vec::new()
        }
    };
    for _ in 0..skipped_env_entries {
        sweep_failed(wal_dir, &"an entry of the WAL root could not be read");
    }
    for (_, dir) in envs {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                sweep_failed(&dir, &e);
                continue;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    sweep_failed(&dir, &e);
                    continue;
                }
            };
            match entry.file_type() {
                Ok(t) if t.is_file() => {}
                Ok(_) => continue,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    sweep_failed(&entry.path(), &e);
                    continue;
                }
            }
            let name = entry.file_name();
            let is_staging = name
                .to_str()
                .and_then(|n| n.strip_suffix(".tmp"))
                .is_some_and(|stem| {
                    crate::ingest::wal::WalName::parse(&format!("{stem}.ndjson")).is_some()
                });
            if !is_staging {
                continue;
            }
            match std::fs::remove_file(entry.path()) {
                Ok(()) => removed += 1,
                Err(e) => sweep_failed(&entry.path(), &e),
            }
        }
    }
    (removed, failed)
}

/// Record `interrupted` on every step a process that ended left running,
/// at the results clock's now: the process that ran its work is gone
/// (ADR-0059). The evidence clock does not move.
async fn interrupt_running_steps(state: &AppState) -> Result<(), String> {
    let interrupted = state
        .storage
        .investigations
        .interrupt_running_steps(state.results.clock.now())
        .await
        .map_err(|e| format!("interrupting the investigation steps left running failed: {e}"))?;
    tracing::info!(
        event_type = "investigations_boot",
        interrupted,
        "investigation steps left running by an ended process interrupted"
    );
    Ok(())
}

/// Mark `error` every report run a process that ended left `running`. The
/// advisory lock is held, so no live sibling owns one, and the listener has
/// not served, so no claim this process admitted can be among them.
async fn mark_stale_report_runs(state: &AppState) -> Result<(), String> {
    state
        .storage
        .schedule
        .cleanup_stale_runs()
        .await
        .map(drop)
        .map_err(|e| format!("boot stale report-run recovery failed: {e}"))
}

async fn prepare_query_only(state: &AppState, config: &Config) -> Result<(), String> {
    // A query-only node skips the conformance pass, but `/api/v1/schema`
    // still answers from this catalog's pins, which describe the archive
    // only if this catalog wrote it.
    let identity =
        conform::verify_archive_identity(&state.storage.catalog, &config.data.base_dir()).await?;
    match identity {
        ArchiveIdentity::Unproven => tracing::warn!(
            event_type = "catalog_identity_unproven",
            "query-only node: the archive carries no conformance marker, so \
             the pins /api/v1/schema advertises are not proven to describe \
             it — boot once with [ingest] enabled = true to run the \
             conformance pass, and check for skipped paths if it has"
        ),
        identity => tracing::info!(
            event_type = "catalog_identity",
            identity = ?identity,
            "query-only node: archive belongs to the connected catalog"
        ),
    }

    let wal_dir = config.wal_dir();
    let files = tokio::task::spawn_blocking(move || count_wal_files(&wal_dir))
        .await
        .map_err(|e| join_failure_text("WAL presence check", e))?;
    if files > 0 {
        tracing::warn!(
            event_type = "wal_present_on_query_node",
            files,
            "query-only node found WAL files it never reads; their rows are \
             missing from this node's answers until an ingest node compacts them"
        );
    }
    Ok(())
}

fn count_wal_files(wal_dir: &Path) -> u64 {
    let envs = crate::env_dirs::try_list_env_dirs(wal_dir).unwrap_or_default();
    envs.iter()
        .filter_map(|(_, dir)| std::fs::read_dir(dir).ok())
        .flat_map(|entries| entries.filter_map(Result::ok))
        .filter(|entry| {
            Path::new(&entry.file_name())
                .extension()
                .is_some_and(|ext| ext == "ndjson")
        })
        .count() as u64
}

#[cfg(test)]
mod tests {
    use super::{count_wal_files, remove_staging_leftovers};

    #[test]
    fn counts_ndjson_in_env_directories_only() {
        let tmp = tempfile::tempdir().unwrap();
        let wal = tmp.path();
        assert_eq!(count_wal_files(&wal.join("missing")), 0);
        for (rel, body) in [
            ("prod/api_1_0001.ndjson", "{}\n"),
            ("prod/web_2_0002.ndjson", "{}\n"),
            ("lab/api_3_0003.ndjson", "{}\n"),
            // Not WAL files: siblings the writer and compaction leave.
            ("prod/api_4_0004.ndjson.tmp", ""),
            ("prod/api_5_0005.ndjson.merged", ""),
            ("prod/.publish-api.json", ""),
            // Outside the env layout.
            ("loose.ndjson", "{}\n"),
            ("prod/nested/api_6_0006.ndjson", "{}\n"),
            ("Not An Env/api_7_0007.ndjson", "{}\n"),
        ] {
            let path = wal.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        assert_eq!(count_wal_files(wal), 3);
    }

    #[test]
    fn boot_removes_only_writer_staging_files() {
        let tmp = tempfile::tempdir().unwrap();
        let wal = tmp.path();
        assert_eq!(remove_staging_leftovers(&wal.join("missing")), (0, 0));

        let removed = [
            "prod/api_1_0001.tmp",
            "prod/web_2_00ab.tmp",
            "lab/my_svc_3_ffff.tmp",
        ];
        let kept_files = [
            "prod/api_4_0004.ndjson.tmp",
            "prod/api_5_0005.ndjson.merged",
            "prod/.publish-api.json.next.123",
            "prod/svc.tmp",
            "prod/api_6_0006.ndjson",
            "loose_7_0007.tmp",
            "Not An Env/api_8_0008.tmp",
            "prod/nested/api_9_0009.tmp",
        ];
        for rel in removed.iter().chain(&kept_files) {
            let path = wal.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        }
        let dir_like = wal.join("prod/api_10_000a.tmp");
        std::fs::create_dir(&dir_like).unwrap();
        std::fs::write(dir_like.join("inner"), "x").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                wal.join("prod/api_6_0006.ndjson"),
                wal.join("prod/api_11_000b.tmp"),
            )
            .unwrap();
        }

        assert_eq!(remove_staging_leftovers(wal), (3, 0));
        for rel in removed {
            assert!(!wal.join(rel).exists(), "{rel} should be gone");
        }
        for rel in kept_files {
            assert!(wal.join(rel).exists(), "{rel} should stay");
        }
        assert!(dir_like.join("inner").exists());
        #[cfg(unix)]
        assert!(wal.join("prod/api_11_000b.tmp").symlink_metadata().is_ok());

        assert_eq!(remove_staging_leftovers(wal), (0, 0));
    }

    #[test]
    fn a_sweep_that_cannot_list_a_directory_reports_it_failed() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let wal = tmp.path().join("wal");
        std::fs::write(&wal, "not a directory").unwrap();
        assert_eq!(remove_staging_leftovers(&wal), (0, 1), "the root is a file");
        std::fs::remove_file(&wal).unwrap();

        for rel in ["prod/api_1_0001.tmp", "lab/api_2_0002.tmp"] {
            let path = wal.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        }
        let lab = wal.join("lab");
        std::fs::set_permissions(&lab, std::fs::Permissions::from_mode(0o000)).unwrap();
        let bypasses_permissions = std::fs::read_dir(&lab).is_ok();
        let swept = remove_staging_leftovers(&wal);
        std::fs::set_permissions(&lab, std::fs::Permissions::from_mode(0o755)).unwrap();
        if bypasses_permissions {
            eprintln!("skipped the unreadable env check: this process bypasses permissions");
            return;
        }
        assert_eq!(swept, (1, 1), "prod is swept, lab could not be listed");
        assert!(!wal.join("prod/api_1_0001.tmp").exists());
        assert!(lab.join("api_2_0002.tmp").exists());
    }
}
