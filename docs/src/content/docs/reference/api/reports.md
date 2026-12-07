---
title: Saved queries, schedules, and runs API
description: Manage saved queries, configure report schedules, trigger manual runs, and read report run results and statistics.
---

Manage saved queries, configure fixed-interval report schedules, trigger manual runs, and read materialized report results under `/api/v1/saved` and `/api/v1/runs`. See [HTTP API overview](/reference/api/#conventions) for authentication, shared error codes, and result column encoding, and [scheduled reports](/architecture/reports-telemetry/#scheduled-reports) for window mechanics.

## Saved queries

### Saved query list

`GET /api/v1/saved` · Permission: `saved_query`

Lists the calling key's saved queries sorted by name, including each query's schedule when one exists.

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" "$TRAWL_URL/api/v1/saved"
```

**Response**

```json
{
  "queries": [
    { "id": 7, "name": "errors-by-service", "query": "_severity>=error | stats count() by service", "created_at": "2026-09-01T09:00:00+00:00", "updated_at": "2026-09-01T09:00:00+00:00",
      "schedule": { "id": 3, "saved_query_id": 7, "interval": "1h", "interval_secs": 3600, "enabled": true, "total_runs": 2, "exhausted": false, "next_fire_at": "2026-09-11T09:00:00.000000Z", "created_at": "2026-09-01T09:00:00+00:00", "updated_at": "2026-09-01T09:00:00+00:00" } }
  ]
}
```

`schedule` is omitted when the saved query has no schedule. Its schema matches [set a schedule](#set-a-schedule).

### Create a saved query

`POST /api/v1/saved` · Permission: `saved_query`

Validates and stores a named DSL query.

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| `name` | body | string | yes | Display name (unique per key, case-sensitive). Outer whitespace is trimmed, while interior spaces, punctuation, and safe Unicode are preserved. |
| `query` | body | string | yes | The DSL query |

Names follow display-safety rules: blank names, control characters, bidirectional controls, zero-width characters and joiners, BOM, and soft hyphens are rejected (excluding ZWJ emoji sequences). Combining accents, standalone emoji, skin-tone modifiers, flags, and variation selectors are allowed.

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" -H "Content-Type: application/json" \
  --data-binary @- "$TRAWL_URL/api/v1/saved" <<'EOF'
{
  "name": "errors-by-service",
  "query": "_severity>=error | stats count() by service"
}
EOF
```

**Response**

```json
{ "id": 7, "name": "errors-by-service", "query": "_severity>=error | stats count() by service", "created_at": "2026-09-01T09:00:00+00:00", "updated_at": "2026-09-01T09:00:00+00:00" }
```

**Errors**

| Status | Code | When |
| --- | --- | --- |
| 400 | `parse_error` | The DSL does not parse |
| 400 | `validation_error` | Semantic check failed |
| 400 | `invalid_name` | `name` is blank or contains control or unsafe invisible formatting characters |
| 409 | `duplicate_name` | The key already has a saved query with that name |

### Update a saved query

`PUT /api/v1/saved/{id}` · Permission: `saved_query`

Replaces a saved query's DSL text and optionally its name. If the saved query has a windowed schedule, `trawld` rejects query text that includes its own `last=`, `earliest=`, or `latest=` clause.

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| `id` | path | integer | yes | Saved query ID |
| `query` | body | string | yes | Replacement DSL query |
| `name` | body | string | no | Replacement name |

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" -X PUT -H "Content-Type: application/json" \
  --data-binary @- "$TRAWL_URL/api/v1/saved/7" <<'EOF'
{
  "query": "_severity>=error | stats count() by host"
}
EOF
```

**Response**

Returns the updated saved query using the same schema as [create a saved query](#create-a-saved-query).

**Errors**

| Status | Code | When |
| --- | --- | --- |
| 400 | `parse_error` | The DSL does not parse |
| 400 | `validation_error` | Semantic check failed |
| 400 | `invalid_name` | `name` is blank or contains control or unsafe invisible formatting characters |
| 400 | `bad_request` | Query text conflicts with the active schedule window |
| 404 | `not_found` | No saved query with `id` belongs to the key |
| 409 | `duplicate_name` | Replacement name is already in use by this key |

### Delete a saved query

`DELETE /api/v1/saved/{id}` · Permission: `saved_query`

Deletes the saved query along with its schedule, report runs, and stored result files.

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| `id` | path | integer | yes | Saved query ID |

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" -X DELETE "$TRAWL_URL/api/v1/saved/7"
```

**Response**

```json
{ "deleted": true }
```

**Errors**

| Status | Code | When |
| --- | --- | --- |
| 404 | `not_found` | No saved query with `id` belongs to the key |

## Schedules

A schedule executes a saved query on a fixed interval without calendar syntax. Durations use an integer followed by `s`, `m`, `h`, `d`, or `w`, up to a maximum of 10 years.

### Set a schedule

`PUT /api/v1/saved/{id}/schedule` · Permission: `saved_query`

Creates or updates a saved query's schedule. When updating an existing schedule, `next_fire_at` resets to now only if `interval` or `window` changed. Editing `max_runs` or `enabled` preserves the planned next fire, and edits never reset `covered_through`.

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| `id` | path | integer | yes | Saved query ID |
| `interval` | body | string | yes | Run period (minimum `60s`) |
| `window` | body | string | no | `"since_last"` to tile from the previous window end, or a fixed trailing duration (minimum `60s`). Omit for query mode, which runs the saved DSL verbatim. |
| `lag` | body | string | no | Late-arrival delay shifting both window bounds backward. Default `"0s"`. Requires `window`. |
| `max_runs` | body | integer | no | Lifetime cap on claimed scheduled and manual runs (maximum `9223372036854775807`). Omit for unlimited, or set `0` to start exhausted. Retention never restores spent runs. Only deleting and recreating the schedule resets the count. |
| `enabled` | body | boolean | no | Default `true` on both create and update |

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" -X PUT -H "Content-Type: application/json" \
  --data-binary @- "$TRAWL_URL/api/v1/saved/7/schedule" <<'EOF'
{
  "interval": "1h",
  "window": "since_last",
  "lag": "5m"
}
EOF
```

**Response**

```json
{
  "id": 3, "saved_query_id": 7, "interval": "1h", "interval_secs": 3600, "enabled": true,
  "window": "since_last", "lag": "5m", "lag_secs": 300,
  "covered_through": "2026-09-11T07:55:00.000000Z", "next_fire_at": "2026-09-11T09:00:00.000000Z",
  "total_runs": 2, "exhausted": false,
  "last_run": { "id": 42, "query": "earliest=\"2026-09-11T06:55:00.000000Z\" latest=\"2026-09-11T07:55:00.000000Z\" _severity>=error | stats count() by service", "status": "success", "started_at": "2026-09-11T08:00:00+00:00", "finished_at": "2026-09-11T08:00:01+00:00", "duration_ms": 900, "row_count": 4, "result_path": "scheduled/errors-by-service/run_42.parquet", "window_start": "2026-09-11T06:55:00.000000Z", "window_end": "2026-09-11T07:55:00.000000Z", "window_truncated": false, "window_kind": "since_last" },
  "created_at": "2026-09-01T09:00:00+00:00", "updated_at": "2026-09-11T08:00:00+00:00"
}
```

| Field | Type | Description |
| --- | --- | --- |
| `interval` | string | Normalized to the largest dividing unit, for example `"90m"` for 5,400 seconds |
| `max_runs` | integer | Omitted when unlimited |
| `total_runs` | integer | Lifetime scheduled and manual runs claimed by this schedule, including runs deleted by retention |
| `exhausted` | boolean | `true` when `total_runs` has reached `max_runs`. Blocks both scheduled and manual runs until `max_runs` is raised. |
| `window` | string | `"since_last"` or normalized duration. Omitted in query mode. |
| `lag`, `lag_secs` | string, integer | Present whenever `window` is set (`"0s"` and `0` when no lag is configured) |
| `covered_through` | string | `since_last` watermark marking where the next window starts, seeded at `next_fire_at - interval - lag` before the first run. Omitted for fixed windows and query mode. |
| `next_fire_at` | string | Planned next execution timestamp (always present) |
| `last_run` | object | Most recent run using the [report run](#report-runs) summary shape. Omitted before the first run. |

**Errors**

| Status | Code | When |
| --- | --- | --- |
| 400 | `bad_request` | Unparseable `interval`: `invalid interval: invalid interval format: "5x"` |
| 400 | `bad_request` | Short `interval`: `invalid interval: schedule interval 30s is below minimum of 60s` |
| 400 | `bad_request` | Unparseable `window`: `invalid window: invalid interval format: "5x"; window takes "since_last" or a duration: a number and one of s, m, h, d, w` |
| 400 | `bad_request` | Unparseable `lag`: `invalid lag: invalid interval format: "5x"; lag takes a duration: a number and one of s, m, h, d, w` |
| 400 | `bad_request` | `max_runs` above `9223372036854775807`: `invalid max_runs: at most 9223372036854775807` |
| 400 | `bad_request` | Duration above 10 years: `duration 315360001s exceeds the maximum of 315360000 seconds (10 years)` |
| 400 | `bad_request` | `lag` without `window`: ``lag 300s needs a report window: without `window` the saved query owns its own time clause and trawl shifts no bounds. Set window to "since_last" or a duration, or drop lag`` |
| 400 | `bad_request` | Saved query includes a time clause: `schedule window "since_last" conflicts with the saved query's last= time clause; remove one side` |
| 400 | `bad_request` | Saved query reads stored runs: `schedule window "since_last" conflicts with the saved query's "from saved" source; stored report rows cannot receive a _time window` |
| 400 | `bad_request` | Window attached to unparseable query text: `schedule window "2h" cannot be attached to a query that does not parse: ...` |
| 404 | `not_found` | No saved query with `id` belongs to the key |

### Schedule

`GET /api/v1/saved/{id}/schedule` · Permission: `saved_query`

Returns a saved query's schedule and run counters.

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| `id` | path | integer | yes | Saved query ID |

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" "$TRAWL_URL/api/v1/saved/7/schedule"
```

**Response**

Returns the same schema as [set a schedule](#set-a-schedule).

**Errors**

| Status | Code | When |
| --- | --- | --- |
| 404 | `not_found` | The saved query has no schedule or belongs to another key |

### Delete a schedule

`DELETE /api/v1/saved/{id}/schedule` · Permission: `saved_query`

Deletes the schedule, all of its report runs, and their result files while keeping the saved query intact.

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| `id` | path | integer | yes | Saved query ID |

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" -X DELETE "$TRAWL_URL/api/v1/saved/7/schedule"
```

**Response**

```json
{ "deleted": true }
```

**Errors**

| Status | Code | When |
| --- | --- | --- |
| 404 | `not_found` | The saved query has no schedule or belongs to another key |

### Run a saved query now

`POST /api/v1/saved/{id}/run` · Permission: `query` and `saved_query`

Triggers the schedule's next window immediately, including for disabled schedules. `trawld` checks both `query` and `saved_query` before parsing the path or looking up the saved query. Once the claim succeeds at server clock `t`, `trawld` computes the run window as follows:

- `since_last` covers `[covered_through, t - lag)` (subject to `max_catchup_intervals` and `window_truncated`), or one interval ending at `t - lag` if no `covered_through` exists.
- Fixed window covers its configured duration ending at `t - lag`.
- Query mode executes the saved DSL text verbatim.

The run consumes one unit of `max_runs` even if it fails, times out, or is interrupted, and records `origin: "manual"`. On success, `trawld` advances `covered_through` (for `since_last`) and moves an overdue `next_fire_at` to the next interval after `t` (leaving a future `next_fire_at` unchanged). Failures, timeouts, and interruptions advance neither timestamp. The endpoint returns immediately with `status: "running"` while execution finishes in the background.

#### Manual-run limits

Before claiming a run, `trawld` acquires a non-blocking manual-run lease under two fixed limits:

- At most 1 concurrent manual run per API key.
- At most `max(1, max_concurrent_queries / 4)` concurrent manual runs across the installation (rounded down).

These leases are separate from [scheduled run concurrency](/reference/configuration/#scheduler), though both share the query executor pool. A run retains its lease until window resolution, query preparation, execution, and result writing all finish (including background work after a timeout). When either limit is reached (including a duplicate trigger on a saved query with an active manual run), `trawld` rejects the request before claiming anything, leaving `max_runs`, `next_fire_at`, and `covered_through` untouched:

```json
{
  "error": {
    "code": "manual_run_busy",
    "message": "a manual run is already running; retry after the Retry-After interval"
  }
}
```

`Retry-After` gives the advisory seconds until the blocking run is expected to finish (at least `1`, estimated as `5 s + [server] timeout_secs` from lease acquisition). `trawl-client` does not retry `429 manual_run_busy` automatically, and `http_failure` logs `error_class=manual_run_busy` with `cause_kind=none`.

The pre-commit claim phase (including database locks and window resolution) has a 5-second timeout. If that timer expires before `COMMIT` begins, `trawld` returns `503 service_unavailable` without claiming a run (any still-running window resolution retains the lease until it exits, causing concurrent retries to see `429`). Once `COMMIT` starts, `trawld` waits for PostgreSQL to respond.

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| `id` | path | integer | yes | Saved query ID |

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" -X POST "$TRAWL_URL/api/v1/saved/7/run"
```

**Response**

```json
{ "id": 43, "query": "earliest=\"2026-09-11T07:55:00.000000Z\" latest=\"2026-09-11T08:25:00.000000Z\" _severity>=error | stats count() by service", "status": "running", "started_at": "2026-09-11T08:30:00+00:00", "window_start": "2026-09-11T07:55:00.000000Z", "window_end": "2026-09-11T08:25:00.000000Z", "window_truncated": false, "window_kind": "since_last", "origin": "manual" }
```

The response uses the [report run](#report-runs) summary shape, with `started_at` set to `t`. Query-mode runs omit all `window_*` fields.

**Errors**

| Status | Code | When |
| --- | --- | --- |
| 400 | `bad_request` | The saved query has no schedule |
| 403 | `forbidden` | The key lacks `query` or `saved_query` |
| 404 | `not_found` | No saved query with `id` belongs to the key |
| 409 | `bad_request` | A scheduled run of this saved query is already in progress, the budget is exhausted (`max runs reached for this net`), or a `since_last` window would be empty (`nothing new to read: coverage already reaches 2026-09-11T08:25:00.000000Z, and a run now would end at 2026-09-11T08:24:10.000000Z`). Nothing is recorded. |
| 429 | `manual_run_busy` | The key or installation is at its manual-run limit. Sent with `Retry-After`. Nothing is recorded. |
| 503 | `corpus_recovering` | Corpus is unsettled. No run is claimed and schedule state does not change. See [Corpus recovering](/reference/api/#corpus-recovering). |
| 503 | `service_unavailable` | The 5-second claim deadline expired before `COMMIT`. Nothing is recorded. |

## Report runs

Every report run summary includes these fields:

| Field | Type | Description |
| --- | --- | --- |
| `id` | integer | Run ID |
| `query` | string | Executed DSL text (windowed runs prepend `earliest="<start>" latest="<end>" `) |
| `status` | string | `running`, `success`, `error`, or `timeout` |
| `started_at`, `finished_at` | string | Timestamps (`finished_at` is omitted while running) |
| `duration_ms`, `row_count` | integer | Execution metrics (omitted while running) |
| `error_message` | string | Present when `status` is `error` |
| `result_path` | string | Parquet file path relative to the data directory (including zero-row runs). Omitted when stored as a compressed JSON blob (no columns, a `mixed` column, an integer column mixing negative and unsigned-64-bit values, or a failed Parquet write). |
| `window_start`, `window_end` | string | Half-open interval `[start, end)` covered by the run |
| `window_truncated` | boolean | `true` if a `since_last` gap exceeded `[scheduler] max_catchup_intervals` and clamped `window_start` forward |
| `window_kind` | string | `since_last` or `fixed` |
| `origin` | string | `scheduled` for scheduler-triggered runs, or `manual` for runs started via `POST /api/v1/saved/{id}/run` |

All four `window_*` fields are omitted together on runs of query-mode schedules.

### Runs of a saved query

`GET /api/v1/saved/{id}/runs` · Permission: `saved_query`

Lists kept runs for one saved query, ordered most recent first.

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| `id` | path | integer | yes | Saved query ID |
| `limit` | query | integer | no | Default `20` |
| `offset` | query | integer | no | Default `0` |

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" "$TRAWL_URL/api/v1/saved/7/runs?limit=10"
```

**Response**

```json
{ "runs": [{ "id": 42, "query": "...", "status": "success", "started_at": "2026-09-11T08:00:00+00:00", "finished_at": "2026-09-11T08:00:01+00:00", "duration_ms": 900, "row_count": 4, "result_path": "scheduled/errors-by-service/run_42.parquet" }], "total": 2 }
```

`total` counts retained runs for this saved query and can be smaller than the schedule's lifetime `total_runs` once retention prunes older runs.

### Report run

`GET /api/v1/saved/{id}/runs/{run_id}` · Permission: `query` and `saved_query`

Returns one report run with its stored result rows. `trawld` checks both permissions before reading path parameters or loading result files, so a key with only `saved_query` receives `403 forbidden`. `trawld` reads the Parquet file when `result_path` is present and the stored JSON blob otherwise.

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| `id` | path | integer | yes | Saved query ID |
| `run_id` | path | integer | yes | Run ID |

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" "$TRAWL_URL/api/v1/saved/7/runs/42"
```

**Response**

```json
{
  "id": 42, "query": "...", "status": "success", "started_at": "2026-09-11T08:00:00+00:00", "finished_at": "2026-09-11T08:00:01+00:00", "duration_ms": 900, "row_count": 1, "result_path": "scheduled/errors-by-service/run_42.parquet",
  "result": { "columns": [{ "name": "service", "type": "string" }, { "name": "count", "type": "integer" }], "rows": [["nginx", "3"]] }
}
```

`result` uses [result column](/reference/api/#result-columns) encoding and is omitted for `running` or `error` runs.

A run whose window matched no events still returns typed columns with an empty `rows` array:

```json
{
  "id": 43, "query": "...", "status": "success", "started_at": "2026-09-11T09:00:00+00:00", "finished_at": "2026-09-11T09:00:01+00:00", "duration_ms": 850, "row_count": 0, "result_path": "scheduled/errors-by-service/run_43.parquet",
  "result": { "columns": [{ "name": "service", "type": "string" }, { "name": "count", "type": "integer" }], "rows": [] }
}
```

Stored Parquet files preserve column types: `integer` columns write as `BIGINT` (or `UBIGINT` when values exceed signed 64-bit max), and `timestamp` columns write as UTC `TIMESTAMP`.

**Errors**

| Status | Code | When |
| --- | --- | --- |
| 403 | `forbidden` | The key lacks `query` or `saved_query` |
| 404 | `not_found` | Run does not exist, belongs to another key, or belongs to a different saved query |

### All runs

`GET /api/v1/runs` · Permission: `saved_query`

Lists the calling key's kept runs across all saved queries, sorting the full authorized set before pagination.

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| `limit` | query | integer | no | Default `20` |
| `offset` | query | integer | no | Default `0` |
| `sort` | query | string | no | `net`, `status`, `started`, `duration`, or `rows` (case-sensitive). Default `started`. |
| `dir` | query | string | no | `asc` or `desc` (case-sensitive). Default `desc`. |

| Sort key | Primary comparison | Tie-breakers |
| --- | --- | --- |
| `net` | PostgreSQL lowercase saved-query name (`C` collation) | Start time descending, then run ID descending |
| `status` | Canonical status string (`C` collation) | Start time descending, then run ID descending |
| `started` | Start timestamp | Run ID in the requested direction |
| `duration` | Numeric duration (nulls last in both directions) | Start time descending, then run ID descending |
| `rows` | Numeric row count (nulls last in both directions) | Start time descending, then run ID descending |

These sort parameters apply only to `/api/v1/runs`. Runs for a single saved query under `/api/v1/saved/{id}/runs` are always ordered most recent first. Separate page requests do not snapshot the dataset against concurrent runs.

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" "$TRAWL_URL/api/v1/runs"
```

**Response**

```json
{ "runs": [{ "net_id": 7, "net_name": "errors-by-service", "id": 42, "query": "...", "status": "success", "started_at": "2026-09-11T08:00:00+00:00" }], "total": 2 }
```

| Field | Type | Description |
| --- | --- | --- |
| `runs[].net_id`, `runs[].net_name` | integer, string | Owning saved query ID and name (remaining fields match the run summary) |
| `total` | integer | Total kept runs across the key's saved queries |

**Errors**

| Status | Code | When |
| --- | --- | --- |
| 400 | `bad_request` | Invalid `sort` (`invalid runs sort key`), invalid `dir` (`invalid runs sort direction`), duplicate parameters, or malformed `limit` or `offset` (`invalid runs parameters`, without echoing submitted values) |
| 403 | `forbidden` | The key lacks `saved_query` (checked before parameter parsing) |

### Run statistics

`GET /api/v1/runs/stats` · Permission: `saved_query`

Aggregates counts and average duration across the calling key's kept runs. Because retention deletes old runs, `total_runs` reflects retained runs rather than lifetime claimed schedule runs.

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" "$TRAWL_URL/api/v1/runs/stats"
```

**Response**

```json
{ "total_runs": 12, "success_count": 11, "error_count": 1, "timeout_count": 0, "avg_duration_ms": 850 }
```

`avg_duration_ms` is omitted if no run has completed yet.
