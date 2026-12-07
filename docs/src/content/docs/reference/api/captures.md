---
title: Captured results and correlation API
description: Capture immutable query results, page stored rows and cells, and run context, sightings, and window-comparison correlation reads.
---

A capture executes a query once and stores its rows as an immutable, typed file that expires automatically. Subsequent reads page through the stored file without re-running the query, so a captured row (identified by a result `id` and a 0-based row index) stays identical even as new events arrive and compaction moves Parquet files.

Three [correlation reads](#correlation-reads) also store their output as captures: fetching events around a captured row, finding where a literal appears across services, and comparing event rates between two windows.

All routes on this page require the `query` permission, enforce the standard [request count](/reference/configuration/#the-request-limit) and interactive [rate limit](/reference/api/#rate-limiting), and use the standard [error envelope](/reference/api/#error-envelope). An API key can read only the temporary captures it created. Another key's temporary capture returns `404 not_found`, matching an unknown ID. The sole exception is [kept evidence](/reference/api/investigations/#kept-evidence), which any key with `query` and `investigation_read` can read. Page and cell reads reject unknown or mistyped query parameters with `400 bad_request`.

Numeric defaults on this page come from the [`[capture]`](/reference/configuration/#capture) configuration section. Standard errors shared across all endpoints (such as `401 auth_error`, `403 forbidden` when missing `query`, `429` interactive rate limits, and `503 service_unavailable` when the app-state store is unreachable) follow the [error envelope](/reference/api/#error-envelope) and are omitted from individual route tables unless a route adds specific behavior.

## Captured results

### Capture a result

`POST /api/v1/results` · Permission: `query`

Executes a single DSL query under the same safeguards as [run a query](/reference/api/query-ingest/#run-a-query) (permissions, rate limits, request count, executor permits, publication guard, [query scratch budgets](/reference/configuration/#query-scratch-and-budgets), query history, and [`query_timing` telemetry](/architecture/reports-telemetry/#query-timing)) and stores the result as an expiring file.

While running, the capture appears in `GET /api/v1/queries` with the `own` flag and, if it outlives the HTTP request, as `retained` work of kind `capture`. Its query history entry stores `executed_query`, and its `query_timing` event uses kind `capture` with a `query_write_us` phase for writing the file. Capturing against the corpus returns `503 corpus_recovering` while the corpus is unsettled.

**Parameters**

| Name | In | Type | Required | Description |
|------|----|------|----------|-------------|
| `query` | body | string | yes | The DSL query to execute. |
| `window` | body | object | no | Explicit time bounds, used instead of time clauses in `query`. See [bounds](#bounds). |
| `window.earliest` | body | string | no | Inclusive window start as an RFC 3339 timestamp such as `2026-10-23T09:00:00Z`. Offsets are applied. |
| `window.latest` | body | string | no | Exclusive window end as an RFC 3339 timestamp. |
| `window.last` | body | string | no | Relative span ending now: an integer with unit `s`, `m`, `h`, `d`, or `w`, such as `1h`. |
| `investigation` | body | object | no | Investigation attachment (`id`, plus optional `seen_seq` and `purpose`). See [attach a capture](/reference/api/investigations/#attach-a-capture-to-an-investigation). |

Both the request body and `window` reject unknown fields so a misspelled key never silently captures the default window.

**Request**

```json
{
  "query": "service=nginx status>=500",
  "window": { "last": "1h" }
}
```

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" \
  -H "Content-Type: application/json" \
  --data-binary @request.json \
  "$TRAWL_URL/api/v1/results"
```

**Response**

```json
{
  "result": {
    "id": "4f2a9c1e7b3d40e8a6c5f1d2e3b4a597",
    "query": "service=nginx status>=500",
    "executed_query": "earliest=\"2026-10-23T09:00:00.000000Z\" latest=\"2026-10-23T10:00:00.000000Z\" service=nginx status>=500\n| sort -_time, -_ingested",
    "source": "live",
    "shape": "events",
    "earliest": "2026-10-23T09:00:00.000000Z",
    "latest": "2026-10-23T10:00:00.000000Z",
    "created_at": "2026-10-23T10:00:01.482113Z",
    "expires_at": "2026-10-23T10:15:01.482113Z",
    "state": "temporary",
    "columns": [
      { "name": "_time", "type": "timestamp", "stored_as": "native" },
      { "name": "_ingested", "type": "timestamp", "stored_as": "native" },
      { "name": "service", "type": "string", "stored_as": "native" },
      { "name": "status", "type": "integer", "stored_as": "native" },
      { "name": "_raw", "type": "string", "stored_as": "native" }
    ],
    "captured_rows": 5000,
    "total_rows": 18342,
    "wire_bytes": 1048311,
    "file_bytes": 212480,
    "truncated": true,
    "column_facts": [
      { "nulls": 0, "distinct": 6, "distinct_capped": true, "min": { "type": "string", "value": "2026-10-23T09:41:12.004518Z" }, "max": { "type": "string", "value": "2026-10-23T09:59:59.873002Z" } },
      { "nulls": 0, "distinct": 6, "distinct_capped": true },
      { "nulls": 0, "distinct": 1, "distinct_capped": false, "values": [{ "value": { "type": "string", "value": "nginx" }, "count": 5000 }] },
      { "nulls": 0, "distinct": 3, "distinct_capped": false, "values": [{ "value": { "type": "integer", "value": "502" }, "count": 4112 }, { "value": { "type": "integer", "value": "500" }, "count": 851 }, { "value": { "type": "integer", "value": "504" }, "count": 37 }] },
      { "nulls": 0, "distinct": 6, "distinct_capped": true }
    ],
    "format_version": 1
  },
  "execution": { "started_at": "2026-10-23T10:00:00.000141Z", "duration_ms": 1482 }
}
```

In this example, the window matched 18,342 events. `trawld` stored the 5,000 most recent rows and set `truncated` to `true`. The `execution` object has the same fields as in [run a query](/reference/api/query-ingest/#run-a-query). An attached capture also includes `step_seq` (the sequence number of the appended investigation step) and, when `seen_seq` was sent, `activity`.

Every capture, list, and page response includes `result` metadata with these fields:

| Field | Type | Description |
|-------|------|-------------|
| `id` | string | 32 lowercase hex digits representing a random, non-reused 128-bit ID. |
| `query` | string | Original query text sent by the caller, or the generated DSL text for a [correlation read](#correlation-reads). |
| `executed_query` | string | Exact query text that ran, including resolved bounds and any imposed `sort -_time, -_ingested` stage. |
| `source` | string | `live` for bounded corpus queries, or `stored` for unbounded `from saved` queries. |
| `shape` | string | `events` or `whole`. See [shapes and caps](#shapes-and-caps). |
| `earliest`, `latest` | string | Resolved half-open window `[earliest, latest)` with microsecond precision. Omitted for `stored` sources. |
| `created_at` | string | UTC timestamp when the result was committed. |
| `expires_at` | string | UTC timestamp when the result expires (`created_at` plus `[capture] ttl_secs`, default `900`). Omitted when `state` is `kept`. |
| `state` | string | `temporary` while readable, `kept` for [kept evidence](/reference/api/investigations/#kept-evidence), or `expired` and `pruned` once gone. |
| `columns` | array | Stored columns in positional order. Each entry matches [result columns](/reference/api/#result-columns) plus `stored_as`. Column names are not unique. |
| `columns[].stored_as` | string | `native` for single-type columns, or `wire_text` for `mixed` columns and integer columns mixing negatives with values above `9223372036854775807`. Reads return both identically. |
| `captured_rows` | integer | Number of rows stored in the capture file. |
| `total_rows` | integer | Exact row count produced by the query before any capture truncation. |
| `wire_bytes` | integer | Total encoded byte size of captured cells using [result columns](/reference/api/#result-columns) encoding, excluding JSON framing. Checked against the byte cap. |
| `file_bytes` | integer | Size of the stored file in bytes (`0` for a zero-column result, which writes no file). Excludes the `correlation` document, though quotas count both. |
| `truncated` | boolean | `true` when `captured_rows` is less than `total_rows`. |
| `column_facts` | array | Per-column summary statistics over the captured rows, aligned positionally with `columns`. |
| `column_facts[].nulls` | integer | Count of captured rows where this column is null. |
| `column_facts[].distinct` | integer | Count of distinct non-null values, tracked up to 6. |
| `column_facts[].distinct_capped` | boolean | `true` when distinct counting stopped at 6, making `distinct` a lower bound. |
| `column_facts[].values` | array | Distinct values and counts, most frequent first. Included only when there are at most 5 distinct values and each tagged value is at most 256 bytes. |
| `column_facts[].min`, `column_facts[].max` | object | Earliest and latest timestamps. Present only for `_time` columns of type `timestamp` with finite, ordered values. |
| `format_version` | integer | Storage format version of the capture file. |
| `kind` | string | `context`, `sightings`, or `compare` for [correlation reads](#correlation-reads). Omitted for direct captures. |
| `correlation` | object | Structured correlation summary tagged with `kind`. Omitted for direct captures. |
| `investigation_id` | string | Investigation ID that owns this result. Present for `kept` evidence and evidence whose retention ended. |

Each value inside `column_facts` uses the tagged-cell encoding of a `mixed` column, such as `{"type": "integer", "value": "502"}`. Text values always use `"type": "string"`, including formatted `_time` instants.

#### Bounds

`trawld` resolves a live capture's time window once against its clock instant `T` in microseconds:

- Provide bounds in either `window` or the query text (`last=`, `earliest=`, `latest=`), never both.
- `last=d` resolves to `[T - d, T)`.
- `earliest=X` resolves from `X` to `latest=Y` if provided, or to `T` otherwise.
- `latest=` alone is rejected because it lacks a start bound.
- Omitting all time bounds defaults to the last 15 minutes (`[capture] default_window_secs`).
- Combining `last` with `earliest` or `latest`, specifying an empty window, or requesting a span longer than 7 days (`[capture] max_span_secs`) is rejected.

Inside query text, `earliest=` and `latest=` follow [run a query](/reference/api/query-ingest/#run-a-query) rules and ignore timezone offsets, so write UTC timestamps there. Inside the `window` object, timezone offsets are applied. `trawld` rejects non-finite timestamps and timestamp strings longer than 128 bytes (quoting at most 64 bytes in error messages). Time clauses must appear where the search applies them as a window (at the top level, under `OR`, inside parentheses, or directly under `NOT`). A clause nested inside `NOT (...)` is rejected.

`trawld` parses the query first (`400 parse_error` on syntax errors, invalid inline timestamps, or `last=` paired with `earliest=` or `latest=`). It then strips the original time clauses, prepends normalized microsecond `earliest="..." latest="..."` bounds to form `executed_query`, and verifies that the remaining query text did not change. Any other bounds validation failure returns `400 bad_request` before admission consumes resources.

Queries starting with `from saved` read a stored report run rather than the live corpus. They reject any `window` object or time clause, run unchanged, and produce `source: "stored"` and `shape: "whole"` with no `earliest` or `latest` fields.

#### Shapes and caps

A capture stores at most 5,000 rows (`[capture] max_rows`) and 4 MiB of encoded cell data (`[capture] max_wire_bytes`), measured without JSON separators. The query engine's `max_result_rows` limit applies first and returns `400 result_too_large`.

- **`events` shape.** Applied when every stage after the search only filters events or transforms fields (`where`, `extract`, `let`, `drop`, or `rename`) without modifying, dropping, or renaming `_time` or `_ingested`, and both columns are present in the output. `trawld` appends `| sort -_time, -_ingested` so rows are newest first. Because this appended stage counts toward the 128-stage pipeline cap, an `events` query can contain at most 127 stages (128 stages returns `400 bad_request`). If output exceeds either cap, `trawld` keeps the leading rows that fit and reports the exact pre-cut count in `total_rows`. A first row larger than `max_wire_bytes` produces zero captured rows.
- **`whole` shape.** Applied to every other query, including aggregations, projections, sorts, limits, deduplication, sampling (`stats`, `table`, `sort`, `head`, `top`, `dedup`), and all `from saved` queries. Because truncating an aggregated or ordered table alters its meaning, exceeding either cap returns `400 result_too_large`.

If the resulting capture file (plus the `correlation` document for a correlation read) exceeds 8 MiB (`[capture] max_file_bytes`), `trawld` rejects it with `400 result_too_large`. A zero-row result with columns still writes a header-only file, while a zero-column result writes no file and reports `file_bytes: 0`.

#### Admission and quotas

`trawld` admits a capture before assigning a query ID, executor permit, or publication guard. Rejected requests consume no execution slots and do not appear in `GET /api/v1/queries` or query history, though `trawld` still emits one `query_timing` event (`outcome=error` for bounds failures, `outcome=capacity_refused` for gate failures, both with `work_started=false`).

Admission checks run in this order:

1. **Key quota pre-check.** Rejects immediately if the key's capture quota is already full.
2. **Per-key lane.** At most 1 capture per key runs concurrently (`[capture] per_key_running`), with up to 4 waiting in the key's queue (`[capture] queue_depth`) within their deadline. Additional requests receive `429 capture_busy`.
3. **Installation concurrency.** At most 2 captures run concurrently across the installation (`[capture] installation_running`). Excess requests receive `429 capture_busy` without queuing.
4. **Quota reservation.** `trawld` expires due temporary captures, deletes their files, and reserves 1 result slot and 8 MiB (`[capture] max_file_bytes`) against both key and installation quotas. If either quota is full, it returns `429 capture_quota_exceeded`.

| Quota | Config key | Default |
|-------|------------|---------|
| Live captures per key | `per_key_results` | `64` |
| Stored bytes per key | `per_key_bytes` | 64 MiB |
| Live captures per installation | `installation_results` | `512` |
| Stored bytes per installation | `installation_bytes` | 512 MiB |

Byte quotas include both the capture file and any `correlation` document. Every capture needs `max_file_bytes` of free quota to start. Upon commit, `trawld` adjusts the reservation down to the actual stored byte size.

Both `429` responses include a `Retry-After` header in whole seconds (minimum `1`): `capture_busy` reports the time until the earliest running capture's deadline (or `1` if the request's own deadline expired during admission), and `capture_quota_exceeded` reports the time until the earliest temporary capture in the full quota expires (capped at `[capture] ttl_secs`).

Before scanning, `trawld` measures the stored Parquet files that can contain events in the requested window (excluding the hot buffer and narrowed by simple `service=` filters) and rejects queries exceeding `[capture] source_max_bytes` (default 1 GiB) with `400 capture_source_too_large`. The error includes both byte counts and a fixed remedy: narrow the window or pin services with `service=a` or `service=a,b`. A `from saved` capture checks its stored run files against the same byte limit and recommends narrowing the window. See [query execution](/architecture/query-execution/) for file selection and Parquet footer pruning details.

Each capture shares one 15-second deadline (`[capture] deadline_secs`, capped by `[server] timeout_secs`) spanning resolution, queueing, execution, and writing the file. Disconnecting cancels execution just like a [query timeout](/reference/api/#query-timeout), while slots and reservations remain charged until work stops. `trawld` writes the file to the [results root](/reference/configuration/#the-results-root) before committing the metadata record so readers never observe a partial file, and it commits a completed file even if the client disconnects late.

**Errors**

| Status | Code | When |
|--------|------|------|
| 400 | `parse_error` | The query fails to parse. Spans refer to the submitted text. |
| 400 | `validation_error` | Unknown function, invalid arguments, or pipeline complexity limit exceeded. |
| 400 | `bad_request` | Any [bounds](#bounds) violation, unknown request field, or an `events` query with 128 stages (leaving no room for the imposed sort). |
| 400 | `result_too_large` | Output exceeded `max_result_rows`, a `whole` result exceeded `max_rows` or `max_wire_bytes`, or the file exceeded `max_file_bytes`. |
| 400 | `capture_source_too_large` | Selected stored data exceeds `source_max_bytes`. Narrow the window or pin services with `service=a` or `service=a,b`. |
| 400 | `execution_error` | A cell integer falls outside both signed and unsigned 64-bit ranges. |
| 404 | `not_found` | A `from saved` stage references an unowned saved query or one with no successful run. |
| 409 | `bad_request` | A `from saved` stage targets a run that has columns but no Parquet file. |
| 429 | `capture_busy` | The key's queue is full, two captures are already running, or the deadline elapsed during admission. Includes `Retry-After`. |
| 429 | `capture_quota_exceeded` | The key or installation quota cannot fit the 8 MiB reservation. Includes `Retry-After`. |
| 500 | `execution_error` | DuckDB execution failed or the capture was canceled. |
| 503 | `query_resource_exhausted` | Query execution exceeded its memory or spill budget. |
| 503 | `service_unavailable` | The deadline elapsed or cancellation arrived after admission but before work started (`server at capacity: the query was not started`), leaving nothing charged. |
| 503 | `corpus_recovering` | The corpus is unsettled. See [corpus recovering](/reference/api/#corpus-recovering). |
| 504 | `timeout` | The deadline elapsed after work started, including during file write. Any unpublished file is removed once work stops. |

### List captured results

`GET /api/v1/results` · Permission: `query`

Lists all live temporary captures owned by the calling key, newest first, up to `[capture] per_key_results` entries with no pagination. Clients that lose a capture response can recover the result ID here. Kept investigation evidence is excluded from this list.

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" "$TRAWL_URL/api/v1/results"
```

**Response**

```json
{
  "results": [
    { "id": "9b07d3e2c4a1458f8e6d2b1a0c9f7e63", "query": "service=nginx last=1h | stats count() by status", "executed_query": "earliest=\"2026-10-23T09:02:10.000000Z\" latest=\"2026-10-23T10:02:10.000000Z\" service=nginx  | stats count() by status", "source": "live", "shape": "whole", "earliest": "2026-10-23T09:02:10.000000Z", "latest": "2026-10-23T10:02:10.000000Z", "created_at": "2026-10-23T10:02:10.391207Z", "expires_at": "2026-10-23T10:17:10.391207Z", "state": "temporary", "columns": [{ "name": "status", "type": "integer", "stored_as": "native" }, { "name": "count", "type": "integer", "stored_as": "native" }], "captured_rows": 3, "total_rows": 3, "wire_bytes": 34, "file_bytes": 1206, "truncated": false, "column_facts": [{ "nulls": 0, "distinct": 3, "distinct_capped": false, "values": [{ "value": { "type": "integer", "value": "200" }, "count": 1 }, { "value": { "type": "integer", "value": "404" }, "count": 1 }, { "value": { "type": "integer", "value": "502" }, "count": 1 }] }, { "nulls": 0, "distinct": 3, "distinct_capped": false, "values": [{ "value": { "type": "integer", "value": "48211" }, "count": 1 }, { "value": { "type": "integer", "value": "1290" }, "count": 1 }, { "value": { "type": "integer", "value": "4112" }, "count": 1 }] }], "format_version": 1 }
  ]
}
```

Each object in `results` has the same shape as `result` in [capture a result](#capture-a-result).

### Read a page of a captured result

`GET /api/v1/results/{id}` · Permission: `query`

Returns a slice of rows from a stored capture by row index without executing a query or taking an executor permit. Repeated reads of the same slice return identical bytes across ingest, compaction, and restarts.

**Parameters**

| Name | In | Type | Required | Description |
|------|----|------|----------|-------------|
| `id` | path | string | yes | Captured result ID (32 lowercase hex digits). |
| `offset` | query | integer | no | 0-based starting row index. Default `0`, maximum `captured_rows` (returns an empty page when equal). |
| `limit` | query | integer | no | Rows to return. Default and maximum: `[capture] page_max_rows` (`200`). `0` returns an empty page. |
| `columns` | query | string | no | Comma-separated column names to project. Default: all columns. |

Specifying a name in `columns` includes every stored column with that name, always ordered by stored position regardless of parameter order. Unknown column names (including an empty `columns=` unless a column has an empty name) return `400 bad_request`. Columns whose names contain a comma cannot be projected individually, so omit `columns` to read all columns. A zero-column result returns empty row arrays without reading a file.

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" \
  "$TRAWL_URL/api/v1/results/9b07d3e2c4a1458f8e6d2b1a0c9f7e63?offset=1&limit=2&columns=count"
```

**Response**

```json
{
  "result": {
    "id": "9b07d3e2c4a1458f8e6d2b1a0c9f7e63",
    "query": "service=nginx last=1h | stats count() by status",
    "executed_query": "earliest=\"2026-10-23T09:02:10.000000Z\" latest=\"2026-10-23T10:02:10.000000Z\" service=nginx  | stats count() by status",
    "source": "live",
    "shape": "whole",
    "earliest": "2026-10-23T09:02:10.000000Z",
    "latest": "2026-10-23T10:02:10.000000Z",
    "created_at": "2026-10-23T10:02:10.391207Z",
    "expires_at": "2026-10-23T10:17:10.391207Z",
    "state": "temporary",
    "columns": [
      { "name": "status", "type": "integer", "stored_as": "native" },
      { "name": "count", "type": "integer", "stored_as": "native" }
    ],
    "captured_rows": 3,
    "total_rows": 3,
    "wire_bytes": 34,
    "file_bytes": 1206,
    "truncated": false,
    "column_facts": [
      { "nulls": 0, "distinct": 3, "distinct_capped": false, "values": [{ "value": { "type": "integer", "value": "200" }, "count": 1 }, { "value": { "type": "integer", "value": "404" }, "count": 1 }, { "value": { "type": "integer", "value": "502" }, "count": 1 }] },
      { "nulls": 0, "distinct": 3, "distinct_capped": false, "values": [{ "value": { "type": "integer", "value": "48211" }, "count": 1 }, { "value": { "type": "integer", "value": "1290" }, "count": 1 }, { "value": { "type": "integer", "value": "4112" }, "count": 1 }] }
    ],
    "format_version": 1
  },
  "positions": [1],
  "page": {
    "columns": [{ "name": "count", "type": "integer" }],
    "rows": [["1290"], ["4112"]]
  },
  "pagination": { "limit": 2, "offset": 1, "returned": 2, "total": 3 }
}
```

| Field | Type | Description |
|-------|------|-------------|
| `result` | object | Metadata for the [captured result](#capture-a-result). |
| `positions` | array | Ascending 0-based indices into `result.columns` matching each column in `page`. |
| `page` | object | Projected columns and rows encoded as [result columns](/reference/api/#result-columns). Page row `i` corresponds to captured row `offset + i`. |
| `pagination.total` | integer | Equal to `result.captured_rows`. |

**Errors**

| Status | Code | When |
|--------|------|------|
| 400 | `bad_request` | `limit` exceeds `page_max_rows`, `offset` exceeds `captured_rows`, `columns` includes an unknown name, or a query parameter is unknown or not an integer. |

Every [captured result outcome](#captured-result-outcomes) also applies.

### Read one cell of a captured result

`GET /api/v1/results/{id}/cells/{row}/{column}` · Permission: `query`

Returns a UTF-8-aligned byte slice of a single cell's encoded JSON text so clients can stream cells that are too large for a page. String cells include their surrounding JSON quotes and escapes.

**Parameters**

| Name | In | Type | Required | Description |
|------|----|------|----------|-------------|
| `id` | path | string | yes | Captured result ID. |
| `row` | path | integer | yes | 0-based row index. |
| `column` | path | integer | yes | 0-based column index in `result.columns` (positional because names are not unique). |
| `offset` | query | integer | no | Starting byte offset. Default `0`. Must fall on a UTF-8 character boundary (use `0` or a previous `next_offset`). |
| `length` | query | integer | no | Maximum bytes to return (minimum `4`). Default and cap: `[capture] max_wire_bytes`, which fits any captured cell whole. |

Slices stop at a UTF-8 character boundary and may therefore be shorter than `length`. Follow `next_offset` until it is omitted, concatenate every `text` chunk, and decode the combined text using the returned column `type`.

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" \
  "$TRAWL_URL/api/v1/results/4f2a9c1e7b3d40e8a6c5f1d2e3b4a597/cells/0/4?length=64"
```

**Response**

```json
{
  "type": "string",
  "offset": 0,
  "length": 64,
  "total_bytes": 109,
  "next_offset": 64,
  "text": "\"203.0.113.7 - - [23/Oct/2026:09:59:59 +0000] \\\"GET /api/orders/"
}
```

Requesting `offset=64` returns the remainder of the cell with `next_offset` omitted:

```json
{
  "type": "string",
  "offset": 64,
  "length": 45,
  "total_bytes": 109,
  "text": "8812 HTTP/1.1\\\" 502 157 \\\"-\\\" \\\"curl/8.9.1\\\"\""
}
```

| Field | Type | Description |
|-------|------|-------------|
| `type` | string | Column type using [result columns](/reference/api/#result-columns) syntax (`list` types also include `items`). |
| `offset` | integer | Byte offset of `text` within the encoded cell. |
| `length` | integer | Byte length of `text`. |
| `total_bytes` | integer | Total encoded byte length of the full cell. |
| `next_offset` | integer | Offset for the next chunk. Omitted on the final chunk. |
| `text` | string | Requested byte slice of the encoded cell. |

**Errors**

| Status | Code | When |
|--------|------|------|
| 400 | `bad_request` | `row` or `column` is out of range, `offset` is past the end or inside a UTF-8 character, `length` is below `4` or above `max_wire_bytes`, or a parameter is not an integer. |

Every [captured result outcome](#captured-result-outcomes) also applies.

### Captured result outcomes

Before reading any row, page reads, cell reads, and `context` focus lookups run these checks in order:

| Status | Code | When |
|--------|------|------|
| 404 | `not_found` | The ID is not 32 lowercase hex digits, does not exist, or belongs to another key and is not readable [kept evidence](/reference/api/investigations/#kept-evidence). |
| 410 | `result_gone` | The capture expired, was pruned under a lowered quota, or had its investigation evidence retention end or its investigation deleted. Only the capture's creator sees `410` for a deleted investigation. Other keys receive `404 not_found`. |
| 404 | `not_found` | A temporary capture has been gone longer than `[capture] tombstone_secs` (`86400`), measured from expiration or pruning. |
| 409 | `result_unavailable` | The metadata record exists, but its stored file is missing. `trawld` never returns an empty page or re-runs the query. |
| 500 | `internal_error` | The record specifies a file `format_version` this version of `trawld` cannot read. |
| 500 | `result_corrupt` | The file failed full-file BLAKE3 verification on read. `trawld` omits paths from the response and logs a `result_corrupt` event alongside the request's [`http_failure` event](/operate/health/#trace-a-server-failure). |

Expired or pruned temporary captures retain a tombstone record for `tombstone_secs` so the owner can distinguish expiration from an unknown ID. A read hitting an expired temporary capture marks it expired and deletes its file immediately. Background sweeps remove remaining expired files and aged-out tombstones hourly when the [scheduler](/reference/configuration/#scheduler) is enabled, or every `[capture] ttl_secs` (clamped between 1 second and 1 hour) when disabled. Captures survive restarts until `expires_at`. See [back up and restore](/operate/backup-restore/) for startup reconciliation behavior.

## Correlation reads

`POST /api/v1/results/context`, `POST /api/v1/results/sightings`, and `POST /api/v1/results/compare` run structured queries against the corpus and store their output as captures. `trawld` builds each DSL query from typed inputs, places every caller value in a quoted position, and re-parses the generated query to verify that quotes, backslashes, pipes, and comment delimiters cannot alter query structure.

Each correlation read goes through the full [capture a result](#capture-a-result) pipeline: permissions, rate limits, [bounds](#bounds), [admission and quotas](#admission-and-quotas), the `source_max_bytes` check, deadline, disconnect cancellation, and query history. Its [`query_timing` event](/architecture/reports-telemetry/#query-timing) uses kind `context`, `sightings`, or `compare`. Including an `investigation` object attaches the read to that investigation as a step and keeps its result as evidence. See [attach a capture](/reference/api/investigations/#attach-a-capture-to-an-investigation).

Responses match the capture response shape (`result` and `execution`) with `result.kind` set to the read type and `result.correlation` containing the structured summary. Later [page](#read-a-page-of-a-captured-result) and [list](#list-captured-results) responses return the same `result.correlation` object. `result.query` stores the generated query text, and `result.executed_query` includes the resolved bounds.

Request validation failures (such as out-of-range parameters, windows over 7 days, overlapping windows, or an unusable focus row) happen before admission and before recording an investigation step. When a window selects more than `[capture] source_max_bytes` of stored data, `trawld` rejects the read with `400 capture_source_too_large`. Only `compare` accepts a `service=` filter to narrow file selection, while `context` and `sightings` require a narrower window.

Because `trawld` persists and returns `result.correlation` with every metadata read, correlation outputs obey these bounds:

- `sightings` and `compare` allow at most 5,000 groups. Exceeding this returns `400 result_too_large`.
- The serialized `correlation` object cannot exceed 2 MiB (`400 result_too_large`).
- The capture file and `correlation` object together count against capture byte quotas (or [kept evidence budgets](/reference/api/investigations/#kept-evidence) when attached) and must fit `[capture] max_file_bytes`.

Generated queries write non-underscored helper columns because the DSL reserves leading underscores for Trawl: `sightings` writes `sighting_count`, `sighting_first`, and `sighting_last` (overwriting any event fields with those names), and `compare` assigns `compare_side`, `compare_fg`, `compare_bl`, and its `compare_*` output columns (rejecting any `group_by` field with those names).

**Shared correlation errors**

Every error from [capture a result](#capture-a-result) applies, plus these correlation-specific codes:

| Status | Code | When |
|--------|------|------|
| 400 | `bad_request` | A parameter exceeds its limit or uses a reserved field name. |
| 400 | `result_too_large` | Output produced more than 5,000 groups or a `correlation` object larger than 2 MiB. |
| 400 | `focus_incomplete`, `focus_ambiguous` | `context` focus row errors. |
| 400 | `windows_overlap` | `compare` foreground and baseline windows overlap. |
| 400 | `correlation_invalid` | Input cannot be safely compiled into a query. Error messages quote only caller values. |
| 500 | `internal_error` | `trawld` generated a query rejected by its own validator (server defect). |
| 503 | `service_unavailable` | `compare` only: environment directories could not be listed to verify retention reach (`environment listing failed`). |

When `investigation` is provided on `context`, `sightings`, or `compare`, the shared [attached-capture errors](/reference/api/investigations/#attach-a-capture-to-an-investigation) (`403 forbidden`, `404 not_found`, `409 investigation_closed`, `409 evidence_budget_exceeded`, and `429 capture_busy`) also apply.

### Read the rows around a captured row

`POST /api/v1/results/context` · Permission: `query`

Reads events surrounding a single focus row from an existing capture within `seconds` on either side of the focus row's `_time`, scoped to the focus row's `env`, `host`, or both, and stores the surrounding rows as a new capture.

**Parameters**

| Name | In | Type | Required | Description |
|------|----|------|----------|-------------|
| `result_id` | body | string | yes | Capture ID containing the focus row. |
| `row` | body | integer | yes | 0-based index of the focus row. |
| `scope` | body | string | no | Scope keys taken from the focus row: `env_and_host`, `env`, or `host`. Default `env_and_host`. |
| `seconds` | body | integer | no | Seconds to scan on each side of `_time`. Default `30`. |
| `before` | body | integer | no | Maximum rows strictly earlier than `_time`. Default `10`, maximum `50`. |
| `after` | body | integer | no | Maximum rows strictly later than `_time`. Default `10`, maximum `50`. |
| `investigation` | body | object | no | Investigation attachment (`id`, plus optional `seen_seq` and `purpose`). See [attach a capture](/reference/api/investigations/#attach-a-capture-to-an-investigation). |

Unknown body fields are rejected.

`trawld` loads the focus row under the same visibility rules as [read a page](#read-a-page-of-a-captured-result): another key's temporary capture returns `404 not_found`, an expired capture returns `410 result_gone`, and a key with `investigation_read` can focus on a row in [kept evidence](/reference/api/investigations/#kept-evidence). Attaching a `context` read keeps its own output without promoting the focus capture. The focus capture may have either shape, but the focus row must have a timestamp `_time` and string values for every key required by `scope`. Otherwise, `trawld` returns `400 focus_incomplete` rather than widening the query.

The scanned window is `[_time - seconds, _time + seconds + 1 µs)` and must fit `[capture] max_span_secs`. If the window matches more events than `max_result_rows`, `trawld` returns `400 result_too_large`. Reduce `seconds` or keep both keys in `scope`.

From the matching events, `trawld` keeps the nearest `before` rows strictly earlier than `_time`, up to 20 rows at the exact `_time`, and the nearest `after` rows strictly later than `_time`. Rows are stored in that group order, ascending by `_time` within each group, and `total_rows` equals the number of rows kept across the three groups. Because `trawld` selects the groups after executing the query, `executed_query` still ends with `| sort -_time, -_ingested`. The focus row is not copied or marked in the output. Equal timestamps have no defined order, and duplicate events appear as separate rows.

**Request**

```json
{
  "result_id": "c81d4e2a9f0b47d3a5e6f708192a3b4c",
  "row": 3,
  "scope": "env_and_host",
  "seconds": 30,
  "before": 10,
  "after": 10
}
```

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" \
  -H "Content-Type: application/json" \
  --data-binary @request.json \
  "$TRAWL_URL/api/v1/results/context"
```

**Response**

```json
{
  "result": {
    "id": "5e0a7b3c1d2f48e9b6a4c3d2e1f0a9b8",
    "query": "env=prod host=web-1",
    "executed_query": "earliest=\"2026-10-23T09:59:29.004518Z\" latest=\"2026-10-23T10:00:29.004519Z\" env=prod host=web-1\n| sort -_time, -_ingested",
    "source": "live",
    "shape": "events",
    "earliest": "2026-10-23T09:59:29.004518Z",
    "latest": "2026-10-23T10:00:29.004519Z",
    "created_at": "2026-10-23T10:04:12.551870Z",
    "expires_at": "2026-10-23T10:19:12.551870Z",
    "state": "temporary",
    "columns": [
      { "name": "_time", "type": "timestamp", "stored_as": "native" },
      { "name": "_ingested", "type": "timestamp", "stored_as": "native" },
      { "name": "env", "type": "string", "stored_as": "native" },
      { "name": "host", "type": "string", "stored_as": "native" },
      { "name": "service", "type": "string", "stored_as": "native" },
      { "name": "message", "type": "string", "stored_as": "native" },
      { "name": "_raw", "type": "string", "stored_as": "native" }
    ],
    "captured_rows": 13,
    "total_rows": 13,
    "wire_bytes": 4718,
    "file_bytes": 6390,
    "truncated": false,
    "column_facts": [
      { "nulls": 0, "distinct": 6, "distinct_capped": true, "min": { "type": "string", "value": "2026-10-23T09:59:31.218004Z" }, "max": { "type": "string", "value": "2026-10-23T10:00:02.771930Z" } },
      { "nulls": 0, "distinct": 6, "distinct_capped": true },
      { "nulls": 0, "distinct": 1, "distinct_capped": false, "values": [{ "value": { "type": "string", "value": "prod" }, "count": 13 }] },
      { "nulls": 0, "distinct": 1, "distinct_capped": false, "values": [{ "value": { "type": "string", "value": "web-1" }, "count": 13 }] },
      { "nulls": 0, "distinct": 2, "distinct_capped": false, "values": [{ "value": { "type": "string", "value": "nginx" }, "count": 9 }, { "value": { "type": "string", "value": "api" }, "count": 4 }] },
      { "nulls": 0, "distinct": 6, "distinct_capped": true },
      { "nulls": 0, "distinct": 6, "distinct_capped": true }
    ],
    "format_version": 1,
    "kind": "context",
    "correlation": {
      "kind": "context",
      "focus": { "result_id": "c81d4e2a9f0b47d3a5e6f708192a3b4c", "row": 3, "time": "2026-10-23T09:59:59.004518Z", "env": "prod", "host": "web-1" },
      "scope_used": { "env": "prod", "host": "web-1", "seconds": 30 },
      "groups": {
        "earlier": { "start": 0, "end": 10 },
        "same_time": { "start": 10, "end": 12 },
        "later": { "start": 12, "end": 13 }
      },
      "statement": "new read; equal timestamps establish no order"
    }
  },
  "execution": { "started_at": "2026-10-23T10:04:12.488210Z", "duration_ms": 63 }
}
```

Ten rows precede the focus row, two share its `_time`, and one follows it within 30 seconds.

| Field | Type | Description |
|-------|------|-------------|
| `correlation.focus` | object | Requested `result_id` and `row`, plus extracted `time`, `env`, and `host` (`null` when absent or non-string). |
| `correlation.scope_used` | object | Applied `env` and `host` values (`null` for any key omitted by `scope`) and `seconds`. |
| `correlation.groups` | object | Half-open captured row index ranges `{start, end}` for `earlier`, `same_time`, and `later`. Empty groups have `start` equal to `end`. |
| `correlation.statement` | string | Always `new read; equal timestamps establish no order`. |
| `step_seq` | integer | Attached reads only: sequence number of the appended step. |
| `activity` | object | Attached reads with `seen_seq` only: entries changed by other keys since `seen_seq`. |

**Errors**

| Status | Code | When |
|--------|------|------|
| 400 | `bad_request` | `before` or `after` exceeds `50`, or the derived window overflows representable timestamps or exceeds `max_span_secs`. |
| 400 | `focus_incomplete` | `row` is out of range, `_time` is missing or not a timestamp, or a required `scope` key is missing or not a string. |
| 400 | `focus_ambiguous` | The focus capture contains duplicate `_time` columns or duplicate columns for a required `scope` key. |
| 400 | `result_too_large` | The window matches more events than `max_result_rows`. |

Every error from [captured result outcomes](#captured-result-outcomes) (for the focus capture), [correlation reads](#correlation-reads), and [attached captures](/reference/api/investigations/#attach-a-capture-to-an-investigation) also applies.

### Find where a literal appears

`POST /api/v1/results/sightings` · Permission: `query`

Searches a time window for one literal string using case-insensitive quoted text search across `message` and `_raw`. `trawld` counts every match grouped by `env` and `service` with first and last `_time`, captures the 5,000 most recent matches, and reports which fields contain the literal across the captured rows.

**Parameters**

| Name | In | Type | Required | Description |
|------|----|------|----------|-------------|
| `literal` | body | string | yes | Text to search for, such as an IP address. 1 to 1,024 bytes with no NUL character. |
| `window` | body | object | no | Time bounds matching a capture [`window`](#bounds). Default: last 24 hours, maximum 7 days. |
| `fields` | body | array | no | Up to 16 field names to include in field attribution. Default: all columns except `_raw` and `sighting_*`. |
| `investigation` | body | object | no | Investigation attachment (`id`, plus optional `seen_seq` and `purpose`). See [attach a capture](/reference/api/investigations/#attach-a-capture-to-an-investigation). |

Both the request body and `window` reject unknown fields.

The summary tracks two populations reported in `denominators`:

- **Full window (`service_counts_over` = `matches_total`).** `matches_total` and `groups` cover every matching event in the window before truncation, so groups older than the 5,000 captured rows still report exact counts and timestamps.
- **Captured sample (`field_counts_over` = `captured`).** `fields` and `raw_only_rows` are computed over the captured rows only.

Field attribution tests whether a cell's text representation contains the literal case-insensitively: strings match directly, integers use decimal digits, booleans use `true` or `false`, timestamps use their formatted output text, and nulls and lists never match. Floats use their shortest non-exponential decimal representation (`12.5`, `3` for `3.0`, `100000000000000000000` for `1e20`), so searching for `3.0` does not attribute a float cell whose text form is `3`.

Attribution scans every column except `_raw`, `sighting_count`, `sighting_first`, and `sighting_last`. Passing `fields` filters only which columns appear in `correlation.fields`, leaving the search matches, `groups`, and `raw_only_rows` unchanged. `raw_only_rows` counts captured rows where no non-`_raw` column contains the literal, separating matches on JSON keys or raw syntax from structured field values.

Every captured row includes its group's `sighting_count`, `sighting_first`, and `sighting_last` columns. If total matches exceed `max_result_rows`, `trawld` returns `400 result_too_large` before storing anything. Narrow the window or use a more specific literal.

**Request**

```json
{
  "literal": "10.0.4.17",
  "window": { "last": "24h" },
  "fields": ["remote_addr", "src_ip"]
}
```

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" \
  -H "Content-Type: application/json" \
  --data-binary @request.json \
  "$TRAWL_URL/api/v1/results/sightings"
```

**Response**

```json
{
  "result": {
    "id": "a3f9c2e1b0d84765a1b2c3d4e5f60718",
    "query": "\"10.0.4.17\"\n| eventstats count() as sighting_count, min(_time) as sighting_first, max(_time) as sighting_last by service, env",
    "executed_query": "earliest=\"2026-10-22T10:00:00.000000Z\" latest=\"2026-10-23T10:00:00.000000Z\" \"10.0.4.17\"\n| eventstats count() as sighting_count, min(_time) as sighting_first, max(_time) as sighting_last by service, env\n| sort -_time, -_ingested",
    "source": "live",
    "shape": "events",
    "earliest": "2026-10-22T10:00:00.000000Z",
    "latest": "2026-10-23T10:00:00.000000Z",
    "created_at": "2026-10-23T10:00:02.904417Z",
    "expires_at": "2026-10-23T10:15:02.904417Z",
    "state": "temporary",
    "columns": [
      { "name": "_time", "type": "timestamp", "stored_as": "native" },
      { "name": "_ingested", "type": "timestamp", "stored_as": "native" },
      { "name": "env", "type": "string", "stored_as": "native" },
      { "name": "service", "type": "string", "stored_as": "native" },
      { "name": "host", "type": "string", "stored_as": "native" },
      { "name": "message", "type": "string", "stored_as": "native" },
      { "name": "remote_addr", "type": "string", "stored_as": "native" },
      { "name": "_raw", "type": "string", "stored_as": "native" },
      { "name": "sighting_count", "type": "integer", "stored_as": "native" },
      { "name": "sighting_first", "type": "timestamp", "stored_as": "native" },
      { "name": "sighting_last", "type": "timestamp", "stored_as": "native" }
    ],
    "captured_rows": 5000,
    "total_rows": 7214,
    "wire_bytes": 1730488,
    "file_bytes": 301924,
    "truncated": true,
    "column_facts": [
      { "nulls": 0, "distinct": 6, "distinct_capped": true, "min": { "type": "string", "value": "2026-10-23T02:31:44.870233Z" }, "max": { "type": "string", "value": "2026-10-23T09:59:58.402113Z" } },
      { "nulls": 0, "distinct": 6, "distinct_capped": true },
      { "nulls": 0, "distinct": 2, "distinct_capped": false, "values": [{ "value": { "type": "string", "value": "prod" }, "count": 4997 }, { "value": { "type": "string", "value": "staging" }, "count": 3 }] },
      { "nulls": 0, "distinct": 2, "distinct_capped": false, "values": [{ "value": { "type": "string", "value": "nginx" }, "count": 4854 }, { "value": { "type": "string", "value": "sshd" }, "count": 146 }] },
      { "nulls": 0, "distinct": 4, "distinct_capped": false, "values": [{ "value": { "type": "string", "value": "web-1" }, "count": 2600 }, { "value": { "type": "string", "value": "web-2" }, "count": 2251 }, { "value": { "type": "string", "value": "bastion" }, "count": 146 }, { "value": { "type": "string", "value": "stg-web-1" }, "count": 3 }] },
      { "nulls": 0, "distinct": 6, "distinct_capped": true },
      { "nulls": 146, "distinct": 2, "distinct_capped": false, "values": [{ "value": { "type": "string", "value": "10.0.4.17" }, "count": 4851 }, { "value": { "type": "string", "value": "10.0.0.2" }, "count": 3 }] },
      { "nulls": 0, "distinct": 6, "distinct_capped": true },
      { "nulls": 0, "distinct": 3, "distinct_capped": false, "values": [{ "value": { "type": "integer", "value": "6950" }, "count": 4851 }, { "value": { "type": "integer", "value": "252" }, "count": 146 }, { "value": { "type": "integer", "value": "12" }, "count": 3 }] },
      { "nulls": 0, "distinct": 3, "distinct_capped": false, "values": [{ "value": { "type": "string", "value": "2026-10-22T10:00:03.118220Z" }, "count": 4851 }, { "value": { "type": "string", "value": "2026-10-22T14:12:40.553001Z" }, "count": 146 }, { "value": { "type": "string", "value": "2026-10-23T08:15:22.700412Z" }, "count": 3 }] },
      { "nulls": 0, "distinct": 3, "distinct_capped": false, "values": [{ "value": { "type": "string", "value": "2026-10-23T09:59:58.402113Z" }, "count": 4851 }, { "value": { "type": "string", "value": "2026-10-23T09:41:07.019284Z" }, "count": 146 }, { "value": { "type": "string", "value": "2026-10-23T08:15:24.981005Z" }, "count": 3 }] }
    ],
    "format_version": 1,
    "kind": "sightings",
    "correlation": {
      "kind": "sightings",
      "literal": "10.0.4.17",
      "matches_total": 7214,
      "captured": 5000,
      "attribution_fields": ["remote_addr", "src_ip"],
      "groups": [
        { "env": "prod", "service": "nginx", "count": 6950, "first_seen": "2026-10-22T10:00:03.118220Z", "last_seen": "2026-10-23T09:59:58.402113Z" },
        { "env": "prod", "service": "sshd", "count": 252, "first_seen": "2026-10-22T14:12:40.553001Z", "last_seen": "2026-10-23T09:41:07.019284Z" },
        { "env": "staging", "service": "nginx", "count": 12, "first_seen": "2026-10-23T08:15:22.700412Z", "last_seen": "2026-10-23T08:15:24.981005Z" }
      ],
      "fields": [{ "field": "remote_addr", "rows": 4851 }],
      "fields_omitted": 0,
      "raw_only_rows": 3,
      "denominators": { "field_counts_over": 5000, "service_counts_over": 7214 },
      "follow_ups": [
        "\"10.0.4.17\" service=nginx",
        "\"10.0.4.17\"\n| timechart span=1h count() by service"
      ]
    }
  },
  "execution": { "started_at": "2026-10-23T10:00:00.000318Z", "duration_ms": 2904 }
}
```

The literal matched 7,214 events across three groups, and the capture kept the 5,000 most recent. Among those 5,000 rows, `remote_addr` matched 4,851 times, `src_ip` matched none, 146 `sshd` rows matched in `message` (so they are not raw-only even though `message` was not requested in `fields`), and 3 `staging` rows matched in `_raw` alone.

| Field | Type | Description |
|-------|------|-------------|
| `correlation.literal` | string | Searched literal. |
| `correlation.matches_total` | integer | Total matching events across the window. |
| `correlation.captured` | integer | Number of most recent matches stored in the capture. |
| `correlation.attribution_fields` | array | Validated `fields` from the request in request order. Omitted if `fields` was not sent. |
| `correlation.groups` | array | Exact per-(`env`, `service`) counts with `first_seen` and `last_seen`, sorted by count descending, then service and env ascending (`null` last). |
| `correlation.fields` | array | Attributed fields with at least one matching captured row (`field` and `rows`), sorted by `rows` descending, then name ascending (capped at 256). |
| `correlation.fields_omitted` | integer | Number of attributed fields omitted past the 256 cap. Always `0` when the request specifies `fields`. |
| `correlation.raw_only_rows` | integer | Captured matches where only `_raw` contained the literal, evaluated across all columns regardless of `fields`. |
| `correlation.denominators` | object | `field_counts_over` (`captured`) and `service_counts_over` (`matches_total`). |
| `correlation.follow_ups` | array | Up to two suggested DSL queries (busiest service filter and hourly `timechart` by service) without time bounds. Run them over `result.earliest` and `result.latest`. |
| `step_seq` | integer | Attached reads only: sequence number of the appended step. |
| `activity` | object | Attached reads with `seen_seq` only: entries changed by other keys since `seen_seq`. |

**Errors**

| Status | Code | When |
|--------|------|------|
| 400 | `bad_request` | `literal` is empty, contains NUL, or exceeds 1,024 bytes. Also returned when `fields` has more than 16 names, a name over 255 bytes, an invalid DSL field name, or case-folded duplicates, or on any [bounds](#bounds) error. |
| 400 | `bad_request` | `fields` includes `_raw`, `sighting_count`, `sighting_first`, or `sighting_last` in any letter case (`field "<name>" is reserved: attribution never counts `_raw` or the `sighting_count`, `sighting_first` and `sighting_last` columns the read writes`). |
| 400 | `result_too_large` | Matches exceed `max_result_rows`, groups exceed 5,000, or `correlation` exceeds 2 MiB. |

Every error from [correlation reads](#correlation-reads) and [attached captures](/reference/api/investigations/#attach-a-capture-to-an-investigation) also applies.

### Compare two windows

`POST /api/v1/results/compare` · Permission: `query`

Counts events matching one filter across a foreground window and a baseline window in a single query, ranks the resulting groups by rate change, and stores the ranked table as a `whole`-shape capture.

**Parameters**

| Name | In | Type | Required | Description |
|------|----|------|----------|-------------|
| `filter` | body | string | yes | DSL search terms such as `service=sshd "failed password"`. Must contain no pipe stages and no time clauses at any nesting depth. |
| `foreground` | body | object | yes | Target window matching a capture [`window`](#bounds). `{}` defaults to the last 15 minutes. |
| `baseline` | body | object | no | Comparison window in the same shape. Default: an equal-length window ending where `foreground` begins. |
| `group_by` | body | array | no | Up to 2 distinct field names. Default: none (one summary row for all matching events). |
| `min_count` | body | integer | no | Minimum event count required in at least one window to include a group. Default `1`. |
| `investigation` | body | object | no | Investigation attachment (`id`, plus optional `seen_seq` and `purpose`). See [attach a capture](/reference/api/investigations/#attach-a-capture-to-an-investigation). |

The request body and both window objects reject unknown fields.

Each window is half-open `[start, end)` and resolved using standard capture bounds. Windows may touch at an endpoint but cannot overlap. The capture covers their hull (from the earlier start to the later end), so the hull must fit `[capture] max_span_secs` and is what `source_max_bytes` measures.

`trawld` scans the hull once under a single hot-buffer snapshot and field-pin snapshot, labels each matching event by window, drops events outside both windows, and aggregates both counts together. Events ingested while the query runs are excluded from both windows.

Each captured row contains the `group_by` columns followed by these generated columns:

| Column | Type | Description |
|--------|------|-------------|
| `compare_foreground_count`, `compare_baseline_count` | integer | Matching event counts in each window. |
| `compare_foreground_rate`, `compare_baseline_rate` | float | Events per minute for each window (exact minutes for whole-minute windows, or `count * 60_000_000 / duration_us` otherwise). |
| `compare_rate_change` | float | `compare_foreground_rate - compare_baseline_rate`. |
| `compare_abs_rate_change` | float | Absolute value of `compare_rate_change`. |
| `compare_relative_change` | float | `compare_rate_change / compare_baseline_rate`, or `null` when `compare_baseline_count` is `0`. |
| `compare_status` | string | `new_in_foreground` when baseline count is `0`, `vanished` when foreground count is `0`, or `both` otherwise. |

Rows are ordered by `compare_abs_rate_change` descending, `compare_foreground_count` descending, `compare_baseline_count` descending, and then the `group_by` fields ascending. Every generated column starts with `compare_` so ordinary user fields such as `status` remain available for grouping. Passing any generated `compare_*` column in `group_by` is rejected.

**Request**

```json
{
  "filter": "service=sshd \"failed password\"",
  "foreground": { "earliest": "2026-10-23T09:00:00Z", "latest": "2026-10-23T10:00:00Z" },
  "group_by": ["user"],
  "min_count": 1
}
```

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" \
  -H "Content-Type: application/json" \
  --data-binary @request.json \
  "$TRAWL_URL/api/v1/results/compare"
```

**Response**

```json
{
  "result": {
    "id": "0d9e8f7a6b5c4d3e2f1a0b9c8d7e6f50",
    "query": "service=sshd \"failed password\"\n| let compare_side = case(_time >= \"2026-10-23T09:00:00.000000Z\" and _time < \"2026-10-23T10:00:00.000000Z\", \"foreground\", _time >= \"2026-10-23T08:00:00.000000Z\" and _time < \"2026-10-23T09:00:00.000000Z\", \"baseline\")\n| where isnotnull(compare_side)\n| let compare_fg = if(compare_side == \"foreground\", 1, 0), compare_bl = if(compare_side == \"baseline\", 1, 0)\n| stats sum(compare_fg) as compare_foreground_count, sum(compare_bl) as compare_baseline_count by user\n| where compare_foreground_count >= 1 or compare_baseline_count >= 1\n| let compare_foreground_rate = compare_foreground_count / 60, compare_baseline_rate = compare_baseline_count / 60, compare_rate_change = compare_foreground_rate - compare_baseline_rate, compare_abs_rate_change = abs(compare_rate_change), compare_relative_change = case(compare_baseline_count == 0, null, (compare_foreground_rate - compare_baseline_rate) / compare_baseline_rate), compare_status = case(compare_baseline_count == 0, \"new_in_foreground\", compare_foreground_count == 0, \"vanished\", \"both\")\n| sort -compare_abs_rate_change, -compare_foreground_count, -compare_baseline_count, user",
    "executed_query": "earliest=\"2026-10-23T08:00:00.000000Z\" latest=\"2026-10-23T10:00:00.000000Z\" service=sshd \"failed password\"\n| let compare_side = case(_time >= \"2026-10-23T09:00:00.000000Z\" and _time < \"2026-10-23T10:00:00.000000Z\", \"foreground\", _time >= \"2026-10-23T08:00:00.000000Z\" and _time < \"2026-10-23T09:00:00.000000Z\", \"baseline\")\n| where isnotnull(compare_side)\n| let compare_fg = if(compare_side == \"foreground\", 1, 0), compare_bl = if(compare_side == \"baseline\", 1, 0)\n| stats sum(compare_fg) as compare_foreground_count, sum(compare_bl) as compare_baseline_count by user\n| where compare_foreground_count >= 1 or compare_baseline_count >= 1\n| let compare_foreground_rate = compare_foreground_count / 60, compare_baseline_rate = compare_baseline_count / 60, compare_rate_change = compare_foreground_rate - compare_baseline_rate, compare_abs_rate_change = abs(compare_rate_change), compare_relative_change = case(compare_baseline_count == 0, null, (compare_foreground_rate - compare_baseline_rate) / compare_baseline_rate), compare_status = case(compare_baseline_count == 0, \"new_in_foreground\", compare_foreground_count == 0, \"vanished\", \"both\")\n| sort -compare_abs_rate_change, -compare_foreground_count, -compare_baseline_count, user",
    "source": "live",
    "shape": "whole",
    "earliest": "2026-10-23T08:00:00.000000Z",
    "latest": "2026-10-23T10:00:00.000000Z",
    "created_at": "2026-10-23T10:01:30.117602Z",
    "expires_at": "2026-10-23T10:16:30.117602Z",
    "state": "temporary",
    "columns": [
      { "name": "user", "type": "string", "stored_as": "native" },
      { "name": "compare_foreground_count", "type": "integer", "stored_as": "native" },
      { "name": "compare_baseline_count", "type": "integer", "stored_as": "native" },
      { "name": "compare_foreground_rate", "type": "float", "stored_as": "native" },
      { "name": "compare_baseline_rate", "type": "float", "stored_as": "native" },
      { "name": "compare_rate_change", "type": "float", "stored_as": "native" },
      { "name": "compare_abs_rate_change", "type": "float", "stored_as": "native" },
      { "name": "compare_relative_change", "type": "float", "stored_as": "native" },
      { "name": "compare_status", "type": "string", "stored_as": "native" }
    ],
    "captured_rows": 4,
    "total_rows": 4,
    "wire_bytes": 251,
    "file_bytes": 3418,
    "truncated": false,
    "column_facts": [
      { "nulls": 0, "distinct": 4, "distinct_capped": false, "values": [{ "value": { "type": "string", "value": "alice" }, "count": 1 }, { "value": { "type": "string", "value": "bob" }, "count": 1 }, { "value": { "type": "string", "value": "carol" }, "count": 1 }, { "value": { "type": "string", "value": "dave" }, "count": 1 }] },
      { "nulls": 0, "distinct": 4, "distinct_capped": false, "values": [{ "value": { "type": "integer", "value": "30" }, "count": 1 }, { "value": { "type": "integer", "value": "0" }, "count": 1 }, { "value": { "type": "integer", "value": "2" }, "count": 1 }, { "value": { "type": "integer", "value": "5" }, "count": 1 }] },
      { "nulls": 0, "distinct": 4, "distinct_capped": false, "values": [{ "value": { "type": "integer", "value": "6" }, "count": 1 }, { "value": { "type": "integer", "value": "3" }, "count": 1 }, { "value": { "type": "integer", "value": "0" }, "count": 1 }, { "value": { "type": "integer", "value": "5" }, "count": 1 }] },
      { "nulls": 0, "distinct": 4, "distinct_capped": false, "values": [{ "value": { "type": "float", "value": 0.5 }, "count": 1 }, { "value": { "type": "float", "value": 0.0 }, "count": 1 }, { "value": { "type": "float", "value": 0.03333333333333333 }, "count": 1 }, { "value": { "type": "float", "value": 0.08333333333333333 }, "count": 1 }] },
      { "nulls": 0, "distinct": 4, "distinct_capped": false, "values": [{ "value": { "type": "float", "value": 0.1 }, "count": 1 }, { "value": { "type": "float", "value": 0.05 }, "count": 1 }, { "value": { "type": "float", "value": 0.0 }, "count": 1 }, { "value": { "type": "float", "value": 0.08333333333333333 }, "count": 1 }] },
      { "nulls": 0, "distinct": 4, "distinct_capped": false, "values": [{ "value": { "type": "float", "value": 0.4 }, "count": 1 }, { "value": { "type": "float", "value": -0.05 }, "count": 1 }, { "value": { "type": "float", "value": 0.03333333333333333 }, "count": 1 }, { "value": { "type": "float", "value": 0.0 }, "count": 1 }] },
      { "nulls": 0, "distinct": 4, "distinct_capped": false, "values": [{ "value": { "type": "float", "value": 0.4 }, "count": 1 }, { "value": { "type": "float", "value": 0.05 }, "count": 1 }, { "value": { "type": "float", "value": 0.03333333333333333 }, "count": 1 }, { "value": { "type": "float", "value": 0.0 }, "count": 1 }] },
      { "nulls": 1, "distinct": 3, "distinct_capped": false, "values": [{ "value": { "type": "float", "value": 4.0 }, "count": 1 }, { "value": { "type": "float", "value": -1.0 }, "count": 1 }, { "value": { "type": "float", "value": 0.0 }, "count": 1 }] },
      { "nulls": 0, "distinct": 3, "distinct_capped": false, "values": [{ "value": { "type": "string", "value": "both" }, "count": 2 }, { "value": { "type": "string", "value": "new_in_foreground" }, "count": 1 }, { "value": { "type": "string", "value": "vanished" }, "count": 1 }] }
    ],
    "format_version": 1,
    "kind": "compare",
    "correlation": {
      "kind": "compare",
      "foreground": { "start": "2026-10-23T09:00:00.000000Z", "end": "2026-10-23T10:00:00.000000Z", "duration_ms": 3600000 },
      "baseline": { "start": "2026-10-23T08:00:00.000000Z", "end": "2026-10-23T09:00:00.000000Z", "duration_ms": 3600000 },
      "group_by": ["user"],
      "min_count": 1,
      "rate_unit": "per_minute",
      "rows_ranked": 4,
      "warnings": []
    }
  },
  "execution": { "started_at": "2026-10-23T10:01:30.034771Z", "duration_ms": 82 }
}
```

With `baseline` omitted, `trawld` compared against the preceding hour. Reading the capture page returns the four users in rank order: `alice` (30 vs. 6), `dave` (0 vs. 3, `vanished`), `carol` (2 vs. 0, `new_in_foreground`), and `bob` (5 vs. 5).

| Field | Type | Description |
|-------|------|-------------|
| `correlation.foreground`, `correlation.baseline` | object | Resolved windows with inclusive `start`, exclusive `end`, and `duration_ms`. |
| `correlation.group_by` | array | Grouping field names. |
| `correlation.min_count` | integer | Applied minimum count threshold. |
| `correlation.rate_unit` | string | Always `per_minute`. |
| `correlation.rows_ranked` | integer | Number of ranked groups stored as captured rows (at most 5,000). |
| `correlation.warnings` | array | Up to four completeness warnings, each with `code`, `message`, and `field`. |
| `step_seq` | integer | Attached reads only: sequence number of the appended step. |
| `activity` | object | Attached reads with `seen_seq` only: entries changed by other keys since `seen_seq`. |

**Completeness warnings**

Warnings indicate conditions where counts may be incomplete, though an empty array does not guarantee completeness:

- **`retention_reach` (`field: null`).** Emitted at most once per window when the window starts earlier than the oldest retained partition day for any selected environment (the environment in `filter`, or all environments on disk). It lists up to 8 affected environments alphabetically with their oldest retained day and checks up to 1,024 selected environments (adding a truncation notice if more exist). Because storage partitions by write date rather than event `_time`, data after that day is not guaranteed complete.
- **`degraded_pin` (`field: "<group_by field>"`).** Emitted when a grouping field has a [degraded pin](/reference/api/schema/#acknowledge-a-degraded-pin), meaning shelved values were counted under `null`. Read from the cached schema refresh state.

For the retention check, a missing data directory or environment directory under an existing parent is treated as an empty fresh start and raises no warning. Any other directory listing failure (including a broken symlink) rejects the compare request with `503 service_unavailable` (`environment listing failed`).

**Errors**

| Status | Code | When |
|--------|------|------|
| 400 | `bad_request` | `group_by` has more than 2 fields, a field over 255 bytes, or case-folded duplicates, or a window violates bounds (including a hull exceeding `max_span_secs`). |
| 400 | `windows_overlap` | Foreground and baseline windows overlap. The message prints both intervals as `[start, end)`. |
| 400 | `correlation_invalid` | `filter` fails to parse, contains a pipe stage or time clause, or fails round-trip verification (such as a glob containing a quote). Also returned when a `group_by` field is invalid or collides with a generated column, or when `min_count` exceeds `9223372036854775807`. |
| 400 | `result_too_large` | Output produced more than 5,000 ranked groups. Raise `min_count` or drop a grouping field. |
| 503 | `service_unavailable` | Environment directories could not be listed for the retention check (`environment listing failed`). |

Every error from [correlation reads](#correlation-reads) and [attached captures](/reference/api/investigations/#attach-a-capture-to-an-investigation) also applies.
