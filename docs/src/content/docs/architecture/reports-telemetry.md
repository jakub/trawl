---
title: Scheduled reports and telemetry
description: Understand how scheduled report windows tile without gaps, how lag handles late-arriving logs, and how trawld records internal telemetry and query timing.
---

Scheduled reports divide time into contiguous, non-overlapping windows so consecutive runs sum cleanly without gaps or double-counting. Internal telemetry routes `trawld`'s own operational events and per-query phase timings through the same WAL and query engine under strict memory bounds and explicit drop counters so diagnostics never destabilize log ingest.

## Scheduled reports

Combining a saved query with a schedule produces materialized report runs. PostgreSQL stores the schedule and run metadata, while materialized Parquet results are written under `data/scheduled/`. Because each stored run captures the original query output, re-running the saved query's DSL later can produce different results if retention or repin changed the underlying corpus. See [saved queries, schedules, and runs API](/reference/api/reports/) for field definitions.

### Tiling windows and catch-up

A schedule configured with `window = "since_last"` tracks a `covered_through` watermark at the end of the newest successful run. Each subsequent run spans from that watermark to the schedule's fire boundary. Because the watermark advances only on success, a failed run leaves the watermark unchanged and the next successful run covers both intervals in a single window. By contrast, a fixed trailing window such as `window = "2h"` re-measures from every fire boundary and does not backfill missed intervals.

The scheduler fires along a planned cursor rather than measuring elapsed time since the previous run. Slow runs, late polls, and restarts leave the cursor anchored to schedule boundaries. When multiple boundaries pass while `trawld` is down or busy, the next tick selects the latest boundary at or before now, coalescing missed fires into one catch-up run.

To prevent long downtime from launching a multi-week query, catch-up clamps the window start forward whenever a gap exceeds `max_catchup_intervals`. A clamped run sets `window_truncated: true` and increments `trawl_scheduler_window_truncated_total` (applying to both scheduled and manual runs of `since_last` schedules). Events outside the clamped window remain in the corpus even though they are excluded from the report.

### Concurrency gates for scheduled and manual runs

Scheduled and manual report runs use separate concurrency gates so background reports cannot starve interactive queries and manual triggers cannot flood the executor pool:

- **Scheduled run cap:** On pools with two or more executor permits, in-flight scheduled runs are capped at `floor(max_concurrent_queries / 2)` (at least 1). A 4-permit pool allows at most 2 scheduled runs, leaving 2 permits for interactive queries. A 1-permit pool allows 1 scheduled run. Due schedules past the cap wait for a later poll (oldest due first) and coalesce missed boundaries automatically.
- **Manual run gate:** Each API key can run at most 1 manual run at a time, and the server enforces a global cap of `max(1, max_concurrent_queries / 4)` (1 manual run on a 4-permit pool). Requests past either limit fail immediately with 429 `manual_run_busy` before claiming a window, spending no run budget and moving no cursor or watermark.
- **Independent lease accounting:** Both gates track a run until its full execution finishes (window claim, preparation, DuckDB execution, and Parquet result write), even after a timeout or client disconnect. Because the claim and execution share one task, a client disconnect during the claim still lets the claimed run finish cleanly. Both gates are independent, and once admitted, both kinds of runs queue for the same executor permits. `trawl_net_run_leases_in_use{origin}` and `trawl_net_run_lease_limit{origin}` expose live utilization.

Each scheduler poll queries only enabled due schedules that still have run budget left, so paused or exhausted schedules add zero poll overhead. If a due schedule's API key is revoked, expired, or missing `query` or `saved_query` permission, the poll checks that key once, caches the rejection for the remainder of the poll, and logs one `scheduler_skip` event with the count of skipped schedules. Valid keys are rechecked at every claim. Each claim and listing page waits at most 5 seconds for database locks before releasing its lease or ending the poll.

### Late-arrival lag

Reports filter on `_time` (the event's sender timestamp) so results match interactive queries over the same interval and benefit from partition pruning. Because network or collector delays can deliver events after their timestamp boundary passes, `lag` shifts both window endpoints backward without widening the window. With `lag = "5m"`, the `03:00` run covers up to `02:55`, capturing an event stamped `02:54` that arrived at `02:58`.

Use the [`from saved` stage](/reference/dsl/#from-saved) to query materialized report files instead of re-executing the original DSL. `from saved` clears catalog pin scope so a report column sharing a name with an event field does not inherit that event field's type.

## Internal telemetry

When internal telemetry is enabled, a tracing layer converts `trawld` operational events into standard `service=trawld` records through the same [event contract](/reference/events/) used by external producers. Payload attributes cannot override `service=trawld`. Internal telemetry activates after boot hydration completes and logs `internal telemetry enabled` at `INFO`. See [boot order](/architecture/recovery/#boot-order).

Each flush writes its batch to the WAL on Tokio's blocking pool and publishes to the hot buffer and SSE only after the WAL write succeeds. Failed writes stay in a FIFO retry queue that drains oldest first in coalesced batches of up to 4 MiB. A cancelled write has already consumed its batch and counts those events as dropped.

Before writing to the WAL, telemetry reserves hot-buffer capacity. Internal telemetry can fill the entire hot buffer, whereas HTTP and syslog stop at `15/16` of each cap so `trawld` can keep recording diagnostic logs during an ingest stall. If even that reserved space is full, the flush keeps its batch at the front of the retry queue without recording a write failure or dropping events, retrying on the next cycle after compaction drains. A single event exceeding a full hot-buffer cap can never fit and is dropped as a `buffer_cap` loss. See [hot-buffer admission](/architecture/data-flow/#hot-buffer-admission).

`telemetry_buffer_max_bytes` bounds total memory across the active buffer, queued retry batches, and any in-flight write. At capacity, `trawld` drops the oldest queued batches first, then incoming events. `trawl_telemetry_events_dropped_total` tracks losses across `buffer_cap`, `preinit_cap`, `write_crashed`, and `unmetered_cap`, while `trawl_telemetry_bytes_dropped_total` tracks the first three (`unmetered_cap` counts events only). Because telemetry sheds load under pressure, missing internal logs never prove the daemon was idle.

### Query timing

Prometheus metrics at `/metrics` show when queries slow down, but cannot show which execution stage caused latency for an individual request. `trawld` therefore writes one `query_timing` internal telemetry event for every DSL query, breaking elapsed time into microsecond phase durations. Running a DSL `stats` query over `query_timing` events identifies bottlenecks behind authentication without exposing query metadata on unauthenticated `/metrics`. See [find the slow phase of a query](/operate/health/#find-the-slow-phase-of-a-query) for query recipes.

Every DSL query that reaches validation emits one `query_timing` event, including validation errors and capacity rejections. The `kind` field distinguishes `query`, `from_saved`, `export`, `scheduled` (covering both scheduled and manual report runs), and `capture` (for [captured results](/reference/api/captures/)). Rejected captures emit `outcome=error` for bounds rejections and `outcome=capacity_refused` for admission-gate rejections, both with `work_started=false`. Live SSE streams and field-value sampling do not emit `query_timing` events because SSE never runs DuckDB and field sampling does not execute user DSL.

Each phase duration is recorded as an integer microsecond count in `query_<phase>_us`. Unentered phases are omitted, while a present `0` is a measured value. Re-entering a phase accumulates into the same field:

| Phase | Covers |
| --- | --- |
| `dsl_check` | Entry-point DSL parsing and pipeline validation. |
| `saved_lookup` | `from saved` resolution, including its PostgreSQL read. |
| `pool_wait` | Wait for an executor pool permit. |
| `publication_wait` | Wait for the publication read guard (absent for `from_saved`). |
| `startup` | Blocking-pool dispatch latency before worker execution begins. |
| `source` | Source resolution, Parquet file discovery, and catalog pin snapshot. |
| `hot_snapshot` | Hot-buffer snapshot lookup or build under lock. |
| `emit` | Worker parse and SQL emission, including fallback and debug re-emits. |
| `probe` | Input-column and timechart input probes (both bind and execution). |
| `bind` | DuckDB statement binding of the main query (ends when `prepare` returns). |
| `execute` | Statement execution through the last materialized row, including Parquet staging. |
| `copy` | Parquet `COPY` execution and temporary cleanup. |
| `post` | Rust tail stages, row capping, reordering, severity rendering, vanished-result checks, and capture slicing. |
| `write` | Capture Parquet staging, copy, fsync, and publication in the results root. |
| `render` | Export response serialization or Parquet readback. |

Each unit of work counts in one phase only. Probe binding counts in `probe` rather than `bind` or `execute`, while binding inside DuckDB's `COPY` counts wholly in `copy`.

Metadata fields on `query_timing` identify the request and outcome without logging any user identity, role, DSL text, SQL, literals, file paths, or error strings:

| Field | Value |
| --- | --- |
| `query_id` | Executor pool query ID (resets to `0` on `trawld` restart). |
| `kind`, `format` | Execution kind. `format` is `csv`, `json`, or `parquet` on exports only. |
| `request_id` | HTTP request ULID from `X-Request-Id` (absent on report runs). |
| `run_id` | Report run ID (present on scheduled and manual runs only). |
| `outcome` | `success`, `error`, `capacity_refused`, `timeout`, or `abandoned`. |
| `work_started` | Whether the worker crossed its execution-start boundary. |
| `error_class` | Closed server error class (present when `outcome=error` only). |
| `timing_complete` | `false` when `trawld` emitted the event while worker execution was still running. |
| `active_query_phase`, `active_elapsed_us` | On partial events, the phase still executing and its elapsed microseconds. |
| `duckdb_attempts` | Number of DuckDB bind attempts for the main statement. |
| `fallback` | Reason for multiple bind attempts: `none` or `hot_only`. |
| `query_observed_us` | Total observed wall time. Matches `execution.duration_ms` for queries, and spans pre-`dsl_check` through `render` for exports. |
| `query_other_us` | Non-negative residual time outside all measured phases. |

On a complete event, the present phase fields plus `query_other_us` sum exactly to `query_observed_us`. On a partial event, finished phases plus `active_elapsed_us` plus `query_other_us` sum to `query_observed_us`.

Because an active DuckDB bind cannot be interrupted immediately, a timed-out or abandoned request emits a partial `query_timing` event right away without waiting for its worker. When that worker finishes later, `query_permit_reclaimed` records the final phase totals, `duckdb_attempts`, `fallback`, and `physical_outcome` (`completed`, `failed`, `cancelled`, `panicked`, or `not_started`). The pool registry lock ensures exactly one side emits the final timing event. If the worker already finished and released its permit before the timeout fired, the request emits a complete `query_timing` event with `outcome=timeout`.

### What telemetry does not cover

- **Other processes:** Internal telemetry covers `trawld` only. `trawl-web`, `trawl`, and `fleet-admin` write logs to stdout and stderr for your host collector.
- **Transient key changes:** Keystore changes are observed by a coalescing poll, so an API key created and deleted between polls leaves no telemetry record.
- **Raw query text:** Query lifecycle events include query IDs, outcomes, row counts, and timings, never raw DSL. Retrieve query text through authenticated query history or the query debug log.
- **Telemetry protocols:** Metrics are exposed in Prometheus format only, with no OTLP log or trace export.
- **Pre-authentication traffic:** Log targets `fleet_auth`, `auth.backend`, `preauth.transport`, and `trawl_server::policy::unmetered` never enter the WAL regardless of `RUST_LOG`, preventing unauthenticated traffic from growing the corpus. `trawl_auth_failures_total{reason}` counts those failures instead.
- **Unmetered 5xx events:** Server-side 5xx errors on the exact target `trawl_server::transport::failure::unmetered` do write `http_failure` events to the WAL under a process-wide cap of 60 events per minute (child targets never persist). Excess events stay on stdout and increment `unmetered_cap` drops. See [trace a server failure](/operate/health/#trace-a-server-failure).
- **Panic diagnostics:** Panic records on `trawl_server::panic` log only the source location (never the panic message) to stdout and `log_file`, never to the WAL. If stdout is owned by the terminal monitor with no `log_file`, or if `RUST_LOG` filters the target, `trawld` also prints the location line to stderr while the caught request writes the stored failure event.
