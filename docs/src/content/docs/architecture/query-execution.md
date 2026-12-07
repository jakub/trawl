---
title: Query execution
description: Understand how Trawl compiles queries, aligns hot and cold sources, probes input columns, and isolates CPU work from the HTTP reactor.
---

Every server query captures a single catalog pin snapshot at the start and evaluates both recent in-memory events and compacted Parquet files under that snapshot. Because the hot branch applies the same guarded casts that compaction wrote into Parquet, an event evaluates identically whether it arrived a second ago or a week ago. Live SSE streams enforce the same comparison rules in Rust, while embedded `--data` queries scan local Parquet files directly without a catalog.

## Execution paths

Trawl routes queries across four execution paths depending on the request type and pipeline stages:

| Path | Used by | Engine and catalog behavior |
| --- | --- | --- |
| **Batch SQL** | `/api/v1/query`, exports, scheduled reports, captures | Compiles DSL to parameterized DuckDB SQL over a conformed hot snapshot and cold Parquet files. |
| **SQL plus Rust tail** | Pipelines containing `extract kv` | Runs upstream stages in DuckDB SQL, then evaluates downstream stages in Rust with the inherited `PinScope`. |
| **Live SSE stream** | `/api/v1/stream` | Evaluates event-bus batches in Rust under one fixed pin snapshot for the stream's lifetime. |
| **Embedded local Parquet** | `trawl query --data` | Runs DuckDB directly against local Parquet files with no daemon, catalog pins, or publication guard. |

## Parser and SQL emitter

The parser defines token boundaries and comments. The SQL emitter constructs CTEs, binds parameterized values, validates output column names, and caps expression expansion before DuckDB parses any SQL. A single DSL stage does not always map to one CTE, because the emitter merges compatible operations before flushing a CTE boundary.

`PinScope` tracks each field's catalog pin as it moves through the pipeline:

- A rename or bare alias preserves the field's pin.
- A computed replacement drops the pin.
- Grouping keys keep their pin scope, while aggregate outputs are treated as new values.
- `from saved` clears catalog typing because a materialized report's columns are not raw event fields.

Bare field comparisons against literals follow one shared rule table across SQL and Rust. See [pinned comparison semantics](/reference/dsl/#pinned-comparison-semantics) for the full operator matrix.

## Source computation

The planner narrows candidate Parquet files by environment, service, and time across hourly and daily paths. After capturing the hot snapshot, the executor resolves every candidate entry once. Literal file paths check filesystem metadata, and wildcard patterns expand through DuckDB globbing. Because DuckDB's `read_parquet` rejects an entire file list when a single pattern matches nothing, pre-resolution keeps sparse services working while collecting file evidence for error handling so vanished files are never silently ignored.

A publication read guard covers source selection through the final physical read. Compaction acquires the matching write guard around Parquet publication and hot-buffer drain together so no event appears in both union branches. See [hot buffer and the publication guard](/architecture/data-flow/#hot-buffer-and-the-publication-guard).

## Hot buffer integration

Queries read recent events from a cached temporary NDJSON snapshot representing the current hot generation. If `trawld` cannot build that snapshot, the query or export returns 503 `service_unavailable` instead of answering from cold Parquet alone.

The snapshot places every observed field name inside DuckDB's schema-detection prefix, intersects the active catalog pins with its keys, and tracks keys whose values were exclusively `null` in that generation. On the hot branch, a null-only key reads as a typed `NULL` using its catalog pin (or the cold column type when cold files contain that key). An unpinned null-only key absent from cold files is omitted, matching compaction's Parquet output.

The emitter conforms only the hot branch and reads cold Parquet columns as stored. See [hot and cold agreement](/architecture/catalog/#hot-and-cold-agreement).

## Input columns

Any field absent from the scanned input evaluates to `NULL` ([missing fields and nulls](/reference/dsl/#missing-fields-and-nulls)). To emit valid SQL for absent columns, the executor must know the exact column set before building the main query.

After source resolution and hot-snapshot selection, the executor runs a single `DESCRIBE` probe over the exact readers the query will scan:

- A `from saved` query probes its own report reader. Because a recorded run is typed by its stored columns, a live catalog pin applies only to columns present in that run, and absent fields evaluate as unpinned `NULL`.
- The probe never re-runs a glob or queries the catalog for column presence, because the catalog proves a field's type rather than its existence in a time range.
- One probe runs per request regardless of how many referenced fields are missing. The probe runs inside the request's permit, deadline, and cancel latch, and records its duration under `probe` in [query timing](/architecture/reports-telemetry/#query-timing).
- On live-corpus lanes (interactive queries, exports, and window captures), the publication read guard covers source resolution, the probe, and execution together.
- `from saved` queries and captures of recorded runs skip the publication guard because recorded runs are immutable. If retention deletes a recorded run mid-request, the read fails rather than returning `NULL`.
- Embedded `--data` queries have no publication guard and assume local files do not change while a query runs. A file added between probing and execution causes any newly introduced column to read as `NULL`.
- The executor skips the probe when a query reads only `_time` and `_ingested` with no text search, no implicit `message` extraction, and no unpinned null-only keys in the hot snapshot.

The emitter tracks known columns alongside `PinScope` through every pipeline stage. Reading a missing column emits `CAST(NULL AS <pin type>)` for pinned fields and untyped `NULL` otherwise.

When DuckDB requires a typed operand to pick an overload (timestamp inputs to `date_part`, `date_trunc`, and `date_diff`, percentile operands, and `contains` arguments), an unpinned missing field (or a `coalesce`, `if`, or `case` built solely from such fields) receives a typed `NULL` matching that function. After a dynamic `pivot`, downstream columns come from a zero-row `UNION ALL BY NAME` branch typed to the pivot aggregate, avoiding an extra `DESCRIBE` while keeping missing pivot columns typed consistently.

## Errors and fallback

Interactive query and Parquet-export entry points share one error-policy table:

- **Hot-only fallback** applies only during a cold start when no cold Parquet files exist. Any failure when cold data exists returns an error rather than partial results.
- **Unresolved columns** that still fail binding in DuckDB indicate a resolver bug. Every entry point returns 400 `unknown field` with no SQL, file path, or DuckDB error text leaked, and never retries against reduced data.
- **Missing system timestamps** (`_time` or `_ingested`) indicate a broken or foreign file. Reading a missing system timestamp returns 400 identifying the column, except `* | timechart span=1h count()` over a source missing `_time`, which returns a database error from DuckDB.
- **Vanished cold files** return a retryable 503 `cold_data_unread` rather than an empty success when source evidence proved cold files existed. Genuinely empty time ranges return zero rows, and empty Parquet exports surface their underlying error.
- **Catalog type conflicts** outside the catalog contract always fail as errors rather than falling back to read-time stringification.

## Executor pool and deadlines

The executor pool bounds concurrent DuckDB work. Request lifetimes and worker lifetimes are independent because DuckDB statement binding cannot be interrupted immediately on timeout or disconnect. A timed-out request therefore keeps its executor permit and publication read guard until its worker exits. The running-query listing shows that work, and repin cutover waits for real exclusion rather than HTTP completion.

Queries, exports, and captures enter the pool registry as soon as they appear in the running-query listing, before execution begins:

- Cancelling a request by ID aborts its wait for an executor permit or the publication guard.
- For `/api/v1/query` and exports, cancellation also aborts waiting for a preparation slot, active preparation, and `from saved` lookups.
- A request cancelled before execution starts returns 503 `service_unavailable` with `server at capacity: the query was not started`, records `capacity_refused`, and releases its permit, publication guard, and any capture admission or quota charge.
- Capture planning and admission occur before registry listing, so cancellation by ID does not reach them.

All queries, exports, and field samples share one DuckDB query database configured with memory, disk-spill, and thread limits, spilling into the query scratch directory:

- Exceeding memory or spill limits returns 503 `query_resource_exhausted`. Because those limits are database-global, one heavy query can cause concurrent queries to fail with the same error.
- Regex evaluation enforces a per-query budget inside a shared 1.25 GiB process reservation across batch queries (including DuckDB RE2 patterns) and live streams. Exceeding it returns 503 `query_resource_exhausted` with a regex cause.
- The periodic engine health sample shares the query database's memory, spill, and thread budgets without reserving regex memory. A dedicated thread samples every 10 seconds without taking an executor permit, so a full pool never fails `/api/v1/health`. Resource failures in the sample report `slow` (degraded HTTP 200) for up to 60 seconds after the last success, then `error` (HTTP 503). See [query scratch and budgets](/reference/configuration/#query-scratch-and-budgets) and [the engine sample](/operate/health/#the-engine-sample).

## Preparation off the reactor

Preparing query text parses the DSL, validates the pipeline, and compiles regex patterns. Near-limit patterns can consume roughly 0.85 seconds of CPU, so no query entry point prepares on a Tokio reactor thread. Keeping preparation off the reactor ensures heavy queries never stall `/api/v1/health`, `/metrics`, or other HTTP traffic.

Every entry point runs preparation as one blocking-pool job guarded by a shared preparation allowance. Four preparation entry points share this allowance:

- **Admission**: parses and validates queries for `/api/v1/query`, exports, saved-query create and update, and scheduled runs.
- **Validate**: parses, validates, and formats queries for `/api/v1/validate`.
- **Stream**: runs admission and live-stream compilation together for SSE setup.
- **Capture**: runs admission and bounds checks for capture planning (used by captures, compare, sightings, and context, with compare composing its statement in its own capture job first).

The preparation allowance sizes to half the CPU cores, at least 2 and at most the executor permit count (so a single-permit pool gets one preparation slot). A job waits for a slot within the request's deadline, never acquiring or waiting for an executor permit. The global request limit still applies before preparation begins. If no slot frees in time, the request returns 503 `query_resource_exhausted` with cause `preparation_allowance_exhausted`.

Each slot belongs to the blocking job rather than the HTTP request. When a request times out, disconnects, or is cancelled by ID, it signals the job to stop. The job exits at its next cancellation check and keeps its preparation slot and regex reservation until its closure finishes.

Deadline expiration during preparation returns 504 `timeout` for `/api/v1/query`, exports, `/api/v1/validate`, SSE setup, and compare statement composition. If a deadline expires during capture planning before admission, the server returns 503 `service_unavailable` with `server at capacity: the query was not started` and records `capacity_refused` (applying equally to compare, sightings, and context). A cancelled preparation never returns a 400 parse error or `valid: false`.

Window validation checks inside PostgreSQL store transactions (for saved queries and schedules) parse syntax without compiling regex patterns and run on the blocking pool without taking a preparation slot so database row locks never queue behind heavy queries.

## Rust tail and display

`extract kv` splits execution into a DuckDB SQL prefix followed by a Rust tail. The Rust tail inherits the `PinScope` at the split point and evaluates all trailing stages. Timezone display offsets apply after evaluation so all internal comparisons run on UTC timestamps. Severity columns display as canonical tokens in human-readable formats and as numeric values in machine formats. See [severity syntax](/reference/dsl/#severity-_severity).

## SSE streaming

Live streams evaluate event-bus batches directly in Rust instead of invoking DuckDB per event. Filters and stages share one catalog pin snapshot for the stream's lifetime, so a repin takes effect on live streams only after reconnecting. The Rust matcher follows the same comparison table and three-valued SQL logic as batch queries.

Because matching evaluates regexes, SSE streams also run matching off the Tokio reactor:

- The stream driver receives batches on the reactor and dispatches chunks to the blocking pool, keeping at most one active job per stream.
- Each chunk takes already-buffered events up to 256 events and 256 KiB of string payload. An individual event larger than 256 KiB runs alone because events are never split.
- A job stops accepting additional events once its serialized SSE frames reach 1 MiB, deferring remaining events to the next job.
- While a job runs, the driver pauses reads from the event bus, using the bus ring buffer as the bounded queue. If a client disconnects mid-job, the job stops at its next event or regex call and releases its SSE slot and regex reservation on drop.

Streaming rejects pipeline stages that require bounded sets or full-window aggregation. See [batch and streaming differences](/reference/dsl/#batch-and-streaming-differences). Because the event bus is bounded and lossy, a lag notification signals dropped events with no durable replay backlog.
