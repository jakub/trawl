---
title: Storage and retention
description: Configure per-environment age limits, manage disk-pressure deletion, read headroom and sweep evidence, and clear suppressed retention.
---

`trawld` deletes cold Parquet date directories in two independent ways: by configured age per environment, and by disk-pressure deletion when available space on the data filesystem drops below `min_free_disk_bytes`. Disk-pressure deletion overrides age limits and can delete data from any environment, including keep-forever environments (`max_age_days = 0`). Today's UTC date directory is never deleted. See the [`[retention]` reference](/reference/configuration/#retention) for all defaults.

## Set age limits

1. Edit `[retention]` in `/etc/trawl/trawld.toml`. Place the three top-level keys before any `[retention.env.<name>]` table so TOML does not attach them to an environment table:

   ```toml
   [retention]
   max_age_days = 90
   min_free_disk_bytes = "6GiB"
   retention_interval_secs = 3600

   [retention.env.prod]
   max_age_days = 365

   [retention.env.lab]
   max_age_days = 7
   ```

   Set `max_age_days = 0` to keep an environment's data until disk pressure deletes it. Any environment without its own table inherits the global `max_age_days`. On Kubernetes, set `config.retention.maxAgeDays`, `config.retention.minFreeDiskBytes`, `config.retention.retentionIntervalSecs`, and `config.retention.envs` (a map of environment names to days) in your Helm values.

2. Restart `trawld`:

   ```bash
   sudo systemctl restart trawld
   ```

   An unrecognized key inside `[retention]` or an environment table stops `trawld` at startup.

3. Confirm the loaded policy in the journal:

   ```bash
   journalctl -u trawld -g retention
   ```

   `retention_start` logs the active settings. `retention_env_without_dir` flags a configured environment that has no directory under the data path, usually due to a typo.

Removing an environment from `[ingest] envs` stops new writes for that environment while leaving its existing directories on disk. Keep its retention entry until those directories expire.

## Free disk space

Every `retention_interval_secs` seconds, `trawld` checks available bytes on the data filesystem against `min_free_disk_bytes`. While free space is below the floor, `trawld` deletes the date directory closest to its environment's age limit and re-measures until free space rises above the floor. To preserve recent history under load, expand the disk rather than raising `max_age_days`.

Disk-pressure checks measure actual available filesystem space, including space temporarily used by query spill, hot-buffer query snapshots, export staging, and captured results:

- **Query scratch and spill.** Controlled by `[server] query_spill_max_bytes` (default `4GiB`), which clears when queries finish. The default `6GiB` floor accommodates a full `4GiB` spill plus hot-buffer snapshots and export staging. Because `trawld` does not validate `min_free_disk_bytes` against `query_spill_max_bytes`, raise both together (see [The disk arithmetic](/reference/configuration/#the-disk-arithmetic)).
- **Captured results (`[server] results_dir`).** Captured results live outside the data root, so retention never deletes them. Instead, they expire after `[capture] ttl_secs` (15 minutes by default) and stay capped at `[capture] installation_bytes` (512 MiB by default). When `results_dir` is on the default data filesystem, its files consume ordinary space counted in the `data` headroom row. If you mount `results_dir` on a separate device, `trawld` does not include that device in headroom measurements (see [The results root](/reference/configuration/#the-results-root)).

If free space remains below the floor after a sweep:

1. Check `trawl_retention_suppressed` on `/metrics`. A value of `1` means a repin marker, repin staging directory, or unreadable WAL publication markers are pausing retention. Follow [Clear suppressed retention](#clear-suppressed-retention).
2. Inspect disk usage with `df -h /var/lib/trawl`. Files outside the active data root consume filesystem space without being eligible for retention deletion. Clean up or move non-corpus files if deleting expired partitions does not restore free space.

To see how many days of each environment's policy the disk can sustain, read [Retention reach](/operate/health/#read-retention-reach).

## Read headroom

Headroom reports free space across each filesystem that `trawld` writes to. View it under **Disk and retention** on the **Health** page, in `capacity.headroom` of the [dashboard snapshot](/reference/api/operations/) (both require `server_manage`), or via `trawl_disk_available_bytes` on `/metrics`.

`trawld` inspects three filesystem roles:

- `data`: the data root (shared with repin staging and compaction spill).
- `wal`: the live WAL directory (`ingest.wal_dir`), present only when ingest is enabled.
- `spill`: the query scratch directory (`[server] query_scratch_dir`), which stores DuckDB spill, hot-buffer snapshots, and export and capture staging. By default, it is created beside the data root on the `data` device.

Roles on the same filesystem share one headroom row listing all roles on that device so `trawld` never double-counts free space. Mounting `wal_dir` or `query_scratch_dir` on its own device gives it a separate row showing total and available bytes without a deletion floor (retention deletes nothing on standalone `wal` or `spill` devices).

The row containing `data` also shows the `min_free_disk_bytes` floor and any deficit (`floor - available` when available bytes are strictly below the floor, or `0` at or above the floor). When `min_free_disk_bytes` is `0`, the row shows that pressure deletion is disabled.

One scan reads all roles together, so every row shares the same status and sample age (see the [operations API reference](/reference/api/operations/)):

- No rows appear before the first complete measurement because `trawld` has not yet mapped roles to devices.
- If any role fails to scan, the entire measurement fails and `trawld` retains the last complete rows with an advancing age.
- A measured `0` available bytes is a valid reading, not a missing measurement.

## Read pressure-deletion evidence

View deletion counters and sweep status under **Disk and retention** on **Health**, in `capacity.pressure` of the dashboard snapshot, or on `/metrics`:

- **Removals by trigger.** Confirmed directory deletions counted in `trawl_retention_deletions_total{trigger}`, split into `age` (expired past `max_age_days`) and `disk_pressure` (deleted to recover free space).
- **Pressure attempts.** Sweeps whose initial free-space check found the data filesystem below the floor, counted in `trawl_retention_pressure_attempts_total`. Each sweep counts once regardless of how many directories it deletes. A sweep that stops before checking free space does not increment this counter.
- **Last sweep.** The outcome and time since the most recent sweep finished.
- **Oldest date per environment.** Shown beside each environment's `max_age_days`.

The last sweep reports one of four outcomes (listed in precedence order when multiple apply):

| Outcome | Meaning | Action |
| --- | --- | --- |
| `failed` | The sweep errored, panicked, or failed to delete at least one directory (even if other deletions succeeded). | Search the journal for `retention_error` to read the path and `cause_kind` (enable `DEBUG` via [Read the error text of a failure](/operate/health/#read-the-error-text-of-a-failure) if needed), then fix permissions or storage. |
| `suppressed` | A repin marker, staging directory, or unreadable publication marker paused the sweep. | Follow [Clear suppressed retention](#clear-suppressed-retention). |
| `exhausted_below_floor` | Pressure deletion removed every eligible directory and free space is still below the floor. | Follow [Free disk space](#free-disk-space) to find non-corpus usage. |
| `completed` | Every step finished and all attempted deletions succeeded (including zero-deletion sweeps). | None. |

Pressure deletion never removes today's date directory or a directory claimed by a pending publication marker, so those directories can remain after an `exhausted_below_floor` sweep.

Deletion counters and last-sweep state reset to zero when `trawld` restarts. For durable history across restarts, search `retention_delete` lines (which include `trigger`) in the journal:

```bash
journalctl -u trawld -g retention_delete
```

The oldest date per environment reflects the oldest date directory containing Parquet files (empty date directories do not count) and persists across restarts. Because an oldest date newer than `max_age_days` can reflect either pressure deletion or a recently created environment, compare it with `disk_pressure` counts and journal logs.

`trawld` does not publish a bytes-freed metric. The `bytes_freed` field on `retention_delete` logs is only the logical size of readable files before deletion, not verified filesystem reclamation. Measure reclaimed space from headroom instead.

## Expect a burst to cross the floor between sweeps

Retention checks free space once per `retention_interval_secs` (3600 seconds by default) and does not block incoming writes between sweeps. If an ingest burst exceeds the available headroom above `min_free_disk_bytes` inside one interval, free space can drop below the floor or reach zero before the next sweep runs.

To absorb bursts safely, set `min_free_disk_bytes` larger than the maximum volume you expect within one interval, or shorten `retention_interval_secs`.

## Clear suppressed retention

Both age and pressure sweeps pause whenever `data/REPIN`, `data.repin-next/`, or `data.repin-aside/` exists so retention cannot delete files while a repin keeps two generations on disk. Retention resumes automatically on the next tick after the repin or its boot recovery completes.

1. Check whether a repin job is active:

   ```bash
   trawl -p prod schema repin-status
   ```

   If a job is running, wait for it to finish. Affected partitions temporarily use double space until cleanup completes.

2. If no job is running and the marker or staging directories remain, search the journal for `repin_recovery_incomplete` to find the permission or I/O fault that blocked cleanup. Fix the fault and restart `trawld` so boot recovery completes cleanup. Never delete `data/REPIN` or the staging directories manually, because the marker authorizes safe cleanup.

3. After the next retention tick, confirm `trawl_retention_suppressed` returns to `0` and free space recovers.

`trawl_retention_suppressed` can read `1` even when `trawl_catalog_repin_running` is `0` if an abandoned staging directory remains or if `trawld` cannot read the WAL root to check publication markers. In the second case, search the journal for `retention_publication_claims_unreadable` (enable `DEBUG` via [Read the error text of a failure](/operate/health/#read-the-error-text-of-a-failure) for the underlying OS error) and fix the permission or storage error.

## Dates kept for a pending publish

While a compaction publication marker references a file inside a date directory, retention skips that directory and logs `retention_publication_claimed` on each tick. Once recovery resolves the marker, the directory becomes eligible for retention again. If it stays skipped, follow [Publication recovery blocked](/operate/operational-alerts/#publication-recovery-blocked).

To back up both cold data and the catalog together, see [Backup and restore](/operate/backup-restore/).
