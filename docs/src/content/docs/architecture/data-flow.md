---
title: Ingest and storage
description: Understand how an arriving event becomes durable in the WAL, visible in the hot buffer, and compacted into Parquet.
---

Trawl separates durability from visibility in a strict pipeline. `trawld` writes every accepted event to the write-ahead log (WAL) first, inserts it into the in-memory hot buffer next, and broadcasts it to live subscribers last. Compaction later merges WAL files into hourly Parquet files and drains the matching hot-buffer batches atomically so queries never count an event twice. On restart, `trawld` reloads uncompacted WAL files into the hot buffer before serving requests so acknowledged events stay visible.

```text
HTTP, syslog, or internal telemetry
          │
    canonical event
          │
     durable WAL write
          │
   hot buffer and event bus ──> live subscribers
          │
    hourly compaction
          │
      Parquet files ──> daily rollup
```

## Canonicalization

Every accepted event passes through a single canonicalizer. HTTP senders authenticate with a bearer token, while syslog listeners and internal telemetry attach producer profiles that establish transport identity. The [event reference](/reference/events/) defines declared fields, repair rules, and [producer profiles](/reference/events/#producer-profiles).

The syslog listener exposes frame attributes as ordinary `syslog_*` and `sd_*` fields and applies the standard [severity derivation](/reference/events/#severity-derivation) and [time derivation](/reference/events/#time-derivation) rules.

## WAL writer

Each ingest batch writes one file per environment and service group under `wal/{env}/`. The filename combines the validated service name, arrival timestamp in milliseconds, and a process-wide counter suffix (`{service}_{unix_millis}_{4 hex digits}.ndjson`). Service names are validated rather than rewritten, so two valid services never map to the same path.

For an HTTP request, the writer processes all groups as one batch:

1. Stage every group's `.tmp` file concurrently and fsync each file.
2. Hard-link each staged file to its `.ndjson` target name, environment by environment.
3. Remove each `.tmp` file. If unlinking a `.tmp` file fails, the write still succeeds and logs `wal_tmp_unlink_failed` because WAL scans ignore `.tmp` files.
4. Fsync each environment directory that received a link. The first write into a new environment also fsyncs the WAL root directory.

Syslog and internal telemetry write one group at a time through the same steps. `trawld` acknowledges a write only after every required fsync succeeds, ensuring durability before any event enters the hot buffer.

The writer uses hard links instead of renames so it never overwrites an existing file. If a target name already exists or appears in a pending [publication marker](/architecture/recovery/#publication-markers), the writer picks a fresh name. After eight consecutive collisions, the write fails, removes the `.tmp` file, and publishes nothing.

Before choosing a name, the writer inspects the service's publication marker as a regular file, never following symlinks or blocking on FIFOs. If a marker is malformed, oversized, unreadable, or not a regular file, the writer cannot verify which filenames it protects and fails every write for that environment and service until an operator resolves the marker. See [publication markers](/architecture/recovery/#publication-markers) for how `trawld` withdraws linked files and reports left-visible files when a directory fsync fails.

## Hot buffer and the publication guard

The hot buffer stores recently ingested batches in memory until compaction drains them. Each batch has one identity, `{env}/{WAL file stem}`, which compaction uses to match and drain it. If a batch arrives with an identity already present in memory, the buffer keeps the existing batch, logs `hot_buffer_duplicate_batch` at `ERROR`, and increments `trawl_hot_buffer_duplicate_batches_total`.

Queries read the hot buffer through one shared temporary NDJSON snapshot per hot generation, tagged with the current catalog pins for its keys. If `trawld` cannot build that snapshot, the query or export returns 503 `service_unavailable` with a typed I/O cause. It never falls back to cold Parquet alone, because doing so would hide recent events.

A publication read-write lock coordinates queries, producers, compaction, and rollup:

- **Queries** acquire the read guard before selecting files and keep it through their last physical read.
- **Producers** acquire the ingest read guard from the WAL write through hot-buffer insertion so a slow producer cannot reinsert a batch that compaction already drained.
- **Compaction** acquires the write guard across Parquet publication and hot-buffer drain together so no query sees both copies or misses both.
- **Daily rollup** acquires the write guard while replacing hourly files with a daily file.

These locks coordinate operations within one `trawld` process. They do not deduplicate client retries or synchronize external readers accessing the data directory directly.

A bounded Tokio broadcast channel delivers each newly inserted batch to live SSE subscribers. A slow subscriber receives a lag notification instead of stalling ingest. The broadcast bus is not a durable replay queue.

### Hot-buffer admission

When events arrive faster than compaction can drain them, the hot buffer rejects new writes rather than evicting resident events. A rejected sender can retry, whereas dropping an acknowledged event from memory would silently hide it from queries until compaction caught up.

The hot buffer tracks both event count and serialized NDJSON bytes against `[ingest] hot_buffer_max_events` and `hot_buffer_max_bytes`. Producers follow a fixed order: parse, reserve capacity for the whole batch, acquire the ingest read guard, write the WAL, and insert into the hot buffer. A rejected batch writes nothing and never touches the publication lock, avoiding deadlock with compaction. Unused reservations from failed WAL writes or cancelled requests return immediately.

External producers (HTTP and syslog) can fill up to `15/16` of each cap. Internal telemetry can fill the entire cap so `trawld`'s own logs about an ingest stall remain visible while the stall lasts. Admission checks the internal code path rather than payload fields, so an external sender using `service=trawld` still uses the external share.

Each producer handles admission rejection differently:

- **HTTP** returns 503 `hot_buffer_full` with `Retry-After` set to the compaction interval when the request exceeds available space but fits the external share. Requests larger than the entire external share return 413 `ingest_batch_too_large`. When no free space remains, `trawld` rejects the request before decompressing the body. See [query, stream, and ingest API](/reference/api/query-ingest/).
- **Syslog** leaves the rejected group pending in arrival order and pauses reading from its frame queue until space opens. TCP backpressure slows senders while keeping connections open, while UDP drops and counts datagrams when the queue fills. See [syslog delivery under load](/operate/ingestion/#syslog-delivery-under-load).
- **Internal telemetry** keeps the rejected batch at the front of its retry queue and retries on the next flush. See [internal telemetry](/architecture/reports-telemetry/#internal-telemetry).

When occupancy reaches half of either cap, or after any rejection, compaction launches an immediate pressure pass instead of waiting for the regular interval:

- A pressure pass reads WAL files of any age and skips daily rollup. Publication still verifies under the write guard that every consumed file exists on disk so withdrawn writes are never published.
- If a pressure pass drains batches without error while the buffer remains under pressure or rejecting, another pass starts immediately.
- If a pressure pass encounters a failure, or finds WAL files and drains none of them, pressure passes pause until the next regular interval. This prevents a persistent fault (such as a blocking publication marker or an unreadable WAL file) from spinning in a tight loop while error logs enter internal telemetry.
- If a pressure pass finds no WAL files on disk, it ran before admitted writes finished flushing. Compaction waits for those inserts to wake it rather than spinning on rejections alone.
- The regular compaction interval continues running throughout. Admission clears its rejecting state once occupancy drops below a quarter of both caps.

If compaction cannot drain at all (for example, while PostgreSQL is unreachable), ingest stays rejected while queries stay complete. `/api/v1/health` returns HTTP 200 with status `degraded` and `ingest_capacity` set to `refusing`. See [hot-buffer drain stalled](/operate/operational-alerts/#hot-buffer-drain-stalled) for alerting thresholds.

## Restart visibility

After a restart, the hot buffer starts empty while the WAL still contains every acknowledged event that compaction has not yet merged. Before `trawld` binds its HTTP listener, boot **hydration** reloads those WAL files into the hot buffer. From the first response onward, every query either counts each acknowledged event exactly once or returns 503 `corpus_recovering`.

See [boot order](/architecture/recovery/#boot-order) for where hydration runs in startup. This guarantee applies to ingest-enabled nodes only, because query-only nodes never read the WAL.

### Hydration

Hydration scans all environment directories under the WAL root, including environments removed from `[ingest] envs` (the allowlist governs new ingest, not stored data). It skips any environment and service blocked by a pending publication marker, skips directories it cannot list, and opens regular files only without following symlinks.

Hydration loads a file only when its bytes match the exact format the WAL writer produces:

- The filename matches `{service}_{unix_millis}_{4 hex digits}.ndjson`.
- The file is non-empty UTF-8 with no NUL bytes and ends with a newline.
- Every line is a JSON object of scalar values with lowercase, unique keys whose re-serialization produces identical bytes.
- Every line contains `_time` and `_ingested` formatted in RFC 3339 UTC at microsecond precision, matching ingest's exact representation (including year `0000` and negative years, while rejecting years after `9999` and leap seconds that compaction cannot parse).

Hydration loads whole files without re-canonicalizing events. Any file failing validation stays on disk for compaction's decoder, ensuring a boot shortcut never shows different values in memory than in Parquet.

Files are attempted oldest first by filename timestamp. Hydration skips a file that exceeds remaining capacity and continues trying later files so the same WAL yields deterministic selection on every boot. It examines at most `hot_buffer_max_events + 1` files and reads at most `hot_buffer_max_bytes` (including bytes of rejected files), counting lines before parsing so it never allocates more events than fit.

Hydration charges the full hot-buffer caps rather than the `15/16` external share so a telemetry backlog does not block search. Because hydration is not an ingest producer, it never rejects writes, never increments `trawl_hot_buffer_admission_refusals_total`, and never triggers pressure passes. Hydrated events do not broadcast to SSE subscribers and do not count as ingested traffic. If hydration leaves occupancy at or above half of either cap, admission starts in pressure mode and transitions to rejecting on the first write that does not fit.

Each hydrated batch keeps its compaction identity and derives its age from its filename timestamp, so `trawl_hot_buffer_oldest_batch_age_seconds` reflects the oldest surviving WAL file rather than daemon uptime. `boot_hydration` logs outcome counts, loaded events and bytes, total bytes read, bound hits, remaining overhang, and duration without logging file paths. `trawl_hydration_files_total{outcome}` records the same counts. See [operations API](/reference/api/operations/) for metric outcome definitions.

A file whose original write failed to acknowledge can still reappear at boot if the writer left it visible or a power loss lost a directory fsync after withdrawal. If the sender retried that batch, its rows are counted twice, matching compaction's durability boundary.

### Overhang

Any WAL file that existed at boot and did not load into the hot buffer creates **overhang**. Overhang occurs when files exceed hot-buffer caps, fail format validation, belong to a blocked or unreadable scope, or fall past the file-examination bound. Overhang is a state on the publication gate rather than a file list. Post-boot writes cannot create overhang because every new write reaches the hot buffer before releasing the ingest read guard.

While overhang is active, queries cannot count every acknowledged event, so corpus reads return 503 `corpus_recovering` with cause `restart_backlog`. Lowering hot-buffer caps across a restart with an existing backlog creates a temporary overhang that compaction clears automatically. A contradictory publication marker, a persistently failing WAL file, or a catalog outage with an oversized backlog keeps reads blocked until an operator resolves the underlying fault.

Compaction clears overhang by running its first pass immediately on startup, taking WAL files of any age and deferring daily rollup until its normal schedule. While overhang persists, every pass takes WAL files of any age, reruns immediately when it drains at least one file (including files retired by publication-marker recovery), and waits for the regular interval if a pass drains nothing.

After each pass's WAL phase, a **coverage proof** lists the WAL without the publication guard, acquires the write guard, and verifies every listed file that is not resident in memory. Overhang clears only when the listing succeeded, no publication marker is pending, and every listed file is either resident or gone. If more than 1,024 non-resident files remain, the proof defers to the next pass. `coverage_proof` logs each attempt, and `corpus_settled` logs once when overhang clears.

### Reads while the corpus is unsettled

The corpus is unsettled whenever overhang is active or a [rollup marker](/architecture/recovery/#daily-rollup) is pending. During an unsettled state, these operations return 503 `corpus_recovering`:

- Interactive queries and exports
- Uncached field-value samples
- Manual runs of saved queries (no run record is created)
- Repin requests (the job transitions to `blocked` before scanning)

The cause is `rollup_pending` while a rollup marker exists and `restart_backlog` otherwise. Responses omit `Retry-After` because the next pass may clear a temporary backlog immediately, whereas a standing fault requires operator action.

Blocked repin jobs record the reason in their `error` field. The report scheduler skips entire polls while the corpus is unsettled, claiming no windows and advancing no cursors. Once the corpus settles, one claim covers the elapsed interval.

Operations that do not depend on complete live-corpus accounting keep working normally: live SSE streams, `| from saved` queries (which read materialized report files only), `/api/v1/schema`, `/api/v1/schema/services`, `/api/v1/health`, `/metrics`, and cached field-value hits. Schema routes read Parquet footers and report cold-only approximate counts in all states.

`/api/v1/health` reports the unsettled state under `checks.corpus` with status `degraded` at HTTP 200 so liveness probes do not restart `trawld`. `trawl_corpus_unsettled{reason}` reads `1` for each active reason. See [corpus unsettled](/operate/operational-alerts/#corpus-unsettled) for the runbook when the state lasts longer than 10 minutes.

## Compaction

The compactor collects eligible WAL files, groups them by environment and service, reads catalog pins, conforms each batch, and merges the result into the service's hourly Parquet file. Before renaming the new Parquet file into place, compaction writes a [publication marker](/architecture/recovery/#publication-markers). Under the publication write guard, it renames the output into place and drains the matching hot-buffer batches together, then retires the WAL files, removes the marker, and updates catalog bookkeeping. Failed batches stay on disk for diagnosis. See [write-time conformance](/architecture/catalog/#write-time-conformance) for cast rules.

Compaction parses each row's `_time` and `_ingested` with `TRY_CAST`. If a value is invalid, compaction falls back per row to the timestamp in that row's WAL filename, then to the compaction instant. Canonicalized events already contain valid timestamps.

Once hourly files age past their consolidation threshold, daily rollup merges them into one daily Parquet file per service sorted by `_time`. See [daily rollup](/architecture/recovery/#daily-rollup). While [overhang](#overhang) is active, compaction runs its coverage proof after the WAL phase and before daily rollup.

## Retention

Retention deletes expired date directories inside each environment. Age limits are configured per environment, while disk-pressure eviction ranks date directories across all environments by the fraction of their age allowance consumed. An unlimited age setting does not exempt an environment from disk-pressure eviction. Active recovery or repin markers pause deletion until the data directory is safe to modify. See [retention configuration](/reference/configuration/#retention).

## Storage layout

```text
data/
  EPOCH                         # storage format version (3)
  CATALOG                       # catalog identity proof when available
  prod/
    2026-09-10/
      00/nginx.parquet          # hourly output
      01/nginx.parquet
      nginx.parquet             # daily output after rollup
  scheduled/                    # materialized report results
```

Both hourly and daily layouts appear in the tree above for illustration. A completed daily rollup retires its hourly input files so queries never read both copies. The WAL can reside in a separate configured directory, and repin stages its shadow tree in a sibling directory rather than inside `data/`.

See [storage format marker](/architecture/recovery/#storage-format-marker) and [boot conformance and the CATALOG marker](/architecture/recovery/#boot-conformance-and-the-catalog-marker) for how `EPOCH` and `CATALOG` protect the data root. Read [query execution](/architecture/query-execution/) next, or [scheduled reports and telemetry](/architecture/reports-telemetry/) for how materialized reports work.
