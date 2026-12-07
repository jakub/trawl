---
title: Health and troubleshooting
description: Verify that trawld is serving, interpret health checks and retention reach, diagnose query timeouts and 5xx failures, and inspect server logs.
---

The commands on this page target a single server. Set `TRAWL_URL` to its HTTPS API address, `TRAWL_PROFILE` to the matching CLI profile, and `TRAWL_CURL_CONFIG` to an owner-only curl config file containing the bearer header. See [Keep a key in a curl config file](/operate/access/#keep-a-key-in-a-curl-config-file) to create that file without exposing tokens on the command line.

Server stats and dashboard routes require `trawl:server_manage`. Running queries and listing active queries require `trawl:query`. Use an operator key with both `trawl-reader` and `trawl-operator`, such as `alice-ops` from [Create roles and keys](/operate/access/#create-roles-and-keys).

Queries on this page that inspect `trawld`'s own telemetry always filter on `service=trawld _producer=trawld`. Any HTTP sender can set `service=trawld`, whereas only `trawld` stamps `_producer=trawld`. See [Declared fields](/reference/events/#declared-fields).

## Check the server

To validate an installation from the server host before or after startup, run [`trawld --doctor`](/reference/configuration/#check-the-installation-with-trawld---doctor) as the service user. It checks both databases, the data root, TLS certificates, and listener settings without modifying state. To check a running server remotely, run [`trawl doctor`](/reference/cli/#doctor-mode).

For Prometheus alerts covering discards, persistence failures, compaction failures, and quarantined files, see [Operational alerts](/operate/operational-alerts/).

1. Query the health endpoint. `/api/v1/health` requires no API key:

   ```bash
   curl --fail-with-body --config "$TRAWL_CURL_CONFIG" "$TRAWL_URL/api/v1/health"
   ```

   A healthy server returns HTTP 200 with `"status":"ok"` and six checks reporting `ok`:

   ```json
   {"status":"ok","checks":{"duckdb":"ok","auth_db":"ok","storage_db":"ok","data_path":"ok","ingest_capacity":"ok","corpus":"ok"},"version":"..."}
   ```

2. Verify that `trawld` accepts your API key:

   ```bash
   curl --fail-with-body --config "$TRAWL_CURL_CONFIG" "$TRAWL_URL/api/v1/whoami"
   ```

   HTTP 200 confirms the key. HTTP 401 means the token is invalid or revoked. HTTP 403 means the key has no Trawl permissions.

3. Run a bounded query:

   ```bash
   trawl -p "$TRAWL_PROFILE" query 'last=15m | head 20'
   ```

   This returns a table of up to 20 events, or an empty table if no events arrived in the last 15 minutes. If it returns HTTP 503 or 504, see [Diagnose a 503 or 504 from a query](#diagnose-a-503-or-504-from-a-query).

On Debian, check process state with `systemctl status trawld trawl-web` and read logs with `journalctl -u trawld`. On Kubernetes, inspect pod events and each container's logs separately, including `init-auth`, and keep Secret values out of incident notes.

## Read the checks

The top-level `status` field is `ok`, `degraded`, or `unavailable`. Only `duckdb` reporting `error` makes `status` equal `unavailable` and returns HTTP 503. Every other failing check, including `duckdb` reporting `slow`, returns HTTP 200 with `"status":"degraded"`. Always inspect the individual `checks` fields rather than relying on the HTTP status code alone. See the [operations API reference](/reference/api/operations/) for the full response schema.

| Check | Failing values and meaning | First response |
| --- | --- | --- |
| `duckdb` | `slow` (HTTP 200): the engine sample missed its 250 ms budget or hit memory or spill limits, while a sample succeeded within 60 seconds. `error` (HTTP 503): another DuckDB error occurred, or no sample succeeded for 60 seconds. | For `slow`, check host CPU load and heavy queries, then wait for recovery. For `error`, read the `trawld` journal and restart only if `error` persists. Never restart for `slow` or a full query pool. |
| `auth_db` | Fleet keystore probe timed out. Bearer auth fails and `trawl_auth_failures_total{reason="backend_unavailable"}` rises. | Check PostgreSQL reachability and `[auth]` in `trawld.toml`. |
| `storage_db` | App-state store probe failed. Saved queries, history, and repin jobs fail. | Check PostgreSQL reachability and `[storage]` in `trawld.toml`. |
| `data_path` | `[data] path` is missing or unreadable. Cold data cannot be read. | Check the filesystem mount and directory permissions for the `trawl` user. |
| `ingest_capacity` | `refusing`: the hot buffer is full, so `trawld` rejects new ingest until compaction drains it. Queries stay complete. | Follow [Ingest admission refusing](/operate/operational-alerts/#ingest-admission-refusing). |
| `corpus` | `restart_backlog` or `rollup_pending`: searches, exports, manual runs, and repins return 503 `corpus_recovering`. Live tail still works. | Wait for compaction to drain the backlog. If it persists, follow [Corpus unsettled](/operate/operational-alerts/#corpus-unsettled). |

### The engine sample

The `duckdb` health check reads a cached **engine sample** instead of running a live query per health request. Every 10 seconds, a dedicated thread runs `SELECT 1` on its own DuckDB connection without taking a query executor permit or appearing in `/api/v1/queries`. Each sample has a 250 ms budget. If the budget expires, `trawld` interrupts the probe and waits for it to return before starting the next one. `trawld` completes the first sample (within the 250 ms budget) before serving traffic.

| Latest sample result | Sample succeeded in last 60s | `duckdb` | HTTP |
| --- | --- | --- | --- |
| Succeeded within 250 ms | Any | `ok` | 200 |
| Exceeded 250 ms | Yes | `slow` | 200 |
| Exceeded 250 ms | No | `error` | 503 |
| Failed with `Out of Memory` | Yes | `slow` | 200 |
| Failed with `Out of Memory` | No | `error` | 503 |
| Any other DuckDB error | Any | `error` | 503 |

Query pool saturation does not fail `/api/v1/health`. A full executor pool, retained permits after timeouts, and open live streams leave `duckdb` at `ok` because the sampler bypasses the pool. The sampler does share DuckDB's memory and spill budgets, so heavy queries can trigger `Out of Memory` on a sample. That keeps `duckdb` at `slow` (HTTP 200) so Kubernetes probes do not restart a merely busy node, until 60 seconds pass without a successful sample.

If no sample succeeds for 60 seconds, `duckdb` changes to `error`, `/api/v1/health` returns HTTP 503, and `trawld` logs an `http_failure` event with `error_class=service_unavailable` and `cause_kind=engine_sample_failed`. Kubernetes then fails readiness and restarts the pod after its liveness threshold. Acknowledged ingest survives the restart in the WAL.

Watch two metrics on `/metrics` to separate saturation from a wedged engine:

- `trawl_engine_sample_age_seconds` resets every 10 seconds while probes finish. If it grows past several multiples of 10 seconds, a probe is wedged.
- `trawl_health_check{subsystem="duckdb"}` reports `1` for both `ok` and `slow`, and `0` only for `error`.

## Inspect capacity

1. Read the query pool counters from `/api/v1/stats`:

   ```bash
   curl --fail-with-body --config "$TRAWL_CURL_CONFIG" "$TRAWL_URL/api/v1/stats"
   ```

   Compare `pool_capacity`, `pool_available`, `active_queries`, and `pool_retained`. `pool_capacity` equals `max_concurrent_queries` (defaulting to the CPU count capped at 8, or 4 if CPU count detection fails). `pool_retained` counts permits still occupied by work whose HTTP request already ended. Retained permits are a subset of in-use permits, not an additional total.

2. List active and retained queries:

   ```bash
   curl --fail-with-body --config "$TRAWL_CURL_CONFIG" "$TRAWL_URL/api/v1/queries"
   ```

   The response returns `active`, `recent`, and `retained` lists. Each `retained` entry includes `id`, `kind` (`query`, `from_saved`, `export`, `scheduled`, `sample`, or `capture`), `started`, and `retained_ms`. Entries for key-owned work include `user` and `query`. Entries for `scheduled` work include them only for callers with `server_manage`.

3. Monitor `trawl_query_permits_retained` on `/metrics`. A value that stays above zero means orphaned work is occupying pool slots. Alert on this gauge. Compare `trawl_query_permits_in_use` with `trawl_query_pool_size` to measure normal pool utilization.

4. Monitor `trawl_query_preparation_in_use` against `trawl_query_preparation_slots` on `/metrics`. Every request carrying DSL text parses and prepares its query in a preparation slot before execution (sized at half the CPU cores, between 2 and `max_concurrent_queries`). A slot stays occupied past a request's deadline until preparation finishes. If all slots remain full until a request's deadline, `trawld` returns 503 `query_resource_exhausted` with `cause_kind=preparation_allowance_exhausted`. Health checks do not use preparation slots.

`trawld` logs `query_permit_retained` and `query_permit_reclaimed` around each retained interval with metadata only (never query text). See the [query API reference](/reference/api/query-ingest/) and [operations API reference](/reference/api/operations/) for field schemas.

## Inspect ingestion and storage

1. Open **Health** in the browser with a `server_manage` key, or fetch the dashboard snapshot:

   ```bash
   curl --fail-with-body --config "$TRAWL_CURL_CONFIG" "$TRAWL_URL/api/v1/dashboard"
   ```

2. Check the browser stream status before trusting displayed numbers. If the page shows **Stale; reconnecting** or **Live updates failed**, the figures are a cached snapshot until a new stream message arrives. A live stream connection does not guarantee that the underlying storage scan succeeded.

3. Check **Syslog configuration** before reading syslog counters. If syslog is disabled, review [Receive syslog](/operate/ingestion/#receive-syslog). When received counts rise, confirm persistence with a bounded query as shown in [Confirm delivery over time](/operate/ingestion/#confirm-delivery-over-time). HTTP ingest metrics exclude syslog, and receive counts alone do not prove durability.

4. Check each storage measurement's status and age before using its totals. Treat **Awaiting measurement** and **Measurement unavailable** as unknown usage, not zero. If a scan failed after a prior success, read the retained totals alongside their displayed age and inspect the mount (see [Read the checks](#read-the-checks)). An absent query-only data root is not a measured empty directory.

5. Compare compaction counters across fresh snapshots instead of inferring an active outage from cumulative startup error totals. Successful compaction cycles can have zero eligible files, and error counts can rise alongside successful cycles. A missing last-success age means no successful cycle has finished since startup, whereas an age of zero means a cycle just succeeded.

In the terminal's **DATA PIPELINE** panel, `failed age 120s 7f/91 B` shows seven files and 91 bytes from the last complete scan, recorded 120 seconds before the snapshot. The statuses `not configured`, `awaiting measurement`, and `failed; unavailable` never mean zero.

If you monitor storage through Prometheus, the storage gauges on `/metrics` retain the last complete totals after a scan failure without exposing status or age. Flat Prometheus lines do not prove scanner health. Check the [dashboard snapshot](/reference/api/operations/) when you need scan status and age.

## Read disk and retention

The **Disk and retention** section of **Health** shows whether the data filesystem can keep your configured retention if recent daily volume repeats. It requires `server_manage` and displays the `capacity` object from the [dashboard snapshot](/reference/api/operations/).

The section reports three groups of facts:

- **Headroom.** Free space on each filesystem `trawld` writes to and the deletion floor (`min_free_disk_bytes`) on the data filesystem.
- **Pressure-deletion evidence.** Deletion counters by trigger, pressure attempts, the last sweep outcome, and each environment's oldest stored date.
- **Retention reach.** For each environment, the projected range of days out of `max_age_days` that the disk can retain.

See [Storage and retention](/operate/retention/) to configure retention limits and read headroom and pressure-deletion evidence. The subsections below explain retention reach.

`trawld` does not color reach values as good or bad and displays no "safe" badge. Because reach projects from a 7-day sample, compare the projected range directly against the history window you need.

### Read retention reach

A reach reading such as `about 38 to 52 of 90 days` means that if the observed daily volumes repeat, pressure deletion is projected to keep between 38 and 52 days of that environment's 90-day policy.

`trawld` computes reach from Parquet files already on disk:

- **Observed days** are the UTC dates from 8 days ago through 2 days ago. Today and yesterday are excluded while rollup and late arrivals settle. The UI displays the exact dates used.
- A date in that window with no Parquet files counts as a 0-byte quiet day if it is newer than the environment's oldest stored date. Dates older than the oldest date are excluded.
- The **oldest date** is the oldest date directory containing Parquet files (empty date directories do not count).
- The **disk budget** is total Parquet bytes across all environment date directories, plus available bytes on the data filesystem, minus `min_free_disk_bytes`.
- Because pressure deletion removes dates closest to expiry first, sustained pressure converges every finite-retention environment to the same fraction of its `max_age_days`. `trawld` solves for that fraction.
- The **low end** of the range uses each environment's peak observed day. The **high end** uses its mean observed day.

Each end of the range displays one of three states:

| Reading | Meaning |
| --- | --- |
| A number of days | The disk is projected to retain this many whole days of the policy. |
| The full policy | Projected fraction is 1.0 or higher, so the full policy fits. |
| The disk fills before retention is reached | `min_free_disk_bytes` is `0` (pressure deletion is disabled) and the full policy exceeds stored plus available bytes. |

The two ends can differ. For instance, the full policy can fit at the mean daily rate while falling short at the peak daily rate.

An environment with `max_age_days = 0` keeps data until disk pressure forces deletion. Its row shows stored bytes and mean daily growth without a day projection. Because pressure deletion deletes keep-forever dates last, the projection reserves all of its stored bytes. As that environment grows, it reduces the budget available to other environments, shrinking their reach even if their own ingest volume stays flat.

### Read an environment that is excluded from growth

An environment with a finite `max_age_days` and fewer than 3 observed days has no daily growth rate. This occurs for:

- A new environment during its first four days of data.
- An environment with `max_age_days` of 3 or less.
- An environment that pressure deletion has cut below 3 observed days.

`trawld` withholds reach for that environment with reason `insufficient_history`, reserves its current stored bytes, and marks it as excluded from growth. Other environments still receive projections, though their projected reach reads slightly optimistic until the new environment accumulates 3 observed days.

### Act on a withheld reach

When `trawld` cannot calculate reach, it shows a reason code instead of a range. If multiple reasons apply, `measurement_unavailable` takes precedence over `retention_suppressed`, which takes precedence over `insufficient_history`.

| Reason | Meaning | What to do |
| --- | --- | --- |
| `insufficient_history` | Fewer than 3 observed days exist, or the environment uses `max_age_days = 0`. | Wait for new environments to accumulate history. For short policies, watch headroom instead. If pressure deletion caused it, add disk space. |
| `retention_suppressed` | A repin job ran during scanning, or repin staging files remain on disk, so double-generation files skew totals. Applies to all environments. | Wait for the repin to finish and the next scan to run. If it persists, follow [Clear suppressed retention](/operate/retention/#clear-suppressed-retention). |
| `measurement_unavailable` | Either the Parquet scan or headroom scan is not `complete`. Applies to all environments. | Wait after startup for the first complete scan. If scans fail, check `data_path` under [Read the checks](#read-the-checks). |

For `retention_suppressed`, cancelled repins and repins rejected after building shadow files also suppress reach until cleanup finishes. Dry runs and repins rejected at the scan gate write no shadow files and do not suppress reach. For `measurement_unavailable`, retained failed scans never drive projections, though their raw numbers stay visible with their age.

### Why there is no "days until full" countdown

When `min_free_disk_bytes` is non-zero, the data filesystem does not fill up. Instead, once free space drops below the floor, pressure deletion removes the oldest eligible partitions. A 90-day policy silently shrinks to 40 days while free space stays flat near the floor. A "days until full" countdown would predict an event that does not occur, and a free-space graph would look stable while history disappears. Retention reach reports the real trade-off directly in days kept.

### Read the terminal summary line

The third line of the terminal monitor's **DATA PIPELINE** panel (and the TUI **Dashboard** tab for keys with `server_manage`) summarizes disk headroom and retention:

```text
free: age 2s 120.0 GB/500.0 GB  floor 1.0 GB  sweep: completed 12m 34s ago  pressure deletions: 3
```

- `free:` shows headroom status, sample age, and available out of total bytes on the data filesystem. `failed age 45s` marks a retained sample. `awaiting measurement`, `not configured`, and `failed; unavailable` omit byte totals.
- `floor` shows the configured `min_free_disk_bytes`, or `pressure deletion off` when set to `0`.
- `sweep:` shows the outcome and age of the last retention sweep, or `none yet`.
- `pressure deletions:` counts `disk_pressure` directory removals since `trawld` started.

At 80 terminal columns, only `free:` and `floor` appear. The sweep outcome and deletion count appear starting around 140 columns. The line omits per-environment reach because no single environment represents the whole installation.

## Diagnose a 503 or 504 from a query

`[server] timeout_secs` (30 seconds by default) starts a single deadline right after authentication covering admission, queueing, and execution. Where the deadline expires determines whether `trawld` returns 503 or 504. `trawld` also returns 503 when results would be incomplete, when query resource budgets are exhausted, or when preparation slots are full.

| Symptom | Meaning | Action |
| --- | --- | --- |
| 503 `server at capacity: the query was not started` | Deadline expired in the pool queue before execution started. No query history row is written. | Check `pool_retained` and `/api/v1/queries`. Cancel retained work or raise `max_concurrent_queries`. |
| 504 `query timed out` | Deadline expired after execution began. The worker may still keep its permit. | Find the ID in `retained` from `/api/v1/queries` and cancel it. |
| `trawl_query_permits_retained` stays above `0` | Finished or timed-out requests still occupy executor permits. | Cancel each retained query ID. |
| 503 `corpus_recovering` | Corpus is unsettled after a restart or interrupted rollup. | Check `checks.corpus` in `/api/v1/health` and follow [Corpus unsettled](/operate/operational-alerts/#corpus-unsettled). |
| 503 `query_resource_exhausted` (`cause_kind=duckdb_resource_exhausted`) | Query exceeded DuckDB memory or spill budget. No `Retry-After` header is sent. | Narrow the time range or simplify the query. Raise `query_memory_limit` or `query_spill_max_bytes` (plus container memory) if normal queries hit it. |
| 503 `query_resource_exhausted` (`cause_kind=regex_budget_exhausted` or `regex_reservation_exhausted`) | Query exceeded per-query or shared regex memory bounds. No `Retry-After` header is sent. | Simplify or split patterns for `regex_budget_exhausted`. Retry later, close idle live streams, or cancel retained work for `regex_reservation_exhausted`. |
| 503 `query_resource_exhausted` (`cause_kind=preparation_allowance_exhausted`) | All query preparation slots stayed busy until the deadline. No `Retry-After` header is sent. | Retry with backoff and check `trawl_query_preparation_in_use` against `trawl_query_preparation_slots` for bursts of heavy queries. |
| 503 `recent events could not be read for this query` | `trawld` could not snapshot the hot buffer and rejected the query rather than omit recent events. | Inspect `cause_kind` on the `http_failure` event and check the `trawld` journal for I/O errors. |

**Regex memory bounds.** All batch queries, exports, and live streams share a fixed 1.25 GiB regex memory reservation with no configuration key. Open live streams occupy part of that pool with their compiled patterns for as long as they stay connected. Batch queries and exports reserve RE2 memory per regex call per thread until the worker finishes (even past a request timeout). `regex_budget_exhausted` means one query requested more than the single-query ceiling (32 MiB of compiled patterns or 512 MiB of the shared reservation) and will fail identically on retry. `regex_reservation_exhausted` means concurrent work currently occupies the shared pool. See the [query API reference](/reference/api/query-ingest/) and [query scratch and budgets](/reference/configuration/#query-scratch-and-budgets).

**Canceling queries.** Send `DELETE /api/v1/queries/{id}` using a key with `server_manage` (or `query_cancel` if the same key submitted the query). The response `{"cancelled":true,"query_id":N}` acknowledges the request, and repeated cancellations are harmless. If a query is already inside DuckDB's bind phase, DuckDB cannot interrupt the bind, so the permit returns only once bind finishes.

## Find the slow phase of a query

Use `query_timing` telemetry events to locate where a slow or timed-out query spent its time. `trawld` emits one `query_timing` event for every DSL query that reaches validation, including interactive queries, `from saved` queries, exports, captures, scheduled runs, manual runs, validation errors, and capacity rejections. Live tail and field sampling emit none.

Each phase duration is an integer in microseconds named `query_<phase>_us` (such as `query_bind_us`). See [Query timing](/architecture/reports-telemetry/#query-timing) for the full phase list.

1. Read the `X-Request-Id` response header from the slow request and query its timing event:

   ```bash
   trawl -p "$TRAWL_PROFILE" query 'service=trawld _producer=trawld event_type=query_timing request_id=01K5EXAMPLE0000000000000000 last=24h | table _time, query_id, kind, outcome, timing_complete, query_observed_us, query_pool_wait_us, query_source_us, query_bind_us, query_execute_us, query_other_us'
   ```

   If you have a `query_id` from `/api/v1/queries` or an `http_failure` event instead, filter on `query_id` with a tight time bound because query IDs reset to `0` on every `trawld` restart:

   ```bash
   trawl -p "$TRAWL_PROFILE" query 'service=trawld _producer=trawld event_type=query_timing query_id=4182 last=1h | table query_bind_us, query_execute_us, query_pool_wait_us'
   ```

   Scheduled and manual report runs have no HTTP request and carry `run_id` (matching the [report run](/reference/api/reports/) ID) instead of `request_id`.

2. Compare the phase durations to find the bottleneck:

   - **Absent fields** mean the query never entered that phase (for example, `query_saved_lookup_us` appears only for `from saved`, `query_write_us` only for captures, and `query_probe_us` only for `timechart` or [input-column probes](/architecture/query-execution/#input-columns)).
   - **A `0` value** is a real measurement of less than 1 microsecond.
   - **`query_observed_us`** covers the full window from request entry (matching `execution.duration_ms` on standard queries, and starting before `dsl_check` through `render` on exports).
   - **`query_other_us`** is unattributed time. On a complete event, the present phases plus `query_other_us` equal `query_observed_us`. Report a large `query_other_us` as a measurement gap.
   - **`duckdb_attempts`** counts main-statement bind attempts. When it exceeds `1`, `fallback` reports `hot_only`, and `query_bind_us` and `query_execute_us` sum across all attempts.
   - **Rejected captures** still write timing events: bounds rejections emit `outcome=error` and `work_started=false` with `query_dsl_check_us`, while admission-gate rejections emit `outcome=capacity_refused` and `work_started=false`.

3. Aggregate phases across queries to spot systemic slowdowns:

   ```bash
   trawl -p "$TRAWL_PROFILE" query 'service=trawld _producer=trawld event_type=query_timing outcome=success last=24h | stats count(), p95(query_observed_us), p95(query_pool_wait_us), p95(query_source_us), p95(query_hot_snapshot_us), p95(query_bind_us), p95(query_execute_us), p95(query_other_us) by kind'
   ```

   High `query_pool_wait_us` indicates executor pool contention (see [Inspect capacity](#inspect-capacity)). High `query_bind_us` or `query_execute_us` points to DuckDB cost for that query shape.

The `outcome` field is `success`, `error`, `capacity_refused`, `timeout`, or `abandoned`. An `error` event records `error_class` without error text. A `capacity_refused` event has `work_started=false` and records whichever wait expired (`query_pool_wait_us`, `query_publication_wait_us`, or `query_saved_lookup_us`). `abandoned` with `work_started=false` means the client disconnected before work started.

### Join a timed-out query to its final totals

When a query times out or its client disconnects while executing, `trawld` writes a partial `query_timing` event immediately with `timing_complete=false`:

- Completed phases are recorded, while the active unfinished iteration is not recorded. If a phase completed an earlier iteration (such as the first bind before a `hot_only` fallback), its field contains only the completed iteration.
- `active_query_phase` identifies the running phase and `active_elapsed_us` reports how long its current iteration ran.
- `query_observed_us` equals the finished phases plus `active_elapsed_us` plus `query_other_us`.

Once the worker finishes and releases its permit, `trawld` emits `query_permit_reclaimed` with the same `query_id` and `request_id` (or `run_id`), carrying the final phase totals, `duckdb_attempts`, `fallback`, and `physical_outcome` (`completed`, `failed`, `cancelled`, `panicked`, or `not_started`). A `not_started` reclaim occurs when a capacity rejection handed work to a worker just as its deadline expired, and it includes no phase timings. If the worker had already finished when the deadline fired, `trawld` emits one complete `query_timing` event with `outcome=timeout` and `timing_complete=true`, with no reclaim event.

Join both events on `request_id` (or `run_id`) rather than `query_id` alone:

```bash
trawl -p "$TRAWL_PROFILE" query 'service=trawld _producer=trawld event_type=query_timing,query_permit_reclaimed request_id=01K5EXAMPLE0000000000000000 last=24h | table _time, event_type, query_id, outcome, timing_complete, active_query_phase, active_elapsed_us, physical_outcome, retained_ms, query_bind_us, query_execute_us'
```

To see which phase timeouts stall in across the server:

```bash
trawl -p "$TRAWL_PROFILE" query 'service=trawld _producer=trawld event_type=query_timing timing_complete=false last=24h | stats count() by outcome, active_query_phase'
```

Timing events are best-effort telemetry. If the telemetry buffer fills, `trawld` drops them and increments `trawl_telemetry_events_dropped_total`, so a missing `query_timing` event does not prove a query did not run.

## Trace a server failure

Every HTTP 5xx response from `trawld` (including `/api/v1/health`) emits one `http_failure` event. It logs explicit structured fields without raw request paths, user agents, or error text so generated SQL, event values, and query DSL stay out of shared telemetry.

| Field | Description |
| --- | --- |
| `request_id` | ULID returned in the response's `X-Request-Id` header. |
| `method` | Standard HTTP method name, or `OTHER`. |
| `route` | Matched route template (such as `/api/v1/query`), or `<unmatched>`. Never the raw path. |
| `status` | HTTP status code returned. |
| `latency_ms` | Elapsed request duration in milliseconds. |
| `stage` | Request stage reached: `pre_admission`, `admitted`, `handler_error`, `panicked`, or `unrecorded`. |
| `reached` | Present only when `stage=unrecorded`: `pre_admission`, `admitted`, or `handler`. |
| `error_class` | Closed server error class (`panic` for a caught panic, `unknown` if unrecorded). |
| `cause_kind` | Closed typed cause beneath `error_class` (see categories below), `unknown`, or `none`. |
| `query_id` | Query ID, if the request allocated one. |
| `key_id` | Rate-limited API key ID, if metered. |
| `peer_addr` | Client IP address, present only when the request was not metered by a rate limiter. |

Common `cause_kind` values group by subsystem:

- **I/O and storage.** OS error kinds such as `io_storage_full` or `io_permission_denied`.
- **Query engine.** `duckdb_failure`, `duckdb_resource_exhausted`, `regex_budget_exhausted`, `regex_reservation_exhausted`, `preparation_allowance_exhausted`, and `engine_sample_failed`.
- **Database and auth.** PostgreSQL pool kinds such as `pg_pool_timed_out`, plus `auth_worker`.
- **Admission and recovery.** `hot_buffer_full`, `request_limit_reached`, `restart_backlog`, and `rollup_pending`.
- **Fallback values.** `unknown` when a server fault kept no typed source (such as an `internal` error or an auth-layer 500 or 503). `none` when `error_class` is the full cause (`timeout`, `panic`, capacity rejection, or unrecorded).

The `stage` field narrows where the failure happened:

| `stage` | Meaning |
| --- | --- |
| `pre_admission` | Failed before rate limiting (for example, auth database down or request limit reached). |
| `admitted` | Failed after rate limiting, before reaching the handler. |
| `handler_error` | The route handler returned a typed error. |
| `panicked` | `trawld` caught a panic while serving the request. |
| `unrecorded` | Returned a 5xx without recording a failure. Check `reached` to locate the bug. |

HTTP 503 and 504 responses log at `WARN` because both are expected load outcomes. All other 5xx responses log at `ERROR`.

### Trace a request by ID

1. Read the `X-Request-Id` header from the failed response.
2. Query the `http_failure` event and sibling request events:

   ```bash
   trawl -p "$TRAWL_PROFILE" query 'service=trawld _producer=trawld request_id=01K5EXAMPLE0000000000000000 last=24h | table _time, event_type, _severity, route, stage, reached, error_class, cause_kind, query_id'
   ```

3. If `query_id` is present, inspect the query lifecycle events (`query_failed` includes `query_id` and `error_class`):

   ```bash
   trawl -p "$TRAWL_PROFILE" query 'service=trawld _producer=trawld query_id=4182 last=24h | table _time, event_type, _severity, error_class, duration_ms'
   ```

4. If `stage=unrecorded`, report a bug noting the `route`, `status`, and `reached` value.

### Request-limit rejections and unmetered caps

Requests rejected at `[server]`'s [request limit](/reference/configuration/#the-request-limit) emit `http_failure` at `WARN` with `error_class=service_unavailable`, `cause_kind=request_limit_reached`, and `stage=pre_admission`. Because they are unmetered, they share a fixed process-wide telemetry persistence cap of 60 events per minute. Excess events write to stdout only and increment `trawl_telemetry_events_dropped_total{reason="unmetered_cap"}` (and emit at most one `telemetry_dropped` summary per minute with `dropped_events_unmetered_cap`).

During a flood, count rejections with Prometheus metrics rather than logs:

- `trawl_http_requests_refused_total{allowance}` counts rejections across `regular`, `probe`, and `control` allowances.
- `trawl_http_requests_in_progress{allowance}` shows current concurrency, and `trawl_http_request_allowance{allowance}` reports each limit (configured value for `regular`, fixed at `3` for `probe` and `4` for `control`).

The `probe` allowance serves `GET` and `HEAD` on `/api/v1/health` and `/metrics`. The `control` allowance serves query listing and cancellation. A rising `control` rejection counter alongside `401` responses indicates invalid-token floods occupying the control allowance during key verification. Block offending clients at the network layer. `/api/v1/health` shares the API listener port, so network policies cannot isolate health traffic from API traffic on that port.

### Panic diagnostics

A caught panic emits one `ERROR` log line with `event_type=panic` on target `trawl_server::panic`, reporting `file`, `line`, `column`, and `thread` without the panic message. This event writes to stdout (and `log_file` when enabled) and never enters stored telemetry. The request's `http_failure` event with `stage=panicked` is the stored record.

If `trawld` runs with its interactive terminal monitor enabled (stdout attached to a terminal without `--no-monitor`) or if `RUST_LOG` filters out `trawl_server::panic`, `trawld` still writes one summary line to stderr:

```text
trawld: panicked at FILE:LINE:COLUMN on thread 'NAME'
```

## Restore missing log lines

If expected `trawl_server` or `fleet_auth` log lines are missing from the journal or stored telemetry:

1. Check for a `RUST_LOG` parse warning:

   ```bash
   journalctl -u trawld | grep config_warning
   ```

   `RUST_LOG is set but could not be parsed` means `trawld` ignored the variable and fell back to its default without logging the invalid string.

2. Compare your `RUST_LOG` value against `trawld`'s default filter:

   ```text
   trawl_server=info,trawld=info,fleet_auth=info,auth.backend=info,storage.backend=info,preauth.transport=info
   ```

Set a valid `RUST_LOG` that retains all six targets, then restart `trawld` (edit `/etc/default/trawld` on Debian or `logLevel` in Helm values). The same filter controls both stdout and [`internal_telemetry`](/reference/configuration/#ingest).

| Target | Scope |
| --- | --- |
| `trawl_server` | HTTP handlers, ingestion, and compaction |
| `trawld` | Startup, configuration warnings, and task panics |
| `fleet_auth` | Authentication middleware |
| `auth.backend` | Fleet keystore failures |
| `storage.backend` | App-state store failures |
| `preauth.transport` | TLS handshakes and connection errors |

Setting a bare global `info` filter also enables verbose dependency logs.

`trawl-web` uses its own `RUST_LOG` defaulting to `trawl_web=info,fleet_auth=info` (`/etc/default/trawl-web` on Debian, `web.logLevel` on Helm). Copying `trawld`'s filter to `trawl-web` omits `trawl_web` and silences proxy session, origin, and upstream diagnostics.

Configuration-file parse errors happen before tracing initializes. They print directly to stderr with the resolved config path and never enter stored telemetry.

## Read the error text of a failure

Every API key with `trawl:query` can query stored telemetry. To avoid exposing OS paths, driver messages, or raw SQL to all query readers, events at `INFO` and above omit third-party error text and report only the closed `cause_kind` (such as `io_permission_denied` or `io_storage_full`) and `error_class`.

Full error text is logged at `DEBUG` on the same `event_type` and target. To capture it:

1. Raise the target to `debug` in `RUST_LOG` (most events use `trawl_server=debug`, startup events use `trawld=debug`, and app-state store errors use `storage.backend=debug`).
2. Restart `trawld` and wait for the error to recur.
3. Restore the default `RUST_LOG` filter when done.

:::caution
Because `RUST_LOG` feeds both stdout and [`internal_telemetry`](/reference/configuration/#ingest), every key with `trawl:query` can read `DEBUG` error text in `service=trawld` while `debug` logging is active.
:::

## Find authentication failures

If a client receives HTTP 401 or 403 and `service=trawld _producer=trawld` shows no matching event, check stdout (the systemd journal or `kubectl logs`) or Prometheus instead. Events from `fleet_auth`, `auth.backend`, `preauth.transport`, `trawl_server::policy::unmetered`, `trawl_server::panic`, and child targets beneath `trawl_server::transport::failure::unmetered` never enter stored telemetry regardless of `RUST_LOG`. Only the exact `trawl_server::transport::failure::unmetered` target persists under the 60-event-per-minute cap.

These stdout-only events also write to `log_file` if `log_file` is configured and either `[ingest] enabled` or `internal_telemetry` is `false`. When both are enabled, `trawld` does not open `log_file`.

For aggregate counts, read `trawl_auth_failures_total{reason}` on `/metrics`:

| `reason` | Meaning | Fix |
| --- | --- | --- |
| `unauthorized` | Bearer token missing, invalid, or revoked (HTTP 401). | Issue or update the client key. |
| `no_trawl_grant` | Key is valid but has no Trawl permissions (HTTP 403). | Assign a Trawl role to the key. |
| `forbidden` | Key lacks the permission required by the route (HTTP 403). | Grant the required permission. |
| `backend_unavailable` | Fleet keystore probe failed. | Check `auth_db` under [Read the checks](#read-the-checks). |
| `internal` | Authentication middleware error. | Inspect the `trawld` journal. |

`trawl_auth_failures_total` omits key names and request paths. Ship `trawld`'s stdout stream through your collector when you need those fields.

`trawld` and `trawl-web` color stdout only on interactive terminals (and never when `NO_COLOR` is set), so journald and `kubectl logs` receive plain text. When Vector ships the `trawld` journal back into the same Trawl server (as in [Vector on Linux](/getting-started/vector-integration/)), telemetry events appear twice: once as `_producer=trawld` and once as `_producer=http`. Filter on `service=trawld _producer=trawld` for structured telemetry and `service=trawld _producer=http` for stdout-only auth and transport diagnostics. Do not drop `trawld`'s stdout completely just to remove duplicates, or you will lose stdout-only diagnostics.

## Enable the query debug log

Enable the query debug log when you need raw DSL, generated SQL with bound parameter values, source paths, and sample rows for a query. Each entry includes the authenticated identity and can expose more data than the event corpus.

1. Set `[server] query_log` in `trawld.toml`, set `TRAWL_QUERY_LOG`, or pass `--query-log` pointing inside a directory writable only by `trawld` (such as `/var/lib/trawl`).
2. Restart `trawld` and confirm the `query_log_enabled` warning in the journal.
3. Tail the JSON log:

   ```bash
   tail -f /var/lib/trawl/query-debug.log | jq
   ```

`trawld` creates the file with mode `0600`, tightens looser existing files, and rejects symlinks at that path. When the file reaches `[server] query_log_max_bytes` (100 MiB by default, or `0` to disable rotation), `trawld` renames it to `<path>.1` and opens a fresh file, retaining one rolled-over file.

## Remove the query debug log

1. Unset `[server] query_log`, `TRAWL_QUERY_LOG`, and `--query-log`.
2. Stop `trawld`.
3. Delete the active log file and its `.1` rollover file.
4. Start `trawld`.

Do not delete the active file while `trawld` is running. Deleting it leaves `trawld` writing to an unlinked inode without freeing disk space and causes the next rollover rename to fail. After a failed rename, `trawld` retries once another `query_log_max_bytes` has been written, logging one warning per attempt. If a rename succeeds but opening the new file fails, `trawld` reverses the rename. If reversing also fails, `trawld` closes the query log until restart.

Default telemetry for queries, exports, and streams records `query_id`, `query_len`, actor, outcome, timing, and `error_class`, never raw DSL. Raw query text appears only in query history, this debug log, and the `DEBUG` events `query_text` and `query_error_text`.
