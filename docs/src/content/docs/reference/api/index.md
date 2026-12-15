---
title: HTTP API overview
description: Authentication, permissions, error codes, result encoding, rate limits, and shared conventions for the trawld HTTP API.
---

`trawld` serves a JSON API over HTTPS under `/api/v1`. Request bodies use JSON with `Content-Type: application/json`, and responses return JSON unless an endpoint specifies otherwise. The Prometheus scrape endpoint, `/metrics`, is served outside `/api/v1`.

Examples across the API reference use `TRAWL_URL` for the HTTPS base URL and `TRAWL_CURL_CONFIG` for an owner-only curl config file containing the `Authorization` header. See [Keep a key in a curl config file](/operate/access/#keep-a-key-in-a-curl-config-file).

## Endpoint groups

| Group | Base paths | Covers |
| --- | --- | --- |
| [Query, stream, and ingest](/reference/api/query-ingest/) | `/api/v1/query`, `/validate`, `/export`, `/stream`, `/ingest`, `/queries`, `/history` | Run and validate DSL queries, export files, stream live events, ingest logs, preview ingest parsing, manage active queries, and inspect query history |
| [Captured results and correlation](/reference/api/captures/) | `/api/v1/results`, `/api/v1/results/context`, `/sightings`, `/compare` | Capture bounded query results, page rows and large cells, and run context, sightings, and window-comparison reads |
| [Investigations](/reference/api/investigations/) | `/api/v1/investigations` | Create and update shared investigations, attach captures, keep evidence, and record findings and notes |
| [Agent skills](/reference/api/operations/#agent-skills) | `/api/v1/skills`, `/api/v1/skills/{name}`, `/api/v1/skill-publications` | Read manifests and files, publish guidance and manage [custom skills](/reference/api/operations/#publish-custom-skills) |
| [Schema, catalog, and repin](/reference/api/schema/) | `/api/v1/schema/*` | Inspect schema columns, per-service stats, field pins, conflicts, field values, degraded-pin acknowledgements, repin jobs, and pin reclamation |
| [Saved queries, schedules, and runs](/reference/api/reports/) | `/api/v1/saved/*`, `/api/v1/runs/*` | Manage saved queries, configure report schedules, trigger manual runs, and read report run results and statistics |
| [Health, server info, and metrics](/reference/api/operations/) | `/api/v1/health`, `/stats`, `/dashboard`, `/whoami`, `/capabilities`, `/metrics` | Check server health, query pool stats, dashboard snapshots and streams, caller identity, server capabilities, and Prometheus metrics |

## Authentication

Every route under `/api/v1` except `/api/v1/health` requires a bearer token:

```text
Authorization: Bearer flt_...
```

Create keys and roles with `fleet-admin`. See [access administration](/operate/access/).

| Status | Code | When |
| --- | --- | --- |
| 401 | `auth_error` | The header is missing or malformed, or the key is invalid, expired, or revoked. The response does not identify which. |
| 403 | `forbidden` | The key is valid but has no permission `trawld` recognizes. The message is `no trawl grant for this key`. |
| 403 | `forbidden` | The key is valid but lacks the permission required by the route. The message is `insufficient permissions`. |
| 503 | `service_unavailable` | The Fleet keystore did not respond. The message is `auth backend unavailable`. |

### Roles and permissions

A role is a named set of permission strings in the Fleet keystore. A key can have multiple roles, and its effective permissions are their union. `trawld` checks permission strings directly rather than role names, and ignores unrecognized permission strings.

These permissions belong to the `trawl` namespace:

| Permission | Allows |
| --- | --- |
| `query` | Run queries, capture results and read the key's own [captured results](/reference/api/captures/), list running queries, read or clear the key's query history and read local guidance and active custom skills |
| `schema_read` | Read the schema, field catalog, conflict samples, and repin status |
| `validate` | Validate DSL without running it |
| `saved_query` | Create, read, update, and delete saved queries and schedules, and list report runs and statistics. Together with `query`, [run a saved query now](/reference/api/reports/#run-a-saved-query-now) and [read a run's result rows](/reference/api/reports/#report-run). |
| `export` | Export query results |
| `stream` | Subscribe to live event streams |
| `query_cancel` | Cancel the key's own running queries |
| `server_manage` | Read server stats and the dashboard, [preview ingest](/reference/api/query-ingest/#preview-ingest), cancel any query, and see the text of system-owned retained work |
| `ingest` | Submit events to `/api/v1/ingest` |
| `schema_write` | Repin a field, read a repin job the key requested by its ID, reclaim dead pins, and acknowledge degraded pins |
| `investigation_read` | Together with `query`, list and read every investigation in the installation, including steps, findings, and kept evidence |
| `investigation_write` | Together with `query` and `investigation_read`, create investigations, attach searches and correlation reads, keep rows, record findings and notes, and close or reopen any investigation |
| `skill_write` | Inspect, preview, publish and reset [local skill guidance](/reference/api/operations/#publish-local-guidance) and manage [custom skills](/reference/api/operations/#publish-custom-skills) independently of query or administration access |

`schema_read` exposes sample event values in conflict evidence: up to 5 values per conflict row, each truncated to 256 bytes.

## Conventions

### Shared errors

Every authenticated route can return these errors in addition to its route-specific errors:

- `401 auth_error` when authentication fails.
- `403 forbidden` when the key lacks the required permission.
- `413 request_too_large` when the request body exceeds the route's body limit.
- `429 rate_limited` when the key's rate bucket is empty.
- `503 request_limit_reached` when `trawld` or `trawl-web` is at its concurrent request limit.
- `503 service_unavailable` when the app-state store or Fleet keystore is unavailable.

Individual endpoint pages document only errors specific to each route.

### Error envelope

Every error produced by `trawld` uses this JSON structure:

```json
{
  "error": {
    "code": "parse_error",
    "message": "expected a pipe stage",
    "details": [
      { "message": "expected a pipe stage", "span": { "start": 12, "end": 15 }, "label": "pipeline", "hint": "did you mean 'stats'?" }
    ]
  }
}
```

| Field | Type | Description |
| --- | --- | --- |
| `code` | string | One of the error codes in the table below |
| `message` | string | Human-readable summary |
| `details` | array | Present for `parse_error` and `validation_error`. Each entry includes `message` and optional `span`, `label`, and `hint`. |
| `conflict` | object | Present only for `sequence_conflict`, containing `expected` (the request's `expected_seq`) and `current` (the investigation's current `seq`). See [Investigations](/reference/api/investigations/). |

For `details`, a `span` contains byte offsets into the query text. Every `parse_error` entry includes a `span`. A `validation_error` entry has no `span`, and runtime validation errors (such as a `timechart` over a non-timestamp column) include no `details` entries.

| Code | Status | Meaning |
| --- | --- | --- |
| `parse_error` | 400 | The DSL does not parse |
| `validation_error` | 400 | The DSL parses but fails semantic checks, such as an unknown function, wrong argument count, invalid literal, or a pipeline over the expression budget or stage cap |
| `result_too_large` | 400 | The result exceeded `max_result_rows`, an aggregation after a Rust stage such as `extract kv` hit a cap (see [Stream live events](/reference/api/query-ingest/#stream-live-events)), or a whole result exceeded [capture caps](/reference/api/captures/). The message identifies the cap and limit. |
| `bad_request` | 400 | Malformed input. Also used on a 409 response that has no dedicated code. |
| `invalid_name` | 400 | A saved query `name` is blank or contains control or unsafe invisible formatting characters |
| `capture_source_too_large` | 400 | A capture window or `from saved` run selects more stored data than `[capture] source_max_bytes`. Nothing was scanned. Narrow the window or pin services with `service=a` or `service=a,b`. See [Captured results](/reference/api/captures/). |
| `focus_incomplete` | 400 | A [context read](/reference/api/captures/#read-the-rows-around-a-captured-row) focus row has no usable `_time` or no text value for a scope key. The read is never widened. |
| `focus_ambiguous` | 400 | A context read focus capture contains duplicate columns matching a required name |
| `windows_overlap` | 400 | A [compare](/reference/api/captures/#compare-two-windows) request specifies overlapping windows. The message lists both windows. |
| `correlation_invalid` | 400 | A [correlation read](/reference/api/captures/) input cannot build a valid query, such as a compare filter containing a pipe stage. The message identifies the input. |
| `ingest_error` | 400, 413 | An unreadable ingest body. Returns 413 when a gzip body decodes past `[ingest] max_body_bytes`. |
| `ingest_batch_too_large` | 413 | An ingest request exceeds the maximum events or bytes an external producer may place in the hot buffer |
| `request_too_large` | 413 | Request body exceeds `[server] max_request_body_bytes` or `[ingest] max_body_bytes`. Through `trawl-web`, also returned before contacting `trawld` when a body exceeds the 128 MiB proxy budget or the 16 KiB `/api/auth/*` sign-in limit. |
| `preview_too_large` | 413 | An ingest preview sample contains more than 500 events |
| `unsupported_encoding` | 415 | An ingest preview body includes a `Content-Encoding` other than `identity` |
| `auth_error` | 401 | Authentication failed |
| `forbidden` | 403 | The key lacks a required permission |
| `not_found` | 404 | The resource does not exist or belongs to another key. The response does not distinguish between the two. |
| `duplicate_name` | 409 | The key already has a saved query with that name |
| `result_unavailable` | 409 | A captured result record exists, but its file is missing. See [Captured results](/reference/api/captures/). |
| `skill_conflict` | 409 | The publication revision or preview changed. Re-read the skill and preview again. |
| `sequence_conflict` | 409 | An investigation update sent an `expected_seq` that no longer matches the investigation's `seq`. The `conflict` object includes `expected` and `current`. See [Investigations](/reference/api/investigations/). |
| `investigation_exists` | 409 | A create request specified an investigation ID that already exists with a different creator or fields |
| `investigation_closed` | 409 | The investigation is closed and rejects writes until reopened |
| `evidence_budget_exceeded` | 409 | Keeping a result would exceed an investigation or installation evidence budget. Not a 429 because evidence frees only on expiry or deletion. See [Attach a capture to an investigation](/reference/api/investigations/#attach-a-capture-to-an-investigation). |
| `result_gone` | 410 | A captured result expired, was pruned after a quota reduction, reached the end of investigation retention, or belonged to a deleted investigation. The message states which. See [Captured results](/reference/api/captures/). |
| `rate_limited` | 429 | The key's per-minute bucket is empty. Includes `Retry-After`. |
| `too_many_streams` | 429 | `max_sse_connections` (or the 8-stream dashboard cap) is reached |
| `capture_busy` | 429 | The key's capture queue is full, the installation is at its capture concurrency limit, or the deadline expired during admission (including database waits for attached captures, keeps, or findings). Includes `Retry-After`. See [Captured results](/reference/api/captures/). |
| `capture_quota_exceeded` | 429 | The key or installation capture quota has no space for another result. Includes `Retry-After`. See [Captured results](/reference/api/captures/). |
| `manual_run_busy` | 429 | The key already has a manual run in progress, or the installation is at its manual run limit. Nothing was claimed. Includes `Retry-After`. See [Run a saved query now](/reference/api/reports/#run-a-saved-query-now). |
| `execution_error` | 500 | DuckDB failed for a reason other than resource budgets, or the query was canceled. Details are logged and never returned. |
| `execution_error` | 400 | A result cell contains an integer outside the signed and unsigned 64-bit range. The message identifies the column. See [Result columns](#result-columns). |
| `result_corrupt` | 500 | A captured result file does not match its recorded digest. See [Captured results](/reference/api/captures/). |
| `internal_error` | 500 | Unexpected internal failure |
| `timeout` | 504 | The query started but did not finish within `timeout_secs`. Through `trawl-web`, also returned when `trawld` does not send response headers within `timeout_secs` plus 10 s (open streams and in-flight bodies are never cut). |
| `timeout` | 408 | `trawl-web` only: the request body did not finish arriving within 30 s, so the request was not forwarded to `trawld` |
| `service_unavailable` | 503 | A dependency is unavailable, the server is at capacity, or this node cannot serve the route |
| `hot_buffer_full` | 503 | The hot buffer has no space for an ingest request. Includes `Retry-After`. |
| `request_limit_reached` | 503 | `trawld` hit `[server] max_concurrent_requests`, the probe allowance (3) for health and `/metrics`, or the control allowance (4) for query list and cancel. Through `trawl-web`, also returned at the proxy's 64-request limit or 128 MiB buffered-body budget. No `Retry-After`. Retry with backoff. See [the request limit](/reference/configuration/#the-request-limit). |
| `corpus_recovering` | 503 | The server cannot yet guarantee exact-once reads over stored data. No `Retry-After`. See [Corpus recovering](#corpus-recovering). |
| `query_resource_exhausted` | 503 | The query exceeded DuckDB memory or spill budgets, exceeded regex memory bounds, or waited past its deadline for a query preparation slot. No `Retry-After`. See [Query resource exhausted](#query-resource-exhausted). |

`trawld` checks authentication and route permissions before reading the request body. If either check fails, `trawld` immediately returns 401 or 403 and closes the connection without draining the body. A client still uploading a large body may see a connection reset instead of the error response.

Once authorized, `trawld` reads the body under its size limit, returning 413 `request_too_large` if exceeded. An unreadable JSON body, a missing `Content-Type: application/json` header, or JSON that does not match the request schema returns 400 `bad_request`. No route returns framework-generated 415 or 422 responses.

Every response includes an `X-Request-Id` header containing a ULID. Include this ID when reporting issues. Both `trawl` and `trawl-client` append `(request <id>)` to error messages received from the server.

#### Corpus recovering

Reads return 503 `corpus_recovering` while the corpus is unsettled: after a restart until compaction covers pre-restart WAL files, or while a daily rollup marker remains unfinished. This applies to [queries](/reference/api/query-ingest/#run-a-query), corpus [captures](/reference/api/captures/#capture-a-result), [exports](/reference/api/query-ingest/#export-query-results), uncached [field values](/reference/api/schema/#field-values), [manual runs](/reference/api/reports/#run-a-saved-query-now), and [repins](/reference/api/schema/#repin-a-field).

The error message is fixed for each reason and exposes no counts, paths, or marker names:

| Reason | Message |
| --- | --- |
| `restart_backlog` | `Search is unavailable while the server finishes loading data from before its restart.` |
| `rollup_pending` | `Search is unavailable while the server finishes an interrupted storage rollup.` |

When both conditions apply, `rollup_pending` takes precedence. The error envelope has no reason field. Instead, the reason appears as `cause_kind` on the [`http_failure` event](/operate/health/#trace-a-server-failure) and in `checks.corpus` on [server health](/reference/api/operations/#server-health). Live tail, `| from saved` queries, `/api/v1/schema`, `/api/v1/schema/services`, health, metrics, and cached field-value lookups continue normally. See [reads while the corpus is unsettled](/architecture/data-flow/#reads-while-the-corpus-is-unsettled).

#### Query resource exhausted

Queries, exports, and field-value samples return 503 `query_resource_exhausted` when execution exceeds `[server] query_spill_max_bytes` or `[server] query_memory_limit`. Because DuckDB reports both limits with one error type, the response uses a fixed message with no path, byte count, or `Retry-After` header:

```json
{
  "error": {
    "code": "query_resource_exhausted",
    "message": "query could not complete with the available query resources; narrow the time range or simplify the query"
  }
}
```

The status is 503 because all queries share the server's memory and spill budgets. A query that fails beside heavy concurrent work can succeed on an idle server, and smaller queries continue to succeed. Narrow the time range, add a filter, or simplify a wide `stats ... by` before retrying.

The `http_failure` event logs `error_class=service_unavailable` and `cause_kind=duckdb_resource_exhausted`. If a query timed out before DuckDB raised the resource error, the response remains 504 `timeout`. This rule covers planning, execution, row fetch, and export. See [query scratch and budgets](/reference/configuration/#query-scratch-and-budgets) and [diagnose a 503 or 504 from a query](/operate/health/#diagnose-a-503-or-504-from-a-query).

Queries, exports, and live streams also return the same 503 body when regex work exceeds `trawld`'s fixed regex memory bounds. In that case, `http_failure` logs one of two `cause_kind` values:

| `cause_kind` | Meaning |
| --- | --- |
| `regex_budget_exhausted` | The query exceeds what a single query can allocate: over 32 MiB of compiled regex state, or over 512 MiB combined across compiled patterns and batch RE2 thread allowances. The query cannot run as written. |
| `regex_reservation_exhausted` | The query fits on its own, but concurrent queries and live streams currently occupy the server's shared 1.25 GiB regex reservation. Retry when concurrent load drops. |

Every regex match, `extract`, and severity-parsing regex reserves fixed per-thread RE2 memory against the per-query and server-wide bounds. `glob`, `like`, and `ilike` do not use RE2, and `/api/v1/validate` compiles patterns outside the reservation (using at most 4 MiB transiently) so validation never fails with regex resource errors. See [query execution](/architecture/query-execution/) and [the memory arithmetic](/reference/configuration/#the-memory-arithmetic) for exact per-operator regex budgets.

Any endpoint that parses query text (`/query`, `/export`, `/validate`, live stream setup, saved-query create and update, and captures) also returns 503 `query_resource_exhausted` when no query preparation slot opens before its deadline. The response has no `Retry-After` header and uses the message `trawld is at its query preparation allowance; the query was not started; retry later with backoff`. The `http_failure` event logs:

| `cause_kind` | Meaning |
| --- | --- |
| `preparation_allowance_exhausted` | Every preparation slot remained busy until the deadline, so parsing never started. The fixed allowance is half the CPU cores, clamped between 2 and `max_concurrent_queries`. Retry with backoff. See [preparation off the reactor](/architecture/query-execution/#preparation-off-the-reactor). |

### Rate limiting

`trawld` maintains one continuously refilling token bucket per API key and route class. Each bucket has a capacity of one minute of requests, allowing bursts up to the per-minute limit before returning 429.

| Route class | Config key | Default | Applies to |
| --- | --- | --- | --- |
| Interactive | `[server.rate_limit] default_rpm` | `100` | Every authenticated route except `/api/v1/ingest` |
| Ingest | `[server.rate_limit] ingest_rpm` | `1000` | `/api/v1/ingest`, for keys with the `ingest` permission |

A key without `ingest` draws from its interactive bucket if it posts to `/api/v1/ingest`. Setting a limit to `0` disables rate limiting for that class. If any role on the key defines `rate_rpm`, the largest value overrides both class defaults.

Rate-limited responses return 429 `rate_limited` with a `Retry-After` header giving the whole seconds until the next token is available (rounded up, minimum `1`). `trawld` does not emit `X-RateLimit-*` headers. Four other error responses also include `Retry-After`: 503 `hot_buffer_full` on [ingest](/reference/api/query-ingest/#ingest-events), 429 `capture_busy` and `capture_quota_exceeded` on [captures](/reference/api/captures/), and 429 `manual_run_busy` on [manual runs](/reference/api/reports/#run-a-saved-query-now). `/api/v1/health` and `/metrics` are not rate limited.

### Pagination

Endpoints paginate according to their data source:

- Queries accept `limit` and `offset` in the request body and return `pagination` with `limit`, `offset`, `returned` (rows in this page), and `total` (rows produced before slicing the page).
- History and report run listings accept `limit` and `offset` as query parameters and return `total`.
- Catalog listings accept `limit` and return a `truncated` boolean.
- Field detail pages per-service rows using an opaque `services_cursor` token.

### Result columns

Query responses, report run results, and stream `data` and `snapshot` frames all represent tabular data as `columns` and `rows`. Each column object has a `name` and a required `type`:

```json
{ "name": "codes", "type": "list", "items": { "type": "integer" } }
```

`type` belongs to a closed set: `boolean`, `integer`, `float`, `string`, `timestamp`, `date`, `time`, `list`, and `mixed`. A `list` column also includes `items` describing its element type using the same object shape. Clients must reject unknown column types. Column types come from query execution rather than the catalog, so zero-row results remain typed.

Each cell is encoded according to its column type, and any null cell is JSON `null`:

| `type` | Cell encoding |
| --- | --- |
| `boolean` | `true` or `false` |
| `integer` | Decimal string, for example `"9007199254740993"` |
| `float` | JSON number, or `"NaN"`, `"Infinity"`, or `"-Infinity"` |
| `string` | JSON string |
| `timestamp` | RFC 3339 with six fractional digits and an explicit offset, for example `"2026-10-22T12:34:56.123456Z"`, or `"infinity"` or `"-infinity"` |
| `date` | `YYYY-MM-DD`, for example `"2026-10-22"` |
| `time` | `HH:MM:SS`, with fractional seconds when present, for example `"12:34:56.123456"` |
| `list` | Array of cells encoded under `items` |
| `mixed` | Tagged object containing the cell's own type and value, for example `{"type": "integer", "value": "200"}` |

Integer cells use decimal strings so JavaScript clients preserve full precision past 2^53. The required format is `-?(0|[1-9][0-9]*)` with no plus sign, leading zeros, `-0`, or whitespace, within the signed or unsigned 64-bit range (`-9223372036854775808` to `18446744073709551615`). Decoders reject JSON numbers under `integer`, strings under `float` other than the three non-finite literals, and out-of-range integers. If a query produces an out-of-range integer (such as a `sum` past `18446744073709551615`), `trawld` returns 400 `execution_error` naming the column. Cast the column with `tonumber()` or `tostring()`.

Timestamp cells are always UTC with a `Z` suffix across queries, report runs, and live streams. Clients displaying another timezone convert `timestamp` columns locally. Years outside `0000` to `9999` use ISO 8601 expanded form with a sign and at least four digits (for example `+10000-01-01T00:00:00.000000Z`). `infinity` and `-infinity` represent DuckDB infinite timestamps.

A `mixed` column contains cells of multiple types and appears only in columns computed by an `extract kv` stage or merged across live frames. Every non-null cell includes its own `type` and `value` (plus `items` for a `list` tag). Decoders read each cell from its tag rather than inspecting its string syntax.

A column with no type evidence defaults to `string`, such as an all-null column produced after `extract kv` (for example `let x = null`) or a field that is null in a live `data` frame. Columns passed through a stage after `extract kv` inherit their input column type when their cells give no evidence, preserving column types on zero-row results. When merging live frames, treat an all-null `string` column as having no type evidence.

Additional type limits apply:

- DuckDB `DECIMAL`, `INTERVAL`, `STRUCT`, `MAP`, and `UNION` values are returned as null cells in a `string` column.
- A `date` or `time` column passed through a stage after `extract kv` becomes `string`.
- Inside a `mixed` column, a timestamp computed after `extract kv` is tagged as `string` (whether standalone or inside a `list`). If every cell in the column is such a timestamp, the column type is `timestamp`.

Schema endpoints continue to return DuckDB type names such as `BIGINT` and `VARCHAR`. The lowercase `type` vocabulary applies only to result columns.

### Timestamps

All API timestamps outside result cells are RFC 3339 in UTC:

- Catalog, repin, pin reclamation, schedule window, and captured result timestamps include microseconds and a `Z` suffix, for example `2026-08-01T10:00:00.000000Z`.
- History, saved query, schedule `created_at` and `updated_at`, and report run `started_at` and `finished_at` timestamps use a `+00:00` offset, for example `2026-03-14T02:00:00+00:00`.

### Body size limits

| Config key | Default | Applies to |
| --- | --- | --- |
| `[server] max_request_body_bytes` | `"128K"` | Every route except `/api/v1/ingest` |
| `[ingest] max_body_bytes` | `"16M"` | `/api/v1/ingest` |

Both settings accept size strings such as `"128K"` and `"1M"`. `trawld` rejects any body over its limit with 413 `request_too_large` whether the size came from `Content-Length` or from reading a chunked stream. The error message specifies the setting and byte limit, for example `request body exceeds [server] max_request_body_bytes (131072 bytes)`.

When rejecting an oversized body, `trawld` closes the connection without draining the remainder. If `trawld` is also at its [request limit](/reference/configuration/#the-request-limit), 503 `request_limit_reached` takes precedence over 413. A client still uploading may see a connection reset instead of 413. `trawl` and `trawl-client` report `network error: the server closed the connection before the upload finished; the request may exceed the server's request size limit, or the server may be at its request limit`.

Gzip ingest bodies must stay under `[ingest] max_body_bytes` both compressed and decompressed. `trawld` stops decoding one byte past the limit and returns 413 `ingest_error`.

### Query timeout

`[server] timeout_secs` (default `30`) sets one absolute deadline per request, starting immediately after authentication. Queue waits, `from saved` resolution, and query execution all share this deadline.

- If the deadline expires before execution starts, `trawld` returns 503 `service_unavailable` with the message `server at capacity: the query was not started`.
- If the deadline expires after execution starts, `trawld` returns 504 `timeout`.

This deadline governs `/api/v1/query`, `/api/v1/export`, and `/api/v1/schema/values/{field}`. Captures enforce `[capture] deadline_secs`, capped by `[server] timeout_secs`. See [Captured results](/reference/api/captures/).

### CORS

`trawld` sends CORS headers only when `[server] cors_allowed_origins` is non-empty. When configured, it allows `GET` and `POST` requests with `Authorization` and `Content-Type` headers from the listed origins.
