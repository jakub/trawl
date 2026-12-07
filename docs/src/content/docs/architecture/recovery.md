---
title: Crash recovery
description: Understand the durable markers Trawl writes on disk, boot recovery order, and fsync durability boundaries.
---

Every multi-file storage operation in Trawl writes a durable marker beside the data it modifies before changing any live path. On restart, `trawld` inspects those markers, completes or rolls back every operation whose on-disk state it can verify with file sizes and BLAKE3 digests, and blocks operations whose state is ambiguous. Recovery never rewrites or deletes a file it cannot prove it created.

| Marker | Location | Protects |
| --- | --- | --- |
| `EPOCH` | `data/EPOCH` | Storage layout version (currently `3`). |
| `CATALOG` | `data/CATALOG` | Binding between the Parquet corpus and the PostgreSQL catalog. |
| `REPIN` | `data/REPIN` | Atomic cutover and cleanup during field repinning. |
| Publication marker | `wal_dir/{env}/.publish-{service}.json` | Hourly Parquet publication and WAL file retirement. |
| Rollup marker | `data/{env}/{date}/.rollup-{service}` | Daily Parquet rollup and hourly input retirement. |

## Boot order

An ingest-enabled `trawld` finishes all recoverable disk work before binding its HTTPS listener:

1. Verify the storage format marker, `data/EPOCH`.
2. Run repin filesystem recovery.
3. Recover pending publication markers.
4. Reconcile repin state with PostgreSQL and build server state (including scanning for rollup markers).
5. Recover pending rollup markers.
6. Run boot conformance against the field catalog.
7. Hydrate uncompacted WAL files into the hot buffer.
8. Enable internal telemetry, launch compaction, background workers, and the report scheduler, and bind the HTTPS listener.

Hydration must complete before internal telemetry activates so newly written telemetry WAL files are not loaded both directly into memory and from disk. See [restart visibility](/architecture/data-flow/#restart-visibility) for hydration and overhang rules.

A query-only node checks `data/EPOCH` and repin state, builds server state, and verifies catalog identity against the corpus. It skips steps 3, 5, 6, and 7 and never reads the WAL. If a query-only node detects `*.ndjson` files in the WAL root, it logs one `wal_present_on_query_node` warning with the file count (no file paths) because those rows stay invisible to it until an ingest node compacts them.

## Storage format marker

`data/EPOCH` records the storage format version. An ingest-enabled startup creates a missing data root and writes `3`. If `data/EPOCH` contains an unrecognized value, startup aborts rather than guessing. Always include `data/EPOCH` when backing up or restoring the corpus.

A query-only daemon leaves an existing data root without `data/EPOCH` unmodified while still enforcing the catalog identity check.

## Boot conformance and the CATALOG marker

`data/CATALOG` binds the Parquet corpus to the PostgreSQL catalog that typed it. When an ingest node boots without a matching `data/CATALOG` proof, it scans all owned Parquet files, seeds missing field pins, rewrites nonconformant values, populates the in-memory pin cache, and writes `data/CATALOG` last. Restarting mid-scan keeps every completed file rewrite.

Only Trawl-shaped paths qualify (valid environment, service, date, and hour). `scheduled/` is excluded. Unreadable or foreign files stay byte-identical and prevent `data/CATALOG` from being written, logging `catalog_conform_skip` and `catalog_conform_incomplete`. The daemon still starts, though queries touching a skipped file can fail. Any conformance error or failed backfill aborts an ingest boot.

Pin-seeding votes count only rows that contain the unpinned field. Observation backfill uses partition timestamps and tracks completion independently. Progress logs distinguish long conformance scans from hung startups.

A query-only node never rewrites files. A `data/CATALOG` marker matching a different catalog aborts startup, while an absent marker logs a warning and allows serving. Restoring Parquet without its matching PostgreSQL database (or restoring PostgreSQL without Parquet) breaks this identity check.

## Repin cutover

Only one repin job runs at a time. Every request, including a dry run, claims the persisted job slot and scans the corpus with the same guarded-cast expressions used to rewrite files. Dry runs record job state without modifying files.

Repin builds a shadow corpus in `data.repin-next/`, a sibling directory of the live data root. Unaffected files are hard-linked, while affected owned files are rewritten using the guarded stored value first and `_raw` as a fallback to recover previously nulled values.

Staging inside the data root would cause recursive query globs to scan both trees, so `data.repin-next/` must stay a sibling on the same filesystem. Repin rejects a data root that is itself a mount point, contains nested mounts, contains symlinks under an environment directory, or has a leftover staging directory from a failed cleanup.

During the shadow build, ingest continues and daily rollup pauses. A bounded catch-up pass folds in files compacted during the build. Force ceilings are verified both against the initial scan and against the completed shadow tree (defaulting to the scan count plus the larger of 10 rows or 10 percent). Accepting a repin with HTTP 202 does not guarantee cutover because the final shadow can still breach the ceiling and abort.

Cutover acquires the compaction corpus gate and exclusive query permits, applies the final incremental catch-up, writes `data/REPIN`, swaps each environment with two atomic renames, and updates the PostgreSQL pin and in-memory cache. Exclusive query permits prevent mixed scalar types across files from silently promoting during reads. The same database transaction records the rewrite's conflict evidence, and the job reports `succeeded` only after that transaction commits.

Cancellation is cooperative before cutover and cannot roll back a committed swap. Once `data/REPIN` enters the cutover phase, recovery always finishes forward. If a client disconnects or times out, inspect the job status before retrying.

## Repin recovery and retention

At boot, `trawld` runs repin filesystem recovery right after checking `data/EPOCH` and reconciles PostgreSQL state before any query reader starts:

- A building marker discards the shadow directory.
- A cutover marker completes any remaining environment swaps.
- A cleanup marker retries removing the old tree.

A query-only node can start past a building marker, but aborts startup while a cutover is incomplete. Because repin exclusion applies only inside one daemon, restart any separate query-only node after a repin to refresh its pins.

Retention pauses whenever repin state makes deletion unsafe, rechecking immediately before each directory removal so a newly admitted job halts an active retention sweep. A failed staging cleanup retains its marker and keeps `trawl_retention_suppressed` active until cleanup succeeds.

## Daily rollup

Daily rollup merges one service's hourly Parquet files for a date (plus an existing daily file if present) into one `{service}.parquet` file, then retires the hourly inputs. Before replacing any file, rollup writes a JSON marker at `data/{env}/{date}/.rollup-{service}` containing the size and BLAKE3 digest of:

- The replacement daily file
- Each hourly input (`HH/{service}.parquet`, relative to the day directory)
- The prior daily file, if one existed before the merge

While any rollup marker exists, corpus reads return 503 `corpus_recovering` with cause `rollup_pending` (including across restarts) so queries never double-count hourly and daily copies of the same events.

### Rollup publish order

1. Merge the inputs into `{service}.parquet.tmp`.
2. Open the temporary file as a regular file without following symlinks, verify its Parquet footer, fsync it, and compute its BLAKE3 digest on that descriptor. An invalid footer aborts before any marker is written.
3. Fsync the day directory, its environment directory, and the data root. Because retention can delete and recreate day directories, rollup never assumes an earlier directory sync remains valid.
4. Acquire the publication write guard and write the marker durably (fsync the marker file, rename it into place, and fsync the day directory).
5. Rename `{service}.parquet.tmp` onto `{service}.parquet` and fsync the day directory.
6. Retire every hourly file listed in the marker by deleting it (or renaming it to `.merged` if deletion fails), then fsync each affected hour directory (or the day directory if an hour directory is gone).
7. Unlink the marker and fsync the day directory under the [removal-sync obligation](#the-removal-sync-obligation).

Every fsync failure stops the rollup immediately. Any failure before step 4 leaves all inputs and the prior daily file untouched. From step 4 until marker unlink, recovery uses the marker to finish or roll back the operation. If all hourly inputs were corrupt and quarantined, rollup does not run, so a marker never lists zero inputs.

### How rollup recovery decides

Rollup recovery runs under the publication write guard at boot (before boot conformance) and at the start of every compaction pass (before compacting any WAL). Resolvable markers therefore finish before clients see them.

Recovery opens the marker, temporary file, daily file, and hourly inputs as regular files only, ignoring symlinks and refusing to block on FIFOs. It reads markers only up to a size bound covering 24 inputs, rejects any input name outside `HH/{service}.parquet` (`HH` from `00` to `23`), and verifies files strictly by size and BLAKE3 digest without reparsing Parquet footers or re-merging inputs.

Recovery takes the first branch whose proof succeeds:

- **a. Replacement already published.** The daily file matches the replacement identity. Recovery fsyncs the day directory, deletes any regular leftover `.tmp` file, and finishes steps 6 and 7.
- **b. Replacement staged in `.tmp`.** The `.tmp` file matches the replacement identity and the daily file is either absent (when no prior was recorded) or matches the prior identity. Recovery fsyncs the day, environment, and data-root directories, renames `.tmp` into place, fsyncs the day directory, and finishes steps 6 and 7.
- **c. Provable abort.** The rename did not happen (as in case b) and every listed hourly input exists at its exact path with its recorded identity (`.merged` files do not count). Recovery deletes any regular `.tmp` file, finishes step 7, and logs `rollup_recovery` at `WARN`. The next rollup retries the merge.
- **d. Fail closed.** For any other state, recovery modifies nothing and logs `rollup_recovery_unresolved` at `ERROR` with the environment, day, service, and failed proof (no paths).

In cases a and b, every still-present hourly input must match its recorded identity. A modified or unreadable input sends the marker to case d so recovery never deletes rows absent from the daily file. Every recovery step is idempotent across repeated crashes.

Case d is a standing fault. Reads keep returning `rollup_pending`, compaction stops before processing any WAL, and ingest rejects new batches once the hot buffer fills. `TrawlCorpusUnsettled` fires after 10 minutes. Follow [resolve an unresolved rollup marker](#resolve-an-unresolved-rollup-marker).

At boot, `rollup_boot_recovery` logs the recovered marker count at `INFO`, or logs at `ERROR` with the remaining count if any marker stays unresolved. Unresolved markers do not abort boot. Boot conformance skips day directories with unresolved markers (`catalog_conform_skip` with `phase="rollup"`), or skips all files (`catalog_conform_rollups_unreadable`) if marker scanning fails.

If the publication gate's scan for rollup markers fails, reads return `rollup_pending` until a subsequent complete scan succeeds. On ingest nodes, every compaction pass rescans and logs `publication_scan_recovered` once fixed. On query-only nodes, restart `trawld` after fixing the filesystem error.

### The removal-sync obligation

Unlinking a rollup marker becomes durable only after the trailing fsync of the day directory succeeds. If that fsync fails, the marker disappears from the live directory but could return after a power loss. Before unlinking, `trawld` records an in-memory **removal-sync obligation** for that service and day, clearing it only after the day directory fsync succeeds (or after an environment-directory fsync succeeds if retention already deleted the day directory). Failed retries log `rollup_removal_sync_owed` at `ERROR`.

While an obligation is active:

- Daily rollup skips that service and day and logs `rollup_blocked`.
- Repin requests fail and mark the job `blocked` (see [schema, catalog, and repin API](/reference/api/schema/)).
- Boot conformance skips rewrites in that day directory.

Queries continue working because on-disk files are already consistent and only unlink durability is unproven. Because the obligation is kept in memory, a restart clears it. If a power loss resurrects the marker, normal rollup recovery handles it safely from its recorded digests.

### Resolve an unresolved rollup marker

When rollup recovery fails closed, `/api/v1/health` reports `checks.corpus` as `rollup_pending` and `TrawlCorpusUnsettled` fires after 10 minutes. Trawl waits for an operator rather than risking silent row loss or duplication.

1. Stop `trawld`.
2. Back up the data root while all evidence files remain intact.
3. Run `trawld --doctor` as the service user. The `server.recovery.publication` check fails with `a rollup marker is unresolved` and lists the environment, day, service, and failed proof for up to 10 markers.
4. Inspect `data/{env}/{date}/` and compare the `size` and `blake3` entries in the JSON marker `.rollup-{service}` against `{service}.parquet`, `{service}.parquet.tmp`, and each `HH/{service}.parquet` using `b3sum`. The failed proof identifies the mismatch:
   - `prior_mismatch`: the daily file matches neither the replacement nor the prior digest (or exists when no prior was recorded, or is missing when one was).
   - `canonical_unreadable`: `{service}.parquet` could not be read.
   - `input_missing`: a listed hourly file is absent while neither the daily file nor `.tmp` matches the replacement.
   - `input_mismatch` or `input_unreadable`: a present hourly file has a different digest or cannot be read.
   - `marker_old_format`, `marker_unsupported_version`, `marker_malformed`, `marker_oversized`, or `marker_unreadable`: the marker file itself cannot be parsed.
   - `day_not_canonical`: the marker is in a directory not formatted as `YYYY-MM-DD`. Move that directory out of the data root.
5. Choose the recovery action that leaves every row for that service and day in exactly one place (either the daily file or one hourly file):
   - **Move the candidate file aside.** Move the file identified by the failed proof out of the data root (next to your backup) and keep the marker so recovery can decide automatically on restart. Move a file aside only if another file already contains its rows or you accept losing them.
   - **Remove the marker.** Delete `.rollup-{service}` so the next rollup merges whatever hourly and daily files remain. Use this only after confirming no row exists in both the daily file and an hourly file (move any already-merged hourly files aside first). Leave `.tmp` in place for stale-file cleanup. Any `marker_*` failure requires removing the marker because recovery cannot read it.
6. Start `trawld`, confirm `rollup_recovery_unresolved` does not reappear in logs, and verify `/api/v1/health` reports `checks.corpus` as `ok`.

### What the rollup guarantee does not cover

Rollup recovery assumes a local filesystem that honors `fsync` durability and ordering across power loss. Storage that reports `fsync` success without flushing writes, or manual edits inside the data root while `trawld` runs, fall outside this guarantee. As noted under [limits](#limits), a subsequent `fsync` after an earlier failed `fsync` provides weaker proof on some Linux filesystems, though `trawld` clears a removal-sync obligation when the retry succeeds.

## Publication markers

Compaction merges WAL files into an hourly Parquet file and then retires those WAL files. A crash between writing Parquet and removing the WAL could otherwise cause the next compaction pass to merge the same WAL files twice. A **publication marker** at `wal_dir/{env}/.publish-{service}.json` records every publish so recovery knows which side of the rename a crash hit.

Each marker records the consumed WAL filenames, the temporary Parquet output path, the canonical hourly Parquet path, and the canonical file's size and BLAKE3 digest. The `.json` extension keeps markers invisible to WAL scans, which read only `*.ndjson` files.

### Publish order

Compaction publishes each hourly Parquet output in five steps:

1. Fsync the temporary Parquet file and every parent directory leading to it, then compute its BLAKE3 digest.
2. Write the publication marker durably (fsync file, rename into place, fsync WAL environment directory).
3. Acquire the publication write guard, rename the temporary output onto the canonical Parquet path, drain the matching batches from the hot buffer, and fsync the output directory.
4. Retire the consumed WAL files (deleting each file or renaming it out of the `*.ndjson` scan if deletion fails) and fsync the WAL environment directory.
5. Remove the publication marker durably.

A failure before step 3 leaves the WAL intact for rollback. A failure after step 3 leaves the marker on disk so recovery finishes draining and retiring the WAL. Catalog observation bookkeeping runs after step 5 and does not affect publication outcomes.

### How recovery decides

Publication recovery verifies the canonical Parquet file strictly by recorded size and BLAKE3 digest. A missing temporary output never proves publication succeeded, because an earlier interrupted recovery might already have removed it.

Recovery records one outcome per marker on `trawl_publication_recovery_total{outcome}`:

- `published`: the canonical file matches the recorded size and digest. Recovery fsyncs the output directory, drains matching hot batches, retires the listed WAL files, and removes the marker.
- `unpublished`: the canonical file does not match and the temporary output still exists. Recovery deletes the temporary output and the marker, leaving WAL files for the next compaction pass.
- `contradictory`: neither branch is provable (for example, both outputs are missing, the canonical file differs while the temporary output is gone, the marker is invalid, or a referenced path is not a regular file). Recovery modifies nothing.
- `failed`: a filesystem error interrupted recovery or prevented listing markers. Later passes retry while the marker remains. Because a marker is removed only after its outcome is settled, a failure after marker removal requires no retry, and stale-file cleanup removes any leftover temporary file.

Every recovery step is idempotent across restarts. A `contradictory` or `failed` marker triggers `TrawlPublicationRecoveryBlocked`. Read the [publication recovery runbook](/operate/operational-alerts/#publication-recovery-blocked) before touching the marker, because removing a marker for already-published rows causes the next compaction to duplicate them.

### When recovery runs

On ingest-enabled nodes, publication recovery runs at boot right after checking `data/EPOCH` and running repin filesystem recovery, before boot conformance can rewrite any Parquet file and before producers or queries start. Query-only nodes skip publication recovery. Only an unreadable WAL root aborts boot. An unresolvable marker is logged and counted while the daemon starts. Hydration then skips the blocked scope, causing reads to return 503 `corpus_recovering` (`restart_backlog`) until an operator resolves the marker and compaction drains that scope.

Every compaction tick also runs publication recovery before compacting WAL files or sweeping temporary files, acquiring the repin corpus read guard and draining hot batches under the publication write guard.

### What a pending marker blocks

Until recovery removes a publication marker:

- Compaction skips that environment and service.
- Stale temporary-file cleanup preserves the marker's temporary output.
- Daily rollup skips that service's day.
- Retention preserves that date directory.
- Repin cutover rejects new cutovers.
- Boot hydration skips that environment and service.
- The WAL writer avoids reusing any filename listed in the marker (and rejects all writes for that environment and service if the marker is invalid or unreadable).

### Directory fsync is part of the acknowledgement

Publication recovery assumes that every surviving WAL file contains unmerged rows, which is true only when acknowledged WAL files are durable on disk. The WAL writer therefore acknowledges a batch only after the WAL environment directory fsync succeeds (and the WAL root fsync on the first write into a new environment).

If an environment directory fsync fails, the writer rejects every group linked into that environment and withdraws every linked `.ndjson` file, continuing even if an individual unlink fails. When at least one unlink succeeds, the writer fsyncs the directory again:

- Files whose unlink and second fsync both succeed are not published.
- Files whose unlink fails, or every linked file when the second fsync fails or is skipped, are reported as **left visible**. Compaction can merge a left-visible file, and power loss can resurrect an unsynced removal, so an HTTP client retry can duplicate those rows.

Each producer handles directory-fsync failures on its normal error path:

- **HTTP ingest** publishes acknowledged groups from other environments and returns a redacted HTTP 500.
- **Syslog** discards the group and increments failure counters.
- **Internal telemetry** retains the batch for retry unless the writer reported the file as left visible, in which case telemetry releases the batch so compaction can merge the on-disk file without duplicating it.

Because the writer links files rather than renaming them, it never replaces an existing WAL file and selects a fresh name if a file or pending marker claims a name. At boot, before hydration and before producers start, `trawld` sweeps leftover staging files matching `{service}_{unix_millis}_{4 lowercase hex}.tmp` inside WAL environment directories and logs `wal_staging_swept` with `removed` and `failed` counts, leaving marker staging files and `.merged` files untouched. See [WAL writer](/architecture/data-flow/#wal-writer) for the normal write path.

### Shutdown

At shutdown, compaction stops without running a final pass. Unmerged WAL files stay on disk for the next boot, which recovers any interrupted publication and hydrates the remaining WAL into memory.

### Limits

Two edge cases fall outside the marker protocol:

- **Post-error fsync semantics.** `trawld` treats a successful `fsync` as durability proof. After an earlier `fsync` error, some Linux filesystems discard dirty pages and report a subsequent `fsync` as successful, which recovery cannot detect.
- **Midnight retention race.** Retention re-reads publication markers immediately before deleting an expired date directory and never deletes the current date. If a compaction pass starting before midnight writes its marker between retention's re-read and directory deletion after midnight, each row is either still in the WAL or written into the directory retention was already expiring. No acknowledged row is double-counted, and no row outside the expired date is lost, though the orphaned marker can outlive its output and trigger `TrawlPublicationRecoveryBlocked` until an operator clears it.

## What the data directory is trusted with

The data root and WAL directory are trusted local storage owned exclusively by the `trawld` service user. Anyone with write access to those directories can already alter or destroy the corpus, so Trawl does not treat the filesystem as hostile. Opening markers without following symlinks, refusing to block on FIFOs, and bounding marker read sizes protect startup from crash residue and truncated files rather than malicious local writers. Restrict write access on both directories to the `trawld` user only.

## Recovery is not backup

Durable markers make interrupted Trawl operations restartable. They do not replace coordinated backups of the Parquet corpus, the Trawl app-state database, the Fleet keystore, and session encryption material. Always back up and restore those assets together, and verify restores before relying on them. Never delete a marker to force a clean startup without first backing up the data root and verifying file state as described in [resolve an unresolved rollup marker](#resolve-an-unresolved-rollup-marker).
