---
title: Query, stream, and ingest API
description: Run and validate DSL queries, export files, stream live events, ingest logs, preview ingest parsing, cancel active queries, and manage query history.
---

Run and validate DSL queries, export result files, stream live events, ingest logs, preview ingest parsing, control active queries, and manage query history under `/api/v1`. See [HTTP API overview](/reference/api/#conventions) for authentication, shared error codes, result column encoding, and rate limits.

## Query

### Run a query

`POST /api/v1/query` · Permission: `query`

Runs a DSL query and returns one page of rows. A query starting with `from saved` reads a stored report run instead of the corpus. Unknown fields in the request body are ignored.

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| `query` | body | string | yes | The DSL query |
| `limit` | body | integer | no | Rows per page. Default and cap: `[server] max_result_rows` (`100000`). |
| `offset` | body | integer | no | Rows to skip. Default `0`. `offset + limit` cannot exceed `max_result_rows`. |
| `histogram` | body | boolean | no | Set `true` to count the entire result by `_time`. Default `false`. See [Histogram](#histogram). |

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" -H "Content-Type: application/json" \
  --data-binary @- "$TRAWL_URL/api/v1/query" <<'EOF'
{
  "query": "_severity>=error last=1h | stats count(), max(bytes) as bytes by service"
}
EOF
```

**Response**

```json
{
  "columns": [
    { "name": "service", "type": "string" },
    { "name": "count", "type": "integer" },
    { "name": "bytes", "type": "integer" }
  ],
  "rows": [["nginx", "12", "18446744073709551615"], ["api", "3", "9007199254740993"]],
  "execution": { "started_at": "2026-09-15T12:34:56.123Z", "duration_ms": 80 },
  "pagination": { "limit": 100000, "offset": 0, "returned": 2, "total": 2 },
  "degraded_fields": ["duration"],
  "severity_columns": ["sev"]
}
```

| Field | Type | Description |
| --- | --- | --- |
| `columns` | array | Columns in result order, each with `name` and `type`. See [Result columns](/reference/api/#result-columns). |
| `rows` | array | One array per row, with cells encoded under each column's type |
| `pagination` | object | `limit`, `offset`, `returned`, and `total` for this page |
| `pagination.total` | integer | Rows produced before slicing the page. Compare with `returned` to detect partial pages. |
| `execution` | object | Execution metadata, present on every successful server query response including zero-row results |
| `execution.started_at` | string | Server start timestamp in RFC 3339 UTC with a `Z` suffix |
| `execution.duration_ms` | integer | Server-measured duration in milliseconds (`0` is valid) |
| `degraded_fields` | array | Fields bound by the query whose pin is degraded, including filtered fields projected away later. Omitted when empty. Stale by at most `schema_cache_ttl_secs`. |
| `severity_columns` | array | Result columns other than `_severity` containing OTel severity numbers. Omitted when empty. |
| `histogram` | object | Whole-result `_time` bucket counts. Present only when `histogram` is `true` and the query does not aggregate. |

`trawld` records `execution.started_at` alongside its monotonic timer. `duration_ms` covers admission and execution, excluding history persistence, response serialization, and network transit. Each page request records its own execution metadata.

#### Histogram

Setting `histogram` to `true` counts every row in the result by `_time` after the final stage and before slicing the page, so the histogram covers rows beyond the current page. Each page request re-executes the query and builds its own histogram. Relative ranges such as `last=1h` advance with the clock, so consecutive pages can produce different totals even if no new events arrive.

Aggregating queries (`stats`, `timechart`, `top`, `rare`, or `pivot`) and error responses omit `histogram`. All other responses include `histogram` with `state` set to `ready` or `unavailable`.

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" -H "Content-Type: application/json" \
  --data-binary @- "$TRAWL_URL/api/v1/query" <<'EOF'
{
  "query": "service=api last=1h",
  "limit": 2,
  "histogram": true
}
EOF
```

```json
{
  "columns": [
    { "name": "_time", "type": "timestamp" },
    { "name": "_severity", "type": "integer" },
    { "name": "message", "type": "string" }
  ],
  "rows": [
    ["2026-09-15T12:34:55.000000Z", "9", "GET /health 200"],
    ["2026-09-15T12:34:50.000000Z", "9", "GET /health 200"]
  ],
  "execution": { "started_at": "2026-09-15T12:35:00.120Z", "duration_ms": 41 },
  "pagination": { "limit": 2, "offset": 0, "returned": 2, "total": 6 },
  "histogram": {
    "state": "ready",
    "start": "2026-09-15T11:40:00.000000Z",
    "end": "2026-09-15T12:34:55.000032Z",
    "buckets": [
      { "events": 1, "errors": 1 }, { "events": 1, "errors": 1 }, { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 },
      { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 },
      { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 },
      { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 },
      { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 }, { "events": 1, "errors": 0 },
      { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 },
      { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 },
      { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 },
      { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 }, { "events": 1, "errors": 0 }, { "events": 0, "errors": 0 },
      { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 },
      { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 },
      { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 }, { "events": 0, "errors": 0 }, { "events": 2, "errors": 0 }
    ],
    "undated": 0,
    "severity": true,
    "kept_some": false
  }
}
```

In this response, the page contains only the two latest events while the histogram counts all six, including two earlier errors outside the page.

A `ready` histogram contains these fields:

| Field | Type | Description |
| --- | --- | --- |
| `state` | string | `ready` |
| `start` | string | Earliest usable `_time` in the result (UTC timestamp cell), independent of row order |
| `end` | string | `start` plus 48 bucket widths, strictly later than the latest usable `_time` |
| `buckets` | array | Exactly 48 buckets, oldest first. Bucket `i` covers `[start + i * width, start + (i + 1) * width)` in microseconds. |
| `buckets[].events` | integer | Rows in the bucket, encoded as a JSON number |
| `buckets[].errors` | integer | Rows in the bucket with integer `_severity` of 17 or higher (`error`, `fatal`, and their numbered forms). Never exceeds `events`. |
| `undated` | integer | Rows without a usable `_time` (null, `infinity`, `-infinity`, or within 1,000,032 microseconds of `infinity`) |
| `severity` | boolean | `false` when the result has no `_severity` column (all `errors` counts are then `0`) |
| `kept_some` | boolean | `true` when the query includes `head`, `limit`, `tail`, or `dedup`, meaning the histogram counts only rows retained by that stage |

Bucket width equals `max(latest - earliest + 1 µs, 1 s) / 48`, rounded up (minimum 20,834 microseconds), placing every usable `_time` in exactly one bucket. Across all 48 buckets, the sum of `events` plus `undated` equals `pagination.total`.

An `unavailable` histogram sets `state` to `unavailable` and includes `reason`, for example `{"state": "unavailable", "reason": "sample"}`. When multiple reasons apply, the first match in this table wins:

| `reason` | When |
| --- | --- |
| `stored_result` | The query reads a stored report run with `from saved`. Its rows are not raw events, so `trawld` does not histogram them. |
| `sample` | The query includes a `sample` stage, so the result is not the full set of matching events. |
| `no_time_column` | The result has no `_time` column of type `timestamp`, for example after `fields host`. |
| `no_usable_time` | The result has a `_time` column of type `timestamp`, but no row has a usable `_time` (including zero-row results). |

**Errors**

| Status | Code | When |
| --- | --- | --- |
| 400 | `parse_error` | The DSL does not parse |
| 400 | `validation_error` | Unknown function, wrong argument count, invalid literal, or pipeline over expression budget or stage cap |
| 400 | `bad_request` | `offset + limit` exceeds `max_result_rows` |
| 400 | `result_too_large` | Result exceeded `max_result_rows`, or an aggregation after a Rust stage such as `extract kv` hit its group, distinct-value, or exact-value cap |
| 400 | `execution_error` | A result cell contains an integer outside the signed and unsigned 64-bit range. The message identifies the column. |
| 404 | `not_found` | A `from saved` stage references a saved query the key does not own, or one with no successful run |
| 409 | `bad_request` | A `from saved` stage selects a run that has columns but no Parquet file. The message identifies the run route. |
| 500 | `execution_error` | DuckDB failed or the query was canceled |
| 503 | `query_resource_exhausted` | The query exceeded memory, spill, regex, or preparation budgets. See [Query resource exhausted](/reference/api/#query-resource-exhausted). |
| 503 | `service_unavailable` | The deadline expired before the query started, a cold file moved during the read (retry), or a cancel arrived before start (do not retry). Also returned with `recent events could not be read for this query` if building the hot-buffer snapshot failed. |
| 503 | `corpus_recovering` | The corpus is unsettled. See [Corpus recovering](/reference/api/#corpus-recovering). |
| 504 | `timeout` | The deadline expired after execution started |

### Validate a query

`POST /api/v1/validate` · Permission: `validate`

Parses and checks a DSL query without executing it. Validation verifies syntax, function names, argument counts, literal arguments, and expression budgets. It does not check field names against the schema or whether every execution lane supports the query.

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| `query` | body | string | yes | The DSL query |

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" -H "Content-Type: application/json" \
  --data-binary @- "$TRAWL_URL/api/v1/validate" <<'EOF'
{
  "query": "_severity>=error | stats count() by host"
}
EOF
```

**Response**

```json
{ "valid": true, "errors": [], "formatted": "_severity>=error\n| stats count() by host" }
```

If a valid query cannot be formatted, `formatted` is omitted and `format_error` explains why:

```json
{
  "valid": true,
  "errors": [],
  "format_error": {
    "kind": "too_long",
    "message": "the formatted query would be 80002 bytes, over the 65536-byte query limit"
  }
}
```

| Field | Type | Description |
| --- | --- | --- |
| `valid` | boolean | Whether the query parsed and passed semantic checks |
| `errors` | array | Error details using the error envelope `details` shape. Empty when valid. |
| `formatted` | string | Canonically formatted query, verified to parse back identically. Present only when valid and `format_error` is absent. |
| `format_error` | object | Reason formatting failed for a valid query. Omitted otherwise. |
| `format_error.kind` | string | `too_long` (formatted output exceeds the 65,536-byte limit) or `unfaithful` (formatter could not produce equivalent text) |
| `format_error.message` | string | Human-readable reason |

Invalid queries still return HTTP 200 with `valid: false` rather than HTTP 400. A formatting failure does not make the query invalid and never appears in `errors`.

### Export query results

`POST /api/v1/export` · Permission: `export`

Runs a query and downloads matching rows as a file with UTC timestamps. The row cap is `[server] max_export_rows` (`1000000`) instead of `max_result_rows`. `trawld` silently drops rows beyond the cap rather than rejecting the export.

Exports are tracked alongside queries:

- While running, exports appear in [`GET /api/v1/queries`](#active-recent-and-retained-work) for any key with `query`.
- The submitting key can [cancel an export](#cancel-a-running-query) if it has `query_cancel`, and any `server_manage` key can cancel any export.
- Valid exports increment `total_queries` in [server stats](/reference/api/operations/#server-stats) and `trawl_queries_total` under `success`, `error`, or `timeout`. Requests rejected for an invalid `format` or malformed body are not counted.
- Successful exports write one [query history](#query-history) entry with `row_count` set to the number of exported data rows (excluding any CSV header). If writing history fails or misses the deadline, the file download still succeeds.

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| `format` | query | string | no | `csv`, `json`, or `parquet`. Default `csv`. |
| `query` | body | string | yes | The DSL query |
| `limit` | body | integer | no | Row cap. Default and maximum: `max_export_rows`. |

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" -H "Content-Type: application/json" \
  --data-binary @- -o export.csv "$TRAWL_URL/api/v1/export?format=csv" <<'EOF'
{
  "query": "last=24h | stats count() by service"
}
EOF
```

**Response**

The response body is the exported file, identified by these headers:

| `format` | `Content-Type` | `Content-Disposition` |
| --- | --- | --- |
| `csv` | `text/csv; charset=utf-8` | `attachment; filename="export.csv"` |
| `json` | `application/x-ndjson` | `attachment; filename="export.ndjson"` |
| `parquet` | `application/vnd.apache.parquet` | `attachment; filename="export.parquet"` |

Export files use format-native conventions rather than the JSON [result column](/reference/api/#result-columns) wire format:

- `json` writes newline-delimited JSON objects. Integers are full-precision JSON numbers, non-finite floats are `null`, and timestamps are RFC 3339 strings.
- `csv` writes every cell as text, preserving full integer precision.
- `parquet` preserves DuckDB column types. Stored `BIGINT` values past 2^53 export accurately. DuckDB writes `HUGEINT` columns (such as integer `sum` results) as `DOUBLE`, which is exact only up to 2^53.

**Errors**

| Status | Code | When |
| --- | --- | --- |
| 400 | `parse_error` | The DSL does not parse |
| 400 | `validation_error` | Semantic check failed |
| 400 | `result_too_large` | An `extract kv` pipeline read more than `max_export_rows` input rows, or its aggregation hit its group, distinct-value, or exact-value cap |
| 400 | `bad_request` | `format` is not `csv`, `json`, or `parquet` |
| 500 | `execution_error` | DuckDB failed |
| 503 | `query_resource_exhausted` | The export exceeded memory, spill, regex, or preparation budgets. See [Query resource exhausted](/reference/api/#query-resource-exhausted). |
| 503 | `service_unavailable` | The deadline expired or a cancel arrived before execution started, or building the hot-buffer snapshot failed (`recent events could not be read for this query`) |
| 503 | `corpus_recovering` | The corpus is unsettled. See [Corpus recovering](/reference/api/#corpus-recovering). |
| 504 | `timeout` | The deadline expired after execution started |

## Stream

### Stream live events

`GET /api/v1/stream` · Permission: `stream`

Opens a Server-Sent Events (SSE) stream matching incoming events in memory against the event bus before compaction. `trawld` snapshots catalog pins when the stream opens, so repins take effect only after reconnecting. The stream closes automatically when a bounded pipeline completes, such as after `| limit 10`.

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| `query` | query | string | yes | URL-encoded DSL query |

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" -N \
  "$TRAWL_URL/api/v1/stream?query=service%3Dnginx"
```

**Response**

```text
event: data
data: {"columns":[{"name":"_time","type":"timestamp"},{"name":"message","type":"string"},{"name":"service","type":"string"},{"name":"status","type":"integer"}],"rows":[["2026-10-22T12:00:00.000000Z","GET /","nginx","200"]]}

event: lagged
data: {"missed": 40}
```

| Event | Payload | When |
| --- | --- | --- |
| `data` | Single-row result: `{"columns": [...], "rows": [[...]]}` | Each matching event for a non-aggregating pipeline |
| `snapshot` | Full result plus optional `capped`: `{"columns": [...], "rows": [...], "capped": [...]}` | For an aggregating pipeline, every 500 ms or 100 matching events (whichever comes first) when new events arrived |
| `lagged` | `{"missed": n}` | Subscriber fell behind the event bus and skipped `n` ingest batches (exact skipped event count is unknown) |

Both `data` and `snapshot` frames use [result column](/reference/api/#result-columns) encoding. Columns in a `data` frame appear in byte order of field name (so `_time` precedes `host`), and every frame includes its own column list because event schemas vary. `_time` and `_ingested` are `timestamp`, and fields pinned to `BIGINT`, `DOUBLE`, `BOOLEAN`, or `TIMESTAMP` convert to their pinned type (so a pinned `BIGINT` arrives as an `integer` decimal string). Other fields take the type of their value, and `timechart` snapshots encode the `_time` bucket as `timestamp`.

Clients must treat any frame that fails to decode under its column types as a parse error. If `trawld` cannot encode a frame, it drops the frame and logs `stream_frame_unencodable`.

Example `data` frame:

```json
{"columns":[{"name":"_time","type":"timestamp"},{"name":"message","type":"string"},{"name":"service","type":"string"},{"name":"status","type":"integer"}],"rows":[["2026-10-22T12:00:00.000000Z","GET /","nginx","200"]]}
```

Each `snapshot` replaces the entire previous result. Live aggregations stop admitting input at three caps and include `capped` listing every cap that dropped input since the stream opened:

```json
{"columns":[{"name":"host","type":"string"},{"name":"count","type":"integer"}],"rows":[["web-01","12"]],"capped":[{"cap":"groups","limit":10000}]}
```

| `cap` | Limit | Input dropped |
| --- | --- | --- |
| `groups` | 10,000 | New groups once the limit is reached (`timechart` counts groups per bucket) |
| `distinct_values` | 10,000 | Unseen values for `dc()` or `values()` within one group |
| `exact_values` | 100,000 | Numeric values for `median` or percentile functions within one group |

Reaching a cap without dropping input keeps `capped` omitted. Once a cap drops input, every subsequent snapshot on that stream continues to report it until a new stream opens. `top`, `rare`, and the number of `timechart` buckets have no cap. Batch queries running `extract kv` use the same aggregation caps but reject the query with 400 `result_too_large` instead of returning partial results.

**Errors**

| Status | Code | When |
| --- | --- | --- |
| 400 | `parse_error` | The DSL does not parse |
| 400 | `validation_error` | Semantic check failed |
| 400 | `bad_request` | The filter or pipeline cannot run live, or ingest is disabled on this node |
| 429 | `too_many_streams` | `[server] max_sse_connections` (`32`) streams are already open |

## Ingest

### Ingest events

`POST /api/v1/ingest` · Permission: `ingest`

Accepts a batch of events and writes them to the WAL. Send either a JSON array of event objects or newline-delimited JSON with one object per line. `trawld` detects the format from the first non-whitespace byte. This route exists only when `[ingest] enabled` is `true`. Otherwise, `trawld` returns 404 with an empty body.

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| body | body | array or ndjson | yes | Event objects. See [event contract](/reference/events/) for envelope derivation, repairs, and rejection rules. |
| `Content-Encoding` | header | string | no | Set `gzip` for a compressed body |

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" -H "Content-Type: application/json" \
  --data-binary @- "$TRAWL_URL/api/v1/ingest" <<'EOF'
[
  {"timestamp": "2026-09-11T08:00:00Z", "service": "myapp", "level": "info", "message": "started"},
  {"message": "no service here"}
]
EOF
```

**Response**

```json
{ "accepted": 1, "rejected": 1, "errors": [{ "index": 1, "reason": "missing_service", "message": "missing 'service' field" }] }
```

| Field | Type | Description |
| --- | --- | --- |
| `accepted` | integer | Events written to the WAL |
| `rejected` | integer | Rejected events. Omitted when `0`. |
| `errors` | array | One entry per rejected event. Omitted when empty. |
| `errors[].index` | integer | Zero-based array index or zero-based line number (including blank lines) |
| `errors[].reason` | string | Rejection code from [Rejection reasons](/reference/events/#rejection-reasons), matching the `reason` label on `trawl_ingest_events_rejected_total` |
| `errors[].message` | string | Description of the rejection, which may quote event values such as a disallowed environment |

One rejected event does not stop valid siblings, and automatic repairs do not change `accepted` or `rejected`. Any body whose first non-whitespace byte is not `[` is parsed as newline-delimited JSON, so a single JSON object is accepted and a malformed line counts as one rejected event while still returning HTTP 200. Senders that inspect only HTTP status codes, such as Vector, will not observe partial rejections. Monitor [Ingest events rejected](/operate/operational-alerts/#ingest-events-rejected) and verify senders with [Collect logs](/operate/ingestion/).

#### WAL durability and partial failures

`trawld` writes one WAL file per environment and service group in the request. A stage, marker, or link error fails only its own group, whereas failing to create or fsync an environment directory or the WAL root rejects every group in that environment without affecting other environments.

If any group fails to persist, `trawld` publishes the acknowledged groups and returns 500 `internal_error` with no filesystem details. Failed groups increment `trawl_ingest_events_rejected_total{reason="wal_failure"}`. Because partial publication or an unwithdrawn WAL file can remain visible to compaction, retrying the entire request may duplicate already-acknowledged groups. Persistence errors do not imply permanent loss, so senders can retry safely if at-least-once delivery is acceptable.

#### Hot-buffer admission

Before writing to the WAL, `trawld` reserves hot-buffer capacity across all groups in the request. HTTP senders may occupy up to 15/16 of `[ingest] hot_buffer_max_events` and `[ingest] hot_buffer_max_bytes` (measured in serialized ndjson bytes):

- A request exceeding 15/16 of either cap always returns 413 `ingest_batch_too_large` with no `Retry-After`, even when the buffer is empty.
- A request that fits the 15/16 share but not current free space returns 503 `hot_buffer_full` with `Retry-After` set to `[ingest] compaction_interval_secs`. Space frees only when compaction drains the buffer.
- Rejected admission requests write nothing, so retrying them never duplicates events. Valid events in parsed rejections increment `trawl_ingest_events_rejected_total` under the matching code.

When the hot buffer has zero free space, `trawld` returns 503 `hot_buffer_full` before decompressing or parsing the body (so an oversized batch receives 503 until space opens, then 413). If either `hot_buffer_max_events` or `hot_buffer_max_bytes` is `0` or `1`, HTTP has a zero share and every request returns 413 `ingest_batch_too_large` before reading the body.

**Errors**

| Status | Code | When |
| --- | --- | --- |
| 400 | `ingest_error` | Empty body, invalid UTF-8, invalid or empty JSON array, or corrupted gzip stream |
| 404 | none | `[ingest] enabled` is `false` on this node (empty body) |
| 413 | `request_too_large` | Compressed or raw body exceeds `[ingest] max_body_bytes` |
| 413 | `ingest_error` | Gzip body decodes past `[ingest] max_body_bytes`. No `Retry-After`. Send smaller batches. |
| 413 | `ingest_batch_too_large` | Request exceeds 15/16 of `hot_buffer_max_events` or `hot_buffer_max_bytes`, or a cap is `0` or `1`. No `Retry-After`. Split the batch. |
| 429 | `rate_limited` | The key's ingest rate bucket is empty |
| 500 | `internal_error` | One or more WAL groups failed to write. Other groups may have been accepted. |
| 503 | `hot_buffer_full` | Hot buffer lacks space. `Retry-After` gives `[ingest] compaction_interval_secs`. Nothing was written. |

### Preview ingest

`POST /api/v1/ingest/preview` · Permission: `server_manage`

Runs a sample through the same parse and canonicalization pipeline as [`/api/v1/ingest`](#ingest-events) and returns what each event would become without storing, counting, or logging it. This route covers only the HTTP producer, exists only when `[ingest] enabled` is `true` (otherwise returning 404 with an empty body), uses the interactive rate bucket and `[server] max_request_body_bytes`, and adds `Cache-Control: no-store` to every response including errors. See [ingest preview](/operate/ingestion/#ingest-preview) for scope limits.

`trawld` evaluates checks in strict order and closes the connection without reading the body if an early check fails:

1. Concurrent request limit (`503 request_limit_reached`).
2. Authentication (`401 auth_error` or `503 service_unavailable`) and any valid `trawl` grant (`403 forbidden`).
3. Interactive rate limit (`429 rate_limited`) and `server_manage` permission (`403 forbidden`).
4. Request body size (`413 request_too_large`).
5. `Content-Encoding` (`415 unsupported_encoding`), query parameters (`400 bad_request`), and sample parsing (`400 ingest_error` or `413 preview_too_large`).

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| body | body | array or ndjson | yes | Same format as `/api/v1/ingest`, up to 500 events. Non-blank invalid JSON lines count toward 500, while blank lines do not. |
| `peer_ip` | query | string | no | Simulated sender IPv4 or IPv6 address (IPv4-mapped IPv6 addresses normalize to IPv4). Default `192.0.2.1`. Checked against `[ingest] trusted_relays`. |
| `Content-Encoding` | header | string | no | Omitted or `identity` (case-insensitive). Any other value, including lists such as `identity, gzip`, returns 415. |

**Request**

```bash
printf '%s\n' \
  '{"Level":"warn","message":"disk 91% full","service":"myapp","timestamp":"2026-10-01T08:00:00Z"}' \
  '{"message":"no service here"}' |
  curl --fail-with-body --config "$TRAWL_CURL_CONFIG" -H "Content-Type: application/x-ndjson" \
    --data-binary @- "$TRAWL_URL/api/v1/ingest/preview"
```

**Response**

```json
{
  "producer": "http",
  "peer": {
    "ip": "192.0.2.1",
    "given": false,
    "trusted_relay": false
  },
  "arrival": "2026-10-02T23:14:01.881449Z",
  "derivation": {
    "time_from": [
      "_time",
      "timestamp",
      "@timestamp"
    ],
    "severity_from": [
      {
        "field": "severity",
        "dialect": "otel"
      },
      {
        "field": "severity_text",
        "dialect": "otel"
      },
      {
        "field": "level",
        "dialect": "otel"
      }
    ]
  },
  "accepted": 1,
  "rejected": 1,
  "events": [
    {
      "outcome": "accepted",
      "index": 0,
      "input": {
        "Level": "warn",
        "message": "disk 91% full",
        "service": "myapp",
        "timestamp": "2026-10-01T08:00:00Z"
      },
      "event": {
        "_ingested": "2026-10-02T23:14:01.881449Z",
        "_producer": "http",
        "_raw": "{\"Level\":\"warn\",\"message\":\"disk 91% full\",\"service\":\"myapp\",\"timestamp\":\"2026-10-01T08:00:00Z\"}",
        "_repairs": "field.name_case_folded,env.defaulted,host.from_peer",
        "_severity": 13,
        "_time": "2026-10-01T08:00:00.000000Z",
        "env": "prod",
        "host": "192.0.2.1",
        "level": "warn",
        "message": "disk 91% full",
        "service": "myapp",
        "timestamp": "2026-10-01T08:00:00Z"
      },
      "repairs": [
        "field.name_case_folded",
        "env.defaulted",
        "host.from_peer"
      ],
      "lineage": {
        "time": {
          "from": "field",
          "field": "timestamp"
        },
        "severity": {
          "from": "field",
          "field": "level",
          "skipped_unmappable": []
        },
        "fields": [
          {
            "field": "Level",
            "change": "renamed",
            "to": "level",
            "code": "field.name_case_folded"
          }
        ]
      },
      "host_depends_on_sender": true
    },
    {
      "outcome": "rejected",
      "index": 1,
      "input": {
        "message": "no service here"
      },
      "reason": "missing_service",
      "message": "missing 'service' field",
      "host_depends_on_sender": true
    }
  ]
}
```

| Field | Type | Description |
| --- | --- | --- |
| `producer` | string | Always `http` |
| `peer.ip` | string | Normalized `peer_ip` or default `192.0.2.1` |
| `peer.given` | boolean | `true` when the request provided `peer_ip` |
| `peer.trusted_relay` | boolean | `true` when `peer.ip` matches `[ingest] trusted_relays` (making a missing `host` a rejection instead of a peer fill) |
| `arrival` | string | Shared arrival timestamp for the sample in RFC 3339 UTC with microseconds (used for `_ingested` and missing `_time`) |
| `derivation.time_from` | array | Ordered fields inspected for `_time` (first present field wins) |
| `derivation.severity_from` | array | Ordered `{field, dialect}` pairs inspected for `_severity` (first mappable field wins) |
| `accepted` | integer | Accepted event count |
| `rejected` | integer | Rejected event count, including invalid JSON lines |
| `events` | array | One entry per non-blank input item in order. Empty for a whitespace-only body. |

Each entry in `events` has `outcome` set to `accepted` or `rejected`:

| Field | Outcome | Type | Description |
| --- | --- | --- | --- |
| `index` | both | integer | Zero-based position matching `errors[].index` on [ingest](#ingest-events) |
| `input` | both | any | Parsed JSON input. Omitted for invalid JSON, and present for non-object values including `null`. |
| `event` | `accepted` | object | Canonical event as `trawld` would store it, including `_ingested` |
| `repairs` | `accepted` | array | Applied [repair codes](/reference/events/#repair-codes) in order, matching `_repairs` |
| `lineage.time` | `accepted` | object | `{"from": "field", "field": F}` or `{"from": "arrival"}` (with optional `unparseable` or `ahead_of_arrival` naming the rejected source field) |
| `lineage.severity` | `accepted` | object | `{"from": "field", "field": F, "skipped_unmappable": [...]}` when mapped, `{"from": "missing"}` when absent, or `{"from": "unmapped", "sources": [...]}` when present sources failed to map |
| `lineage.fields` | `accepted` | array | Ordered field transformations: `field`, `change` (`renamed`, `dropped`, `truncated`, or `stringified`), `to` for renames, and `code` for repairs (stringified values have no `code`) |
| `reason` | `rejected` | string | Rejection code matching [ingest](#ingest-events) |
| `message` | `rejected` | string | Rejection message matching real ingest |
| `host_depends_on_sender` | both | boolean | `true` when `peer_ip` was omitted and the event lacks a non-null `host` after field-name normalization (including `Host` and `_host`). Always `false` for invalid JSON or non-object items. |

Rejected events can still have `host_depends_on_sender: true` because `trawld` resolves `host` before checking `service` and `env`.

**Errors**

| Status | Code | When |
| --- | --- | --- |
| 400 | `bad_request` | Unknown query parameter or invalid `peer_ip` (the message never echoes the invalid value) |
| 400 | `ingest_error` | Empty body, invalid UTF-8, or invalid or empty JSON array. A whitespace-only body returns 200 with zero events. |
| 404 | none | `[ingest] enabled` is `false` on this node (empty body) |
| 413 | `preview_too_large` | Sample exceeds 500 events. Nothing is truncated. |
| 415 | `unsupported_encoding` | `Content-Encoding` is set to anything other than `identity`, including `gzip` |

## Running queries

### Active, recent, and retained work

`GET /api/v1/queries` · Permission: `query`

Lists active, recently completed, and retained query work across all keys, marking the caller's own entries with `own: true`. See [inspect capacity](/operate/health/#inspect-capacity).

[Exports](#export-query-results) appear alongside queries, so any key with `query` can inspect running and recent export DSL. Having `export` alone does not grant access to this route.

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" "$TRAWL_URL/api/v1/queries"
```

**Response**

```json
{
  "active": [{ "id": 41, "user": "analyst", "role": "trawl-analyst", "query": "last=1h", "running_ms": 1200, "own": true }],
  "recent": [{ "id": 40, "user": "analyst", "query": "last=1h", "duration_ms": 80, "rows": 12, "error": null, "timed_out": false, "own": true }],
  "retained": [{ "id": 39, "kind": "query", "started": true, "retained_ms": 4000, "user": "analyst", "query": "last=7d | stats count()" }]
}
```

| Field | Type | Description |
| --- | --- | --- |
| `active[].role` | string | Sorted, comma-joined role names on the key, or `none` if the key has no roles |
| `recent` | array | Most recent first, capped at `[server] max_query_history` (`1000`) entries |
| `recent[].rows` | integer or null | Rows produced before pagination (or exported data rows for an export). `null` on failure. |
| `recent[].error` | string or null | Failure summary. Client disconnects before completion record `abandoned: the request ended before the query recorded an outcome`. |
| `retained` | array | Work still occupying a pool permit after its HTTP response finished. Disjoint from `active`. |
| `retained[].kind` | string | `query`, `from_saved`, `export`, `scheduled`, `sample`, or `capture` |
| `retained[].started` | boolean | Whether execution passed its start transition |
| `retained[].user`, `retained[].query` | string | Present for key-submitted work. Present for system work only when the caller has `server_manage`. |

### Cancel a running query

`DELETE /api/v1/queries/{id}` · Permission: `query_cancel` (own work) or `server_manage` (any work)

Requests that the executor pool interrupt work matching `id`, including retained work and queued queries, exports, or captures waiting to start. Ownership is matched by submitting key ID rather than key name. The response confirms receipt of the cancel signal rather than worker termination, and repeating the request is safe.

Exports are canceled by their ID from `/api/v1/queries`, and a key with only `export` cannot cancel even its own export. A query, export, or capture canceled while waiting to start returns 503 `service_unavailable` with `server at capacity: the query was not started`. Cancellation has no effect once pool execution finishes and a query or `csv` or `json` export is rendering its response.

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| `id` | path | integer | yes | Query or export ID from `/api/v1/queries` |

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" -X DELETE "$TRAWL_URL/api/v1/queries/41"
```

**Response**

```json
{ "cancelled": true, "query_id": 41 }
```

`cancelled` is `false` if no queued or active work matches `id`.

**Errors**

| Status | Code | When |
| --- | --- | --- |
| 403 | `forbidden` | The key lacks both `query_cancel` and `server_manage`, or has only `query_cancel` and did not submit the work (message: `cannot cancel this query`) |

## History

### Query history

`GET /api/v1/history` · Permission: `query`

Lists the calling key's completed queries, ordered by execution time descending and then history ID descending. An optional substring filter searches the key's full retained history before pagination. Successful [exports](#export-query-results) record one history row with `row_count` set to exported data rows. Failed exports record nothing.

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| `limit` | query | integer | no | Default `100`, maximum `1000` |
| `offset` | query | integer | no | Default `0` |
| `filter` | query | string | no | Literal substring filter over query text (up to 32,768 decoded UTF-8 bytes). Omit or leave empty to list all rows. |

Filtering compares PostgreSQL `lower()` values under the database locale, keeping whitespace significant and treating `%`, `_`, quotes, and backslashes as literal characters. Encode query parameters with standard URL form encoding (`+` decodes to a space).

Query-string limits apply to this route:

- The raw query string after `?` is capped at 98,432 bytes and 64 non-empty `&`-separated pairs (HTTP transport still enforces the 65,534-byte full-URI parser cap).
- Parameter names and `filter` must have valid percent-encoding and UTF-8 with no decoded NUL byte.
- Duplicate `filter` parameters are rejected, `limit` and `offset` must be valid integers within range, and unknown parameters are ignored without decoding.

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" "$TRAWL_URL/api/v1/history?limit=20"
```

**Response**

```json
{
  "entries": [{ "id": 12, "query": "last=1h", "executed_at": "2026-09-11T08:00:00+00:00", "duration_ms": 80, "row_count": 12, "status": "success" }],
  "total": 1
}
```

| Field | Type | Description |
| --- | --- | --- |
| `entries[].status` | string | `success`, `error`, or `timeout` |
| `total` | integer | Matching rows for this key before `limit` and `offset` |

`trawld` reads `entries` and `total` inside one read-only repeatable-read transaction so both reflect the same snapshot. Requesting an offset past the matches returns empty `entries` with the matching `total`.

**Errors**

| Status | Code | When |
| --- | --- | --- |
| 400 | `bad_request` | Invalid, duplicate, or oversized history query parameters |
| 403 | `forbidden` | The key lacks `query` (checked before parameter parsing) |

### Clear query history

`DELETE /api/v1/history` · Permission: `query`

Deletes all history rows belonging to the calling key, regardless of pagination or filters. Saved queries and other keys' history are untouched. Queries completing concurrently may write new history rows after deletion.

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" -X DELETE "$TRAWL_URL/api/v1/history"
```

**Response**

```json
{ "deleted": 12 }
```
