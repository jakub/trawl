---
title: Health, server info, and metrics API
description: Check trawld health, query pool statistics, dashboard snapshots and streams, caller identity, server capabilities, and Prometheus metrics.
---

Check server health, query pool stats, operational dashboards, caller identity, server capabilities, and Prometheus metrics. `/api/v1/health` and `/metrics` are unauthenticated and exempt from rate limits. See [HTTP API overview](/reference/api/#conventions) for authentication and shared error codes on all other routes.

## Health

### Server health

`GET /api/v1/health` · Permission: none (unauthenticated)

Reports the latest background query-engine sample and probes the Fleet keystore, app-state store, and data directory. Because the `duckdb` check reads a cached background sample, health requests never block on the query engine or consume executor permits.

**Request**

```bash
curl --fail-with-body "$TRAWL_URL/api/v1/health"
```

**Response**

```json
{
  "status": "ok",
  "checks": { "duckdb": "ok", "auth_db": "ok", "storage_db": "ok", "data_path": "ok", "ingest_capacity": "ok", "corpus": "ok" },
  "version": "<installed-version>"
}
```

| Field | Type | Description |
| --- | --- | --- |
| `status` | string | `ok` when all checks pass, `degraded` when `duckdb` is `slow`, `auth_db`, `storage_db`, or `data_path` is `error`, `ingest_capacity` is `refusing`, or `corpus` is not `ok`, and `unavailable` when `duckdb` is `error` |
| `checks` | object | Six fixed keys with no paths or diagnostics: `duckdb` (`ok`, `slow`, or `error`), `auth_db`, `storage_db`, and `data_path` (`ok` or `error`), `ingest_capacity` (`ok` or `refusing`), and `corpus` (`ok`, `rollup_pending`, or `restart_backlog`) |
| `version` | string | Installed `trawld` version |

A `degraded` status still returns HTTP 200 and does not guarantee authenticated routes succeed. An `auth_db` error causes all authenticated routes to return 503.

Every 10 seconds, a dedicated sampler thread runs `SELECT 1` on its own DuckDB connection with a 250 ms timeout, interrupting stalled samples before starting another:

| `duckdb` | Meaning | `status` | HTTP |
| --- | --- | --- | --- |
| `ok` | Latest sample finished within 250 ms | `ok` unless another check differs | 200 |
| `slow` | Latest sample exceeded 250 ms or hit `Out of Memory`, and a sample succeeded in the last 60 s | `degraded` | 200 |
| `error` | Latest sample hit another DuckDB error, no sample succeeded in the last 60 s, or none succeeded since boot | `unavailable` | 503 |

Executor saturation, retained permits, and live streams do not change `duckdb` or `status`, although memory or spill pressure can make the sample `slow`. Read pool saturation from `trawl_query_permits_in_use` and `trawl_query_pool_size` and sample age from `trawl_engine_sample_age_seconds` on [`/metrics`](#prometheus-metrics).

`ingest_capacity` reports `refusing` while hot-buffer admission rejects writes for lack of space, and `ok` otherwise (including on query-only nodes). Reads stay available, so HTTP status remains 200. See [hot-buffer admission](/architecture/data-flow/#hot-buffer-admission).

`corpus` reports `rollup_pending` or `restart_backlog` whenever corpus reads return 503 [`corpus_recovering`](/reference/api/#corpus-recovering) (`rollup_pending` wins if both apply), and `ok` otherwise. Recovery clears automatically without restarting, so HTTP status remains 200. Query-only nodes never report `restart_backlog`. See [reads while the corpus is unsettled](/architecture/data-flow/#reads-while-the-corpus-is-unsettled).

**Errors**

| Status | Code | When |
| --- | --- | --- |
| 503 | none | `status` is `unavailable`. Body is the health JSON object rather than the error envelope. |

## Server info

### Server stats

`GET /api/v1/stats` · Permission: `server_manage`

Returns query counters and executor pool utilization.

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" "$TRAWL_URL/api/v1/stats"
```

**Response**

```json
{ "uptime_secs": 86400, "total_queries": 1200, "active_queries": 1, "pool_available": 3, "pool_capacity": 4, "pool_retained": 0 }
```

| Field | Type | Description |
| --- | --- | --- |
| `pool_available`, `pool_capacity` | integer | Available and total executor permits |
| `pool_retained` | integer | Permits still occupied by work whose HTTP request already finished (a subset of `pool_capacity - pool_available`) |

### Dashboard snapshot

`GET /api/v1/dashboard` · Permission: `server_manage`

Returns the latest cached operational snapshot produced by the background collector. Both `GET /api/v1/dashboard` and the [dashboard stream](#dashboard-stream) read this cache without triggering filesystem scans.

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" "$TRAWL_URL/api/v1/dashboard"
```

**Response**

```json
{
  "hostname": "trawl.example.com", "listen_addr": "127.0.0.1:5514", "uptime_secs": 86400, "version": "<installed-version>", "healthy": true,
  "pool_capacity": 4, "pool_active": 1, "pool_retained": 0,
  "hot_buffer_events": 120, "hot_buffer_max_events": 100000, "hot_buffer_bytes": 40960, "hot_buffer_max_bytes": 268435456, "hot_buffer_batches": 3,
  "total_queries": 1200, "query_rate": 0.4, "query_errors": 2, "query_timeouts": 0,
  "ingest_events": 500000, "ingest_rate": 12.5, "ingest_rejected": 3,
  "syslog_enabled": true, "syslog_events_udp": 1000, "syslog_events_tcp": 200, "syslog_rate": 0.1, "syslog_parse_errors": 0, "syslog_dropped": 0, "syslog_tcp_connections": 2,
  "wal_files": 1, "wal_bytes": 8192,
  "wal_measurement": { "status": "complete", "sample_age_secs": 2 },
  "last_compaction_secs": 4, "compaction_runs": 8640, "compaction_errors": 0,
  "parquet_files": 12, "parquet_bytes": 5242880,
  "parquet_measurement": { "status": "complete", "sample_age_secs": 5 },
  "capacity": { "headroom": { "measurement": { "status": "not_sampled", "sample_age_secs": null }, "filesystems": [] }, "pressure": { "removals_age": 0, "removals_disk_pressure": 0, "pressure_attempts": 0, "last_sweep": null }, "environments": [], "growth_excluded": [] },
  "sse_active": 0, "sse_max": 32,
  "scheduler_enabled": true, "scheduler_schedules": 1,
  "recent_queries": [], "active_queries": []
}
```

| Field | Type | Description |
| --- | --- | --- |
| `query_rate`, `ingest_rate`, `syslog_rate` | number | Smoothed per-second rates (`ingest_rate` counts HTTP ingest only) |
| `query_errors`, `query_timeouts` | integer | Error and timeout counts over the recent-query window |
| `ingest_events`, `ingest_rejected` | integer | Accepted and rejected HTTP events since startup (excludes syslog) |
| `syslog_enabled` | boolean | Whether syslog listeners are configured (does not verify listener health) |
| `syslog_events_udp`, `syslog_events_tcp` | integer | Messages received over UDP and TCP since startup (reception does not confirm persistence) |
| `syslog_parse_errors`, `syslog_dropped` | integer | Syslog parse failures and dropped events since startup (full listener queue, admission rejections during shutdown, or oversized single events) |
| `syslog_tcp_connections` | integer | Active syslog TCP connections |
| `wal_files`, `wal_bytes` | integer | Last complete count and byte total of WAL `.ndjson` files, including active files |
| `parquet_files`, `parquet_bytes` | integer | Last complete count and byte total of ingested Parquet files (excludes saved reports under `scheduled/`) |
| `wal_measurement`, `parquet_measurement` | object | Required measurement status and age for the totals above |
| `capacity` | object | Required disk headroom, retention pressure evidence, and retention reach. See [Capacity](#capacity). |
| `compaction_runs` | integer | Successful compaction cycles since startup (including idle cycles) |
| `compaction_errors` | integer | Cumulative compaction error and quarantine tally since startup. Can exceed `compaction_runs` and does not form a failure ratio. |
| `last_compaction_secs` | integer or null | Seconds since the last successful compaction cycle (`null` if none has completed since startup) |
| `recent_queries`, `active_queries` | array | Same shape as `/api/v1/queries` without the `own` field |

Each measurement object (`wal_measurement`, `parquet_measurement`, and `capacity.headroom.measurement`) always contains `status` and nullable `sample_age_secs`:

| Status | Meaning | Totals and `sample_age_secs` |
| --- | --- | --- |
| `not_configured` | Optional source is disabled, such as a node with no WAL writer | Zeroes and `null` age |
| `not_sampled` | Configured source has not completed its first scan | Zeroes and `null` age |
| `complete` | Latest scan succeeded | Measured totals (including `0`) and integer age (including `0`) |
| `failed` | Latest scan failed | Last complete totals and their age if available, otherwise zeroes and `null` |

WAL and Parquet scans run independently, and the Parquet corpus remains configured on query-only nodes. A missing, non-directory, or unreadable configured root produces `failed` rather than empty zeroes. During a scan, the collector skips a disappeared descendant only after confirming it no longer exists, and rejects the attempt on any other filesystem error while retaining the prior complete totals. `sample_age_secs` measures monotonic seconds since the last complete scan when the snapshot is assembled. Failed attempts do not reset it, and clients should display the supplied age directly without ticking it locally.

#### Capacity

`capacity` reports disk headroom, retention pressure deletions, and per-environment retention reach. See [read disk and retention](/operate/health/#read-disk-and-retention).

```json
{
  "headroom": {
    "measurement": { "status": "complete", "sample_age_secs": 3 },
    "filesystems": [
      { "roles": ["data", "spill"], "total_bytes": 500000000000, "available_bytes": 800000000,
        "floor": { "state": "armed", "floor_bytes": 1073741824, "deficit_bytes": 273741824 } },
      { "roles": ["wal"], "total_bytes": 64000000000, "available_bytes": 60000000000, "floor": null }
    ]
  },
  "pressure": {
    "removals_age": 14, "removals_disk_pressure": 3, "pressure_attempts": 2,
    "last_sweep": { "outcome": "completed", "age_secs": 754 }
  },
  "environments": [
    { "env": "archive", "max_age_days": 0, "oldest_date": "2026-06-01", "stored_bytes": 9000000000,
      "reach": { "state": "keep_forever", "observed_first": "2026-09-19", "observed_last": "2026-09-25", "observed_days": 7, "mean_daily_bytes": 120000000 } },
    { "env": "fresh", "max_age_days": 30, "oldest_date": "2026-09-24", "stored_bytes": 40000000,
      "reach": { "state": "withheld", "reason": "insufficient_history" } },
    { "env": "prod", "max_age_days": 90, "oldest_date": "2026-08-10", "stored_bytes": 9000000000,
      "reach": { "state": "projected", "observed_first": "2026-09-19", "observed_last": "2026-09-25", "observed_days": 7,
                 "low": { "kind": "days", "days": 38 }, "high": { "kind": "days", "days": 52 } } }
  ],
  "growth_excluded": ["fresh"]
}
```

| Field | Type | Description |
| --- | --- | --- |
| `headroom.measurement` | object | Shared status and age for the single headroom measurement covering all roles |
| `headroom.filesystems` | array | One entry per unique storage device from the last complete measurement |
| `headroom.filesystems[].roles` | array | Non-empty list of roles on this device in `data`, `wal`, `spill` order |
| `headroom.filesystems[].total_bytes`, `available_bytes` | integer | Device total and available bytes (never summed across devices) |
| `headroom.filesystems[].floor` | object or null | Deletion floor on the `data` device, `null` on all other rows |
| `pressure.removals_age`, `pressure.removals_disk_pressure` | integer | Date directories deleted since startup, by trigger |
| `pressure.pressure_attempts` | integer | Retention sweeps since startup that found the `data` device below its floor |
| `pressure.last_sweep` | object or null | `outcome` and monotonic `age_secs` of the last finished sweep (`null` before the first sweep) |
| `environments` | array | Environments with at least one non-empty Parquet date directory, sorted by `env` |
| `environments[].max_age_days` | integer | Effective age policy (`0` keeps data indefinitely) |
| `environments[].oldest_date` | string | Oldest non-empty Parquet date directory (`YYYY-MM-DD`) |
| `environments[].stored_bytes` | integer | Parquet bytes across the environment's date directories |
| `environments[].reach` | object | Retention reach tagged by `state` |
| `growth_excluded` | array | Sorted finite-retention environments with fewer than 3 observed days (stored bytes reserved, growth excluded). Empty when all reaches are withheld for `measurement_unavailable` or `retention_suppressed`. |

`floor.state` is `off` when `min_free_disk_bytes` is `0`, and `armed` otherwise (with `floor_bytes` and `deficit_bytes`, where `deficit_bytes` equals `max(0, floor_bytes - available_bytes)`).

`last_sweep.outcome` uses the first matching state in priority order:

| Outcome | Meaning |
| --- | --- |
| `failed` | Sweep returned an error, a deletion failed, or the sweep task panicked |
| `suppressed` | A repin or unreadable publication markers prevented the sweep |
| `exhausted_below_floor` | Pressure deletion ran out of deletable directories while still below the floor |
| `completed` | Every step and attempted deletion succeeded |

`reach.state` takes one of three tagged shapes (`observed_first` and `observed_last` are UTC `YYYY-MM-DD` dates, and `observed_days` is between 3 and 7):

| State | Fields | Meaning |
| --- | --- | --- |
| `projected` | `observed_first`, `observed_last`, `observed_days`, `low`, `high` | Finite `max_age_days`. `low` projects from the largest observed day, and `high` projects from the mean day. |
| `keep_forever` | `observed_first`, `observed_last`, `observed_days`, `mean_daily_bytes` | `max_age_days` is `0` (no expiration estimate) |
| `withheld` | `reason` | No projection (`insufficient_history`, `retention_suppressed`, or `measurement_unavailable`). See [act on a withheld reach](/operate/health/#act-on-a-withheld-reach). |

Each `low` and `high` bound is tagged by `kind`: `days` (includes integer `days` rounded down), `full_policy` (fits the full age policy), or `disk_fills_first` (`min_free_disk_bytes` is `0` and the policy does not fit).

**Errors**

| Status | Code | When |
| --- | --- | --- |
| 503 | `service_unavailable` | The background collector has not produced its first snapshot since boot |

### Dashboard stream

`GET /api/v1/dashboard/stream` · Permission: `server_manage`

Streams the cached [dashboard snapshot](#dashboard-snapshot) as Server-Sent Events every 2 seconds. Before the first snapshot exists, the connection stays open without sending frames.

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" -N "$TRAWL_URL/api/v1/dashboard/stream"
```

**Response**

```text
event: stats
data: {"hostname":"trawl.example.com","uptime_secs":86400, ...}
```

**Errors**

| Status | Code | When |
| --- | --- | --- |
| 429 | `too_many_streams` | 8 dashboard streams are already open (separate from `max_sse_connections`) |

### Current key

`GET /api/v1/whoami` · Permission: any recognized `trawl` permission

Returns the caller identity and resolved `trawl` permissions for the presented bearer token.

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" "$TRAWL_URL/api/v1/whoami"
```

**Response**

```json
{
  "prefix": "abcd1234",
  "name": "siem-bot",
  "kind": "service",
  "roles": ["another-app-role", "trawl-analyst"],
  "permissions": ["query", "schema_read", "validate", "saved_query", "export", "stream", "query_cancel"]
}
```

| Field | Type | Description |
| --- | --- | --- |
| `prefix` | string | Immutable 8-character key prefix used as the actor ID in audit logs |
| `kind` | string | `human` or `service` |
| `roles` | array | All sorted roles assigned to the key, including roles for other Fleet applications |
| `permissions` | array | Recognized `trawl` permissions in [permissions table](/reference/api/#roles-and-permissions) order (never empty) |

### Server capabilities

`GET /api/v1/capabilities` · Permission: any recognized `trawl` permission

Returns server version, supported DSL syntax, query and capture limits, quotas, caller rate limit, investigation evidence policy, Search link origin, and current health. Clients such as `trawl mcp` call this once before planning requests. Values come directly from startup configuration in memory, with no database or file reads beyond what [server health](#server-health) probes.

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" "$TRAWL_URL/api/v1/capabilities"
```

**Response**

The example below shortens `dsl.functions`. Live responses include every supported function.

```json
{
  "version": "<installed-version>",
  "dsl": {
    "stages": ["from", "stats", "timechart", "where", "sort", "limit", "head", "tail", "let", "eval", "extract", "rex", "table", "fields", "top", "rare", "dedup", "drop", "rename", "pivot", "sample", "eventstats"],
    "functions": ["count", "avg", "sum", "min", "max", "dc", "distinct_count"],
    "max_query_bytes": 65536,
    "max_pipeline_stages": 128
  },
  "bounds": {
    "default_window_secs": 900,
    "max_span_secs": 604800,
    "deadline_secs": 15,
    "max_rows": 5000,
    "max_wire_bytes": 4194304,
    "page_max_rows": 200,
    "ttl_secs": 900,
    "query_timeout_secs": 30,
    "max_result_rows": 100000
  },
  "quotas": {
    "per_key_results": 64,
    "per_key_bytes": 67108864,
    "installation_results": 512,
    "installation_bytes": 536870912
  },
  "admission": {
    "per_key_running": 1,
    "installation_running": 2,
    "queue_depth": 4,
    "rate_rpm": 100
  },
  "evidence": {
    "idle_secs": 604800,
    "ceiling_secs": 2592000,
    "per_investigation_bytes": 67108864,
    "installation_bytes": 1073741824
  },
  "link_origin": null,
  "health": {
    "status": "ok",
    "checks": { "duckdb": "ok", "auth_db": "ok", "storage_db": "ok", "data_path": "ok", "ingest_capacity": "ok", "corpus": "ok" },
    "version": "<installed-version>"
  }
}
```

| Field | Type | Description |
| --- | --- | --- |
| `version` | string | Installed `trawld` version |
| `dsl.stages` | array | Accepted pipe stage keywords in grammar order |
| `dsl.functions` | array | Accepted aggregate and scalar function names (including aliases such as `dc`) in grammar order |
| `dsl.max_query_bytes` | integer | Maximum query text length in bytes (longer text returns `parse_error`) |
| `dsl.max_pipeline_stages` | integer | Maximum pipe stages per query (more returns `validation_error`) |
| `bounds.default_window_secs`, `max_span_secs`, `max_rows`, `max_wire_bytes`, `page_max_rows`, `ttl_secs` | integer | Matching [`[capture]`](/reference/configuration/#capture) settings |
| `bounds.deadline_secs` | integer | Effective capture deadline (`[capture] deadline_secs` capped by `[server] timeout_secs`) |
| `bounds.query_timeout_secs` | integer | `[server] timeout_secs`. See [Query timeout](/reference/api/#query-timeout). |
| `bounds.max_result_rows` | integer | `[server] max_result_rows` |
| `quotas` | object | `[capture]` limits: `per_key_results`, `per_key_bytes`, `installation_results`, and `installation_bytes`. See [Captured results](/reference/api/captures/). |
| `admission.per_key_running`, `installation_running`, `queue_depth` | integer | Matching `[capture]` concurrency settings |
| `admission.rate_rpm` | integer or null | Effective interactive rate limit for this key (`null` when rate limiting is disabled). See [Rate limiting](/reference/api/#rate-limiting). |
| `evidence` | object | [`[investigation]`](/reference/configuration/#investigation) evidence settings (`evidence_*` prefix stripped) |
| `link_origin` | string or null | Normalized [`[server] link_origin`](/reference/configuration/#server), or `null` when unset |
| `health` | object | Current [server health](#server-health) payload (this route still returns HTTP 200 if `health.status` is `unavailable`) |

Retention reach is omitted from capabilities. Operators with `server_manage` can read it from [dashboard capacity](#capacity).

### Agent skills

Any key with a recognized Trawl permission can read the five [bundled guides](/reference/mcp/#agent-skills). Each request checks the bearer key independently. Reading a guide grants no access to the tools it describes. Keys with `query` also receive [published guidance](/reference/api/operations/#publish-local-guidance) in the bundled files and all active [custom skills](/reference/api/operations/#publish-custom-skills). Other keys receive only the five original files and manifests, even with `skill_write`. Publishers use the [editor](/reference/web-ui/#agent-skills) or HTTP API. MCP provides read access only.

| Request | JSON response |
| --- | --- |
| `GET /api/v1/skills` | `skills` array of manifests. Each has `name`, `description`, `size` in bytes and `digest` as `sha256:` followed by 64 lowercase hex digits. The list omits file bodies. |
| `GET /api/v1/skills/{name}` | `text` string containing the entire UTF-8 `SKILL.md`, including YAML frontmatter, up to 32 KiB. Use the exact lowercase catalog name as one literal path segment. Unknown, retired and inaccessible names all return HTTP 404. |

Successful replies carry `Cache-Control: private, no-store`. Count and hash the decoded text, preserving line endings. JSON escaping and the surrounding object are outside the digest.

Run this check against the API with the [curl configuration](/operate/access/#keep-a-key-in-a-curl-config-file) for your key. Compare the two sizes and the two digests. The `-j` flag prevents jq from appending a newline.

```bash
curl --fail-with-body --silent --show-error --config "$TRAWL_CURL_CONFIG" \
  "$TRAWL_URL/api/v1/skills" |
  jq '.skills[] | select(.name == "trawl-search") | {size, digest}'

curl --fail-with-body --silent --show-error --config "$TRAWL_CURL_CONFIG" \
  "$TRAWL_URL/api/v1/skills/trawl-search" |
  jq -ej '.text' |
  python3 -c 'import hashlib, sys
data = sys.stdin.buffer.read()
print(len(data), "sha256:" + hashlib.sha256(data).hexdigest())'
```

If a request fails or the file differs, discard the file. Fetch a fresh manifest before trying again. A server upgrade between requests can change the file.

#### Publish local guidance

These routes require `skill_write` on a human or service key. See [grant publishing access](/operate/access/#grant-publishing-access-for-agent-skills). Use JSON and send the same key throughout. No MCP tool publishes content.

| Request | Result |
| --- | --- |
| `GET /api/v1/skill-publications` | `skills` array with each `name`, exact shipped file in `bundled`, current `guidance` (empty after reset), `revision` and `last_change`. Initially the revision is zero and the change is null. |
| `POST /api/v1/skill-publications/preview` | Returns the exact proposed `text`, its `digest`, a fresh `preview_id` and an opaque `proof`. Stores nothing. |
| `POST /api/v1/skill-publications/commit` | Returns the updated publication. A successful publish or reset advances the revision by one. |
| `GET /api/v1/skill-publications/{name}/{revision}` | Returns the change at that revision, even after a later edit. HTTP 404 means no such receipt was visible at the time of the read. |

For example, send this draft to the preview route after confirming the current revision is zero.

```json
{
  "name": "trawl-compare",
  "expected_revision": 0,
  "operation": "publish",
  "guidance": "During nightly backups, compare with yesterday's matching window."
}
```

Send 1 to 16,384 UTF-8 bytes of nonblank Markdown without NUL characters. Trawl appends a blank line, the heading `## Local guidance`, another blank line and your literal text to the shipped file. The name and description always come from the bundle. To preview removal, use `"operation": "reset"` and `"guidance": ""` with the current revision. The preview then contains just the shipped bytes.

Review the exact file and its audience before committing. Every key with `query` can retrieve the result. For example, a client may send it to an external model provider. Keep secrets out. The preview preserves Unicode controls and invisible characters. If you build a publishing client, show these characters as escapes alongside the exact text. An unattended publisher should check the source of its input before approving it.

Make a separate commit request with the unchanged draft and both values from that preview.

```json
{
  "draft": {
    "name": "trawl-compare",
    "expected_revision": 0,
    "operation": "publish",
    "guidance": "During nightly backups, compare with yesterday's matching window."
  },
  "preview_id": "<preview_id>",
  "proof": "<proof>"
}
```

Malformed JSON or invalid guidance returns HTTP 400. An unknown skill name returns HTTP 404 `not_found`. A stale revision or mismatched preview returns HTTP 409 `skill_conflict`. Re-read the publication, reconcile edits and preview again. A server restart also requires a new preview.

If the commit reply is lost, read revision `expected_revision + 1` before retrying. A change contains `revision`, `operation`, `actor` (key `prefix` and `name`), `at` (UTC), `digest` of the file at commit time and `preview_id`. A matching ID confirms the write. A different ID means another write won. A 404 may race an in-flight commit. Recheck or retry the same request with its original revision. Never advance the expected revision automatically. On a read error, wait until you can check the outcome.

#### Publish custom skills

Use a human or service key with `skill_write`. A service can manage procedures through these routes without any permission to search logs. Use the same key for preview and commit. Every key with `query` can discover the description and read the instructions. Keep secrets out of both fields.

All paths below start with `/api/v1/skill-publications/custom`.

| Request | Result |
| --- | --- |
| `GET` with `?retired=false` (default) | All active custom `names` in ASCII order. |
| `GET` with `?retired=true` | Up to 25 retired `names`. If `next_after` is non-null, pass its value as `&after=NAME` on the next request. Each page reflects the current state. |
| `GET /{name}` | The retained `name`, `description`, `body`, `retired` flag, `revision` and `last_change`, even after retirement. |
| `POST /preview` | The entire proposed `text`, its `digest`, a unique `preview_id` and a `proof`. Retirement shows the file that will become unavailable. |
| `POST /commit` | The updated record and its new revision. |
| `GET /{name}/{revision}` | The receipt for one change. Use its `preview_id` to [check an uncertain outcome](#publish-local-guidance) before retrying. |

For example, configure [curl](/operate/access/#keep-a-key-in-a-curl-config-file) with the service key and request a preview.

```bash
base="$TRAWL_URL/api/v1/skill-publications/custom"
draft='{
  "operation": "create",
  "name": "investigate-failed-backups",
  "expected_revision": 0,
  "description": "Use when the nightly backup job reports a failure.",
  "body": "# Check the backup job\n\nCompare its last successful run with the failed one."
}'
preview=$(curl --fail-with-body --silent --show-error --config "$TRAWL_CURL_CONFIG" \
  --json "$draft" "$base/preview") &&
  printf '%s' "$preview" | jq -e '{text, digest}'
```

Review the complete file. To publish it, submit the unchanged draft with the matching preview ID and proof.

```bash
printf '%s' "$preview" | jq -e --argjson draft "$draft" '{draft: $draft, preview_id, proof}' |
  curl --fail-with-body --silent --show-error --config "$TRAWL_CURL_CONFIG" \
    --json @- "$base/commit"
```

Choose a permanent name of 1–64 lowercase ASCII letters and digits, optionally separated by single internal hyphens. The `trawl-` prefix is reserved. Use a nonblank description of up to 1,024 Unicode characters and a nonblank Markdown body. Neither field can contain NUL. Trawl writes both frontmatter fields and preserves the literal body. The complete UTF-8 file must fit in 32 KiB, including frontmatter and escaping. Invalid input returns HTTP 400.

For each subsequent change, read the record and set `expected_revision` to its current revision. Preview again, then commit.

- `edit` replaces both description and body on an active skill. Include the unchanged field when changing just one.
- `retire` hides an active skill from discovery and blocks direct reads. `restore` republishes the retained file at the same URI. Send `"description": ""` and `"body": ""` for both. Retirement keeps the name reserved. Clients can keep earlier copies.
- At 100 active skills, including the five bundled guides, creating or restoring a skill fails with HTTP 400. Retire another skill to free a slot. Editing an active skill still works.

A name already in use, a stale revision, an invalid state transition or a mismatched preview returns HTTP 409 `skill_conflict`. Read the record before deciding how to proceed. A failed create never authorizes overwriting an existing procedure. A restart invalidates pending previews and preserves committed receipts. The [application database backup](/operate/backup-restore/) includes active and retired skills.

## Metrics

### Prometheus metrics

`GET /metrics` · Permission: none (unauthenticated, outside `/api/v1`)

Exposes process and `trawld` metrics in Prometheus text exposition format (`Content-Type: text/plain; version=0.0.4; charset=utf-8`). Always returns HTTP 200. Storage and disk gauges share the dashboard collector's cached measurements, never appear before the first complete scan, and keep the last complete values on scan failure (inspect measurement status and age on [dashboard snapshot](#dashboard-snapshot)).

**Request**

```bash
curl --fail-with-body "$TRAWL_URL/metrics"
```

**Response**

```text
# TYPE trawl_active_connections gauge
trawl_active_connections 1
# TYPE trawl_auth_failures_total counter
trawl_auth_failures_total{reason="unauthorized"} 3
```

#### Storage, disk headroom, and retention metrics

| Series | Type | Measurement |
| --- | --- | --- |
| `trawl_wal_files`, `trawl_wal_bytes` | gauge | Count and byte total of WAL `.ndjson` files, including active files |
| `trawl_parquet_files_total`, `trawl_parquet_size_bytes` | gauge | Count and byte total of ingested Parquet files, excluding saved reports |
| `trawl_disk_total_bytes{role}`, `trawl_disk_available_bytes{role}` | gauge | Total and available bytes per unique device (`role` is the first assigned role in `data`, `wal`, `spill` order so `sum()` never double-counts shared devices) |
| `trawl_retention_min_free_disk_bytes` | gauge | Configured deletion floor (`0` disables pressure deletion) |
| `trawl_retention_deletions_total{trigger}` | counter | Date directories deleted by retention (`trigger` is `age` or `disk_pressure`) |
| `trawl_retention_pressure_attempts_total` | counter | Retention sweeps that found the `data` device below the floor |

No metric labels expose paths, device names, or environment names, and retention reach is exported only through [dashboard capacity](#capacity). See [read headroom](/operate/retention/#read-headroom).

#### Hot-buffer admission metrics

Query-only nodes publish only `trawl_hot_buffer_admission_refusals_total` and `trawl_compaction_interval_seconds`, omitting hot-buffer gauges. See [hot-buffer admission](/architecture/data-flow/#hot-buffer-admission).

| Series | Type | Measurement |
| --- | --- | --- |
| `trawl_hot_buffer_events`, `trawl_hot_buffer_bytes` | gauge | Resident events and serialized ndjson bytes in the hot buffer |
| `trawl_hot_buffer_max_events`, `trawl_hot_buffer_max_bytes` | gauge | Full caps (HTTP and syslog may occupy up to 15/16 of each) |
| `trawl_hot_buffer_oldest_batch_age_seconds` | gauge | Seconds since the oldest resident batch entered (`0` when empty) |
| `trawl_hot_buffer_admission_state` | gauge | `0` (`open`), `1` (`pressure`, at or above 50% of either cap), `2` (`refusing`, reservation rejected). Clears below 25% of both caps. |
| `trawl_hot_buffer_admission_refusals_total{producer,kind}` | counter | Rejected reservations. `producer` is `http`, `syslog`, or `trawld`, and `kind` is `full` or `oversized`. |
| `trawl_compaction_interval_seconds` | gauge | Configured `[ingest] compaction_interval_secs` |
| `trawl_syslog_events_dropped_total{reason}` | counter | Syslog events dropped before WAL write (`reason`: `backpressure` or `queue_full`) |
| `trawl_hot_buffer_duplicate_batches_total` | counter | Duplicate batches dropped because the same batch identity was already resident (any increment indicates a writer bug) |

#### Query engine and report run metrics

| Series | Type | Measurement |
| --- | --- | --- |
| `trawl_query_permits_in_use`, `trawl_query_pool_size` | gauge | Executor permits currently in use and configured `[server] max_concurrent_queries` |
| `trawl_query_permits_retained` | gauge | Permits still occupied by work after its HTTP response ended |
| `trawl_engine_sample_age_seconds` | gauge | Seconds since the latest background DuckDB probe started (resets every 10 s while healthy, grows when wedged) |
| `trawl_health_check{subsystem="duckdb"}` | gauge | Updated on `/api/v1/health`: `1` for `ok` or `slow`, `0` for `error` |
| `trawl_net_run_leases_in_use{origin}` | gauge | Active report run leases (`origin`: `scheduled` or `manual`), including runs finishing after timeout |
| `trawl_net_run_lease_limit{origin}` | gauge | Lease caps: `max(1, max_concurrent_queries / 2)` for `scheduled` and `max(1, max_concurrent_queries / 4)` for `manual` |

Pool or lease saturation causes queuing or `429 manual_run_busy` without degrading `/api/v1/health`. Alert on `trawl_engine_sample_age_seconds` or `checks.duckdb=error`. See [diagnose a 503 or 504 from a query](/operate/health/#diagnose-a-503-or-504-from-a-query).

#### Maintenance, restart visibility, and database pool metrics

| Series | Type | Measurement |
| --- | --- | --- |
| `trawl_maintenance_resource_exhausted_total` | counter | Compaction, rollup, conform, or repin statements that hit `[ingest] compaction_memory_limit`. Compaction, rollup, and boot conformance retry, optional sampling falls back without failing, and non-fallback repin failures end the job `failed`. |
| `trawl_corpus_unsettled{reason}` | gauge | `1` while corpus reads return `503 corpus_recovering` for `reason` (`restart_backlog` or `rollup_pending`), `0` otherwise |
| `trawl_hydration_files_total{outcome}` | counter | WAL files inspected during boot hydration by `outcome`: `hydrated`, `capacity`, `oversized`, `undecodable`, `unreadable`, `claimed`, or `unlisted` (files beyond `hot_buffer_max_events + 1` are uncounted and logged with `examine_bound_hit=true`) |
| `trawl_health_check{subsystem="corpus"}` | gauge | Updated on `/api/v1/health`: `1` when `checks.corpus` is `ok`, `0` otherwise |
| `trawl_pool_connections_returned_in_transaction_total{pool}` | counter | App-state pool (`pool="storage"`) connections returned inside an open transaction and closed instead of reused. Also logged as `pool_connection_returned_in_transaction`. Fleet keystore logs `pool=keystore` without exporting a metric. |

See [restart visibility](/architecture/data-flow/#restart-visibility) and [the memory arithmetic](/reference/configuration/#the-memory-arithmetic).

#### Operational alert series

All operational alert counters are initialized to zero at startup so first occurrences register cleanly as increases. Metric labels never expose environments, service names, paths, error text, or request IDs. Keep units separate when reading counters: events, tasks, operations, and files cannot be summed together. For alert rules, observation windows, and runbooks, see [operational alerts](/operate/operational-alerts/) and [crash recovery](/architecture/recovery/).

| Alert | Series | Unit |
| --- | --- | --- |
| `TrawlSyslogQueueDiscard` | `trawl_syslog_events_dropped_total{reason}` | Events dropped on the syslog receive path (`backpressure` or `queue_full`) |
| `TrawlSyslogWalDiscard` | `trawl_syslog_wal_events_discarded_total` | Events abandoned in a failed syslog WAL group |
| `TrawlTelemetryCapacityDiscard` | `trawl_telemetry_events_dropped_total{reason=~"preinit_cap\|buffer_cap"}` | Internal telemetry events dropped at capacity (`unmetered_cap` is diagnostic only) |
| `TrawlSyslogWriteOutcomeUncertain` | `trawl_syslog_write_tasks_failed_total` | Failed syslog flush tasks |
| `TrawlTelemetryWriteOutcomeUncertain` | `trawl_telemetry_events_dropped_total{reason="write_crashed"}` | Telemetry events dropped when a write task crashed |
| `TrawlHttpPersistenceRejection` | `trawl_ingest_events_rejected_total{reason="wal_failure"}` | Events in failed HTTP WAL groups |
| `TrawlIngestEventsRejected` | `trawl_ingest_events_rejected_total{reason!~"wal_failure\|hot_buffer_full\|ingest_batch_too_large"}` | Events individually rejected for contract violations |
| `TrawlTelemetryWalWriteFailure` | `trawl_telemetry_wal_write_failures_total` | Failed telemetry WAL write attempts |
| `TrawlWalDurabilityDegraded` | `trawl_wal_durability_failures_total{operation="parent_directory_sync"}` | Failed WAL root or environment directory fsyncs |
| `TrawlCompactionOperationFailure` | `trawl_compaction_operation_failures_total{operation}` | Failed compaction operations across the 8 operations below |
| `TrawlFileQuarantine` | `trawl_files_quarantined_total{kind}` | Corrupt files moved to quarantine (`wal` or `parquet`) |
| `TrawlPublicationRecoveryBlocked` | `trawl_publication_recovery_total{outcome=~"contradictory\|failed"}` | Publication markers blocking service compaction per recovery pass |
| `TrawlIngestAdmissionRefusing` | `trawl_hot_buffer_admission_refusals_total{kind="full"}` | Reservations rejected for lack of space (excludes `oversized`) |
| `TrawlHotBufferDrainStalled` | `trawl_hot_buffer_oldest_batch_age_seconds` vs `trawl_compaction_interval_seconds` | Gauge comparison (oldest batch age above 10 compaction intervals, minimum 60 s) |
| `TrawlCorpusUnsettled` | `trawl_corpus_unsettled` | Gauge (`1` while corpus reads are blocked) |

`trawl_compaction_operation_failures_total{operation}` uses a closed set of 8 operations (idle cycles, disabled ingest, repin suppression, and confirmed missing roots during initial scans do not increment these counters):

| `operation` | Failure boundary |
| --- | --- |
| `wal_root_scan` | Reading or listing the WAL root (cold-start absence excluded) |
| `wal_environment_scan` | Reading or listing one WAL environment directory |
| `chunk` | Compacting one chunk, including blocking-task failures |
| `daily_rollup_scan` | Scanning daily-rollup directories (missing directory boundaries excluded) |
| `daily_rollup_unit` | Rolling up one daily unit, including task failures |
| `pending_rollup_scan` | Scanning pending markers to initialize the publication gate (latched failures count once) |
| `pending_rollup_recovery` | Recovering pending rollup markers |
| `consumed_wal_removal` | Deleting or moving aside a consumed WAL file after publication |

`trawl_publication_recovery_total{outcome}` tracks markers examined at boot and at the start of each compaction tick:

| `outcome` | Meaning |
| --- | --- |
| `published` | Canonical output matched the recorded identity. Recovery retired consumed WAL files and removed the marker. |
| `unpublished` | Output was never published. Recovery removed the marker and temporary file, leaving WAL files for the next tick. |
| `contradictory` | Conflicting files on disk. Recovery left files untouched, and the service stays blocked until operator intervention. |
| `failed` | Filesystem error stopped recovery before settling the marker. The service stays blocked and retries on the next tick. |
