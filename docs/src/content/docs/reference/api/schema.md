---
title: Schema, catalog, and repin API
description: Inspect schema columns, per-service statistics, field pins, type conflicts, degraded-pin acknowledgements, repin jobs, and pin reclamation.
---

Inspect schema columns, per-service statistics, field pins, and type conflicts with `schema_read`, or acknowledge degraded pins, repin fields, and reclaim dead pins with `schema_write`. See [HTTP API overview](/reference/api/#conventions) for authentication and shared error codes, and [catalog administration](/operate/catalog/) for operational workflows.

## Schema

### Schema columns

`GET /api/v1/schema` · Permission: `schema_read`

Lists pinned fields as columns alongside corpus summary facts from the data directory. Fields whose newest observation is older than the retention horizon are omitted. The retention horizon is the longest `max_age_days` across `[retention]` and every `[retention.env.<name>]`, and any `0` removes the horizon. Unobserved fields are always listed.

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| `service` | query | string | no | Filter to fields observed on this service (served fresh from the catalog) |
| `all` | query | boolean | no | Set `true` to ignore the retention horizon |

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" "$TRAWL_URL/api/v1/schema?service=nginx"
```

**Response**

```json
{
  "columns": [{ "name": "_time", "type": "TIMESTAMP" }, { "name": "service", "type": "VARCHAR" }],
  "file_count": 12,
  "cached": true,
  "earliest_date": "2026-08-01",
  "latest_date": "2026-09-11",
  "total_bytes": 5242880,
  "services": ["api", "nginx"],
  "hot_buffer_events": 120,
  "hot_buffer_bytes": 40960
}
```

| Field | Type | Description |
| --- | --- | --- |
| `columns` | array | `name` and DuckDB `type` per field in query display order |
| `cached` | boolean | Whether corpus facts came from cache. The unscoped column list is cached for `[server] schema_cache_ttl_secs` (`60`). |
| `earliest_date`, `latest_date` | string | Oldest and newest date directory (`YYYY-MM-DD`) |
| `hot_buffer_events`, `hot_buffer_bytes` | integer | Current hot-buffer occupancy. Omitted on nodes without a hot buffer. |

### Per-service schema

`GET /api/v1/schema/services` · Permission: `schema_read`

Returns per-service column statistics collected by the background Parquet footer scan.

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" "$TRAWL_URL/api/v1/schema/services"
```

**Response**

```json
{
  "services": [
    {
      "name": "nginx",
      "columns": [
        { "name": "duration", "type": "BIGINT", "null_count": 3, "total_count": 900, "min_value": "1", "max_value": "4200", "compressed_bytes": 2048 }
      ],
      "earliest_date": "2026-08-01",
      "latest_date": "2026-09-11",
      "file_count": 12,
      "total_bytes": 5242880,
      "total_events": 900,
      "daily_event_counts": [{ "date": "2026-09-11", "count": 120 }],
      "degraded_fields": ["duration"]
    }
  ],
  "cached": true
}
```

| Field | Type | Description |
| --- | --- | --- |
| `columns[].type` | string | Pinned DuckDB type, or `UNPINNED` for a column present in Parquet but absent from the catalog |
| `columns[].min_value`, `columns[].max_value` | string | Parquet column statistics. Omitted when absent in the file. |
| `daily_event_counts` | array | Per-day event counts. Omitted when empty. |
| `degraded_fields` | array | Degraded pins this service conflicted on. Omitted when empty. Stale by at most one schema-refresh tick. |
| `hot_buffer_events`, `hot_buffer_bytes` | integer | Omitted on nodes without a hot buffer |

**Errors**

| Status | Code | When |
| --- | --- | --- |
| 503 | `service_unavailable` | The background Parquet footer scan has not completed since boot |

### Field catalog

`GET /api/v1/schema/fields` · Permission: `schema_read`

Lists pinned fields with observation metrics and conflict evidence.

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| `service` | query | string | no | Filter to fields observed on this service. Scopes `service_count`, `row_count`, `first_seen`, and `last_seen` to that service. |
| `since_secs` | query | integer | no | Return only fields observed within the last `N` seconds |
| `limit` | query | integer | no | Default `500`, clamped to the pin capacity of `10000` |

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" \
  "$TRAWL_URL/api/v1/schema/fields?service=nginx&since_secs=604800"
```

**Response**

```json
{
  "fields": [
    {
      "name": "duration", "type": "BIGINT", "pinned_from": "nginx", "pinned_at": "2026-08-01T10:00:00.000000Z",
      "service_count": 2, "row_count": 900, "first_seen": "2026-08-01T10:00:00.000000Z", "last_seen": "2026-09-11T08:00:00.000000Z",
      "conflict_count": 12, "rows_nulled": 34,
      "verdict": { "since": "2026-08-01T10:00:00.000000Z", "services": 2, "episodes": 41, "rows_shelved": 1290, "samples": ["n/a", "pending"], "suggested_to": "VARCHAR" }
    }
  ],
  "pinned_total": 42,
  "pin_capacity": 10000,
  "truncated": false
}
```

| Field | Type | Description |
| --- | --- | --- |
| `pinned_from` | string | Service whose batch created the pin, or `_declared` for an envelope field |
| `first_seen`, `last_seen` | string | Omitted when the field has never been observed |
| `conflict_count` | integer | Retained conflict evidence rows for the field |
| `rows_nulled` | integer | Rows nulled across retained evidence rows (not a lifetime total) |
| `verdict` | object | Present only for a degraded pin (evidence spans at least 24 hours with 100 shelved rows or 3 episodes). Always install-wide even with `?service=`. |
| `verdict.rows_shelved` | integer | Lifetime rows nulled by the pin |
| `verdict.samples` | array | Bounded sample of shelved values, newest first (full values remain in `_raw`) |
| `verdict.suggested_to` | string | Suggested catalog type based on conflict evidence |
| `pinned_total`, `pin_capacity` | integer | Unfiltered catalog occupancy and maximum capacity |
| `truncated` | boolean | Whether results were cut at `limit` |

### Field detail

`GET /api/v1/schema/field` · Permission: `schema_read`

Returns one field's pin, one page of per-service observations, retained conflict evidence, and any degraded verdict or acknowledgement. Pass the field name as a query parameter. `trawld` lowercases it before lookup.

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| `name` | query | string | yes | Field name |
| `limit` | query | integer | no | Service rows per page. Default `100`, maximum `1000`. |
| `after` | query | string | no | Opaque `services_cursor` from the previous page |

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" \
  "$TRAWL_URL/api/v1/schema/field?name=duration&limit=500"
```

**Response**

```json
{
  "name": "duration", "type": "BIGINT", "pinned_from": "nginx", "pinned_at": "2026-08-01T10:00:00.000000Z",
  "services": [{ "service": "nginx", "first_seen": "2026-08-01T10:00:00.000000Z", "last_seen": "2026-09-11T08:00:00.000000Z", "row_count": 900 }],
  "services_cursor": "2026-09-11T08:00:00.000000Z|nginx",
  "conflicts": [
    { "field": "duration", "service": "envoy", "observed_type": "VARCHAR", "expected_type": "BIGINT", "rows_nulled": 1, "samples": ["n/a"], "at": "2026-09-10T11:00:00.000000Z" }
  ],
  "verdict": { "since": "2026-08-01T10:00:00.000000Z", "services": 2, "episodes": 41, "rows_shelved": 1290, "samples": ["n/a", "pending"], "suggested_to": "VARCHAR" },
  "ack": { "acked_at": "2026-09-02T09:00:00.000000Z", "acked_by": "abcd1234", "note": "sender ships a fix on Friday", "evidence_through": 7 }
}
```

| Field | Type | Description |
| --- | --- | --- |
| `services` | array | One page of per-service observations, most recent first |
| `services_cursor` | string | Opaque pagination cursor to pass as `after`. Omitted on the last page. |
| `conflicts` | array | Up to 100 most recent conflict rows (`samples` is empty for evidence recorded during a repin rewrite) |
| `verdict` | object | Same structure as in [Field catalog](#field-catalog). Omitted when the pin is not degraded. |
| `ack` | object | Standing acknowledgement, independent of `verdict` (an older acknowledgement can appear beside a re-raised verdict) |

**Errors**

| Status | Code | When |
| --- | --- | --- |
| 400 | `bad_request` | `after` is not a valid cursor issued by `trawld` |
| 404 | `not_found` | Field is not pinned |

### Conflicts

`GET /api/v1/schema/conflicts` · Permission: `schema_read`

Lists recent type conflicts across all fields, most recent first.

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| `field` | query | string | no | Filter to one field (lowercased before lookup) |
| `service` | query | string | no | Filter to one service |
| `since_secs` | query | integer | no | Filter to conflicts recorded within the last `N` seconds |
| `limit` | query | integer | no | Default `100`, maximum `1000` |

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" \
  "$TRAWL_URL/api/v1/schema/conflicts?field=duration&since_secs=604800"
```

**Response**

```json
{
  "conflicts": [
    { "field": "duration", "service": "envoy", "observed_type": "VARCHAR", "expected_type": "BIGINT", "rows_nulled": 1, "samples": ["n/a"], "at": "2026-09-10T11:00:00.000000Z" }
  ],
  "truncated": false
}
```

### Field values

`GET /api/v1/schema/values/{field}` · Permission: `schema_read`

Samples distinct values of one field from Parquet for autocomplete. Results are cached for `schema_cache_ttl_secs`, and uncached samples execute in the query pool under `[server] timeout_secs`.

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| `field` | path | string | yes | Field name |
| `limit` | query | integer | no | Default `10`, maximum `100` |
| `service` | query | string | no | Restrict sampling to one service (allowed characters: letters, digits, `_`, `-`, and `.`) |

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" \
  "$TRAWL_URL/api/v1/schema/values/service?limit=20"
```

**Response**

```json
{ "field": "service", "values": ["api", "nginx"], "cached": false }
```

**Errors**

| Status | Code | When |
| --- | --- | --- |
| 400 | `bad_request` | `service` contains disallowed characters |
| 500 | `execution_error` | DuckDB failed |
| 503 | `query_resource_exhausted` | Sample exceeded query memory or spill budgets. See [Query resource exhausted](/reference/api/#query-resource-exhausted). |
| 503 | `service_unavailable` | Request deadline expired before sampling started |
| 503 | `corpus_recovering` | Corpus is unsettled and values are not cached. See [Corpus recovering](/reference/api/#corpus-recovering). |
| 504 | `timeout` | Request deadline expired after sampling started |

### Acknowledge a degraded pin

`POST /api/v1/schema/field/ack` · Permission: `schema_write`

Records that an operator reviewed a degraded pin verdict. The acknowledgement covers all conflict episodes recorded up to that point, and the next new episode raises the verdict again. A concurrent or later acknowledgement replaces the actor, note, and timestamp only if its episode count is at least as large as the stored count, so concurrent requests return 200 and the highest count wins. A successful repin clears the acknowledgement. See [acknowledge a degraded pin](/operate/catalog/#acknowledge-a-degraded-pin).

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| `name` | query | string | yes | Field name (lowercased before lookup) |
| `note` | body | string | no | Operator note stored verbatim and never logged (maximum 1,024 bytes) |

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" -H "Content-Type: application/json" \
  --data-binary @- "$TRAWL_URL/api/v1/schema/field/ack?name=duration" <<'EOF'
{
  "note": "sender ships a fix on Friday"
}
EOF
```

**Response**

```json
{ "acked_at": "2026-09-02T09:00:00.000000Z", "acked_by": "abcd1234", "note": "sender ships a fix on Friday", "evidence_through": 7 }
```

| Field | Type | Description |
| --- | --- | --- |
| `acked_by` | string | Stable 8-character prefix of the acknowledging API key |
| `evidence_through` | integer | Conflict episode count covered by this acknowledgement |

**Errors**

| Status | Code | When |
| --- | --- | --- |
| 400 | `bad_request` | `note` exceeds 1,024 bytes |
| 404 | `not_found` | Field is not pinned |
| 409 | `bad_request` | Field is not degraded, so no verdict exists to acknowledge |

### Withdraw an acknowledgement

`DELETE /api/v1/schema/field/ack` · Permission: `schema_write`

Removes any standing acknowledgement on a pinned field. The degraded verdict reappears immediately if the conflict evidence still qualifies.

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| `name` | query | string | yes | Field name (lowercased before lookup) |

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" -X DELETE \
  "$TRAWL_URL/api/v1/schema/field/ack?name=duration"
```

**Response**

Returns HTTP `204` with an empty body whether or not an acknowledgement existed.

**Errors**

| Status | Code | When |
| --- | --- | --- |
| 404 | `not_found` | Field is not pinned |

## Repin

### Repin a field

`POST /api/v1/schema/repin` · Permission: `schema_write`

Changes a field's pinned type across stored Parquet files, resurrecting previously shelved values from `_raw` where the new type can parse them. Only one repin job can run at a time across the installation. See [repin a field](/operate/catalog/#repin-a-field) and [recover a lost response](/operate/catalog/#recover-a-lost-response).

`trawld` responds within `[server] timeout_secs` measured from handler entry (after authentication, `last_used` updates, and JSON body reading). That bound covers claiming the job, waiting on the corpus gate, scanning files, checking field liveness, writing the plan, running preflight checks, and reading back the job row:

- If the job is claimed and still deciding when the bound expires (including dry runs), `trawld` returns `202` with the initial claimed job row. Poll [repin status](#repin-status) by `id` for the plan, rejection, or final outcome.
- If the claim itself does not complete within the bound, `trawld` returns `503 service_unavailable` and starts nothing. Any late claim ends `blocked` before scanning, leaving the corpus unchanged.
- Disconnecting never cancels a claimed job. Because ingest continues during the rewrite, a job accepted with `202` can still end `refused_needs_force` if newly arriving data pushes the rewrite past its accepted ceilings.

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| `field` | body | string | yes | Field name (lowercased before lookup) |
| `to` | body | string | yes | Target type: `BIGINT`, `DOUBLE`, `TIMESTAMP`, `BOOLEAN`, `VARCHAR`, or `SEVERITY` (case-insensitive) |
| `dialect` | body | string | no | For `SEVERITY` only: `otel` (default) or `syslog` for interpreting numerals 1 to 7 |
| `dry_run` | body | boolean | no | Scan and return the plan without rewriting files. Default `false`. |
| `force` | body | boolean | no | Allow a lossy rewrite, or rerun resurrection under the current pin when `to` matches the existing type. Default `false`. |
| `max_nulled_rows` | body | integer | no | With `force`: maximum rows the rewrite may null before cutover is rejected. Defaults to projected nulls plus 10% headroom (minimum 10). |
| `max_ambiguous_rows` | body | integer | no | With `force`: same ceiling for dialect-ambiguous numerals |

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" -H "Content-Type: application/json" \
  --data-binary @- "$TRAWL_URL/api/v1/schema/repin" <<'EOF'
{
  "field": "status",
  "to": "VARCHAR",
  "dry_run": true
}
EOF
```

**Response**

```json
{
  "job": {
    "id": 7, "field": "status", "from_type": "BIGINT", "to_type": "VARCHAR", "dry_run": true, "force": false,
    "status": "succeeded", "requested_by": "ops-key", "started_at": "2026-09-11T08:00:00.000000Z", "finished_at": "2026-09-11T08:00:04.000000Z", "error": null,
    "files_total": 12, "rows_carrying": 900, "projected_nulls": 0, "resurrectable": 34, "affected_bytes": 5242880,
    "files_done": 0, "rows_rewritten": 0, "rows_nulled": 0, "rows_resurrected": 0,
    "ambiguous_numerals": 0, "requires_force": false
  }
}
```

| Field | Type | Description |
| --- | --- | --- |
| `status` | string | `running`, `succeeded`, `failed`, `refused_needs_force`, `blocked`, or `cancelled`. Dry runs end `succeeded`. |
| `files_total`, `rows_carrying`, `projected_nulls`, `resurrectable`, `affected_bytes` | integer | Scan plan: affected files, rows with a stored value, unparseable values under the new type, values recoverable from `_raw`, and bytes temporarily duplicated during rewrite |
| `files_done`, `rows_rewritten`, `rows_nulled`, `rows_resurrected` | integer | Rewrite progress and final counts |
| `dialect` | string | Present only for `SEVERITY` targets |
| `ambiguous_numerals` | integer | Rows containing numerals 1 to 7 that map differently under `otel` and `syslog` |
| `unmapped_samples` | array | Up to 5 sample values the new type cannot parse. Omitted when empty. |
| `liveness` | object | `last_seen` and `service` when a sender is actively writing the field. Omitted otherwise. |
| `requires_force` | boolean | Whether running without `dry_run` would require `force`. Omitted until the plan is recorded. |
| `requires_force_reason` | string | Explanation text. Present when `requires_force` is `true`. |
| `cancel_requested_at`, `cancelled_by` | string | Present once cancellation is requested. On `running` jobs, cancellation is in flight. On `failed` jobs, the process stopped before a file boundary observed the request. |
| `max_nulled_rows`, `max_ambiguous_rows` | integer | Explicit ceilings supplied in the request. Omitted when unset. |
| `accepted_max_nulled_rows`, `accepted_max_ambiguous_rows` | integer | Resolved ceilings enforced at cutover. Omitted on unforced jobs and before the scan finishes. |

**Status codes and errors**

| Status | Code | When |
| --- | --- | --- |
| 200 | none | Dry run finished, or job was canceled while scanning. Inspect `job.status`. |
| 202 | none | Scan and preflight succeeded within `timeout_secs` and the rewrite started (body includes the plan), or the claimed job is still deciding at `timeout_secs` (body is the initial claimed job). Poll [repin status](#repin-status) with `id`. |
| 400 | `bad_request` | Invalid request: envelope or unpinned `field`, unknown `to`, same-type repin without `force`, invalid `dialect`, ceiling without `force`, pin changed before claim, staging on a different filesystem from the data root, or insufficient free disk space |
| 409 | none | Body is a job with `status: "refused_needs_force"` (`requires_force_reason` explains why `force` or higher ceilings are required) |
| 409 | `bad_request` | Another repin is active or cleaning up, or leftover staging exists from an earlier repin. No job is claimed, and the message states whether a restart or manual cleanup is needed. |
| 503 | `service_unavailable` | Ingest is disabled on this node, staging state is unreadable, the job ended `blocked` waiting for the corpus gate, a finished rollup's marker removal is not yet durable, or no job was claimed within `timeout_secs` |
| 503 | `corpus_recovering` | Corpus is unsettled. The job ends `blocked` with the reason in `error`. See [Corpus recovering](/reference/api/#corpus-recovering). |

When a daily rollup has unlinked its marker but has not yet durably fsynced the day directory, repin admission returns `503 service_unavailable`, marks the job `blocked`, and sets both the response message and `job.error` to:

```text
repin is blocked while a finished rollup's marker removal is not yet durable; retry after the next compaction pass
```

Normal reads continue during this state, and each compaction pass retries the directory fsync. See [the removal-sync obligation](/architecture/recovery/#the-removal-sync-obligation).

### Repin status

`GET /api/v1/schema/repin/status` · Permission: `schema_read`, or `schema_write` with `id` for jobs requested by the same key

Without `id`, returns the currently running job, or the newest job of any status (`null` if no repin has ever run). With `id`, returns that specific job even if a newer job has run since. Served on all nodes, including query-only nodes.

Callers polling a `202` response from [repin a field](#repin-a-field) need only `schema_write` when passing `id`. A key with `schema_write` and without `schema_read` can read only jobs it requested. Any other `id` returns `404 not_found` to avoid exposing event samples or other operators' job metadata.

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| `id` | query | integer | no | Specific repin job ID |

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" "$TRAWL_URL/api/v1/schema/repin/status"
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" "$TRAWL_URL/api/v1/schema/repin/status?id=7"
```

**Response**

```json
{ "job": { "id": 7, "field": "status", "status": "running", "files_total": 12, "files_done": 4 } }
```

The `job` object uses the same schema as [repin a field](#repin-a-field).

**Errors**

| Status | Code | When |
| --- | --- | --- |
| 400 | `bad_request` | `id` is not an integer |
| 403 | `forbidden` | Without `id`, the key lacks `schema_read`. With `id`, it lacks both `schema_read` and `schema_write`. |
| 404 | `not_found` | No job matches `id`, or a key with only `schema_write` did not request that job |

### Cancel a running repin

`POST /api/v1/schema/repin/cancel` · Permission: `schema_write`

Requests that the running repin stop at its next file boundary. A `202` response confirms acceptance, not completion: if the job reaches cutover first, it finishes normally and [repin status](#repin-status) reports the final state. See [cancel the repin](/operate/catalog/#cancel-the-repin).

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" -X POST \
  "$TRAWL_URL/api/v1/schema/repin/cancel"
```

**Response**

```json
{ "outcome": "cancelling", "detail": "cancel accepted for the running repin job. ...", "job": { "id": 7, "status": "running", "cancel_requested_at": "2026-09-11T08:01:00.000000Z", "cancelled_by": "ops-key" } }
```

| Field | Type | Description |
| --- | --- | --- |
| `outcome` | string | `cancelling`, `past_point_of_no_return`, or `no_job_running` |
| `detail` | string | Human-readable explanation |
| `job` | object | Target job row. Omitted for `no_job_running` or if the job row could not be read. |

**Status codes and errors**

| Status | Code | When |
| --- | --- | --- |
| 202 | none | `outcome` is `cancelling`. The job cleans up staging files and ends `cancelled` without modifying the corpus. |
| 404 | none | `outcome` is `no_job_running` |
| 409 | none | `outcome` is `past_point_of_no_return`. Cutover has begun and the job will finish. |
| 503 | `service_unavailable` | Ingest is disabled on this node |

## Pin reclamation

### Reclaim dead pins

`POST /api/v1/schema/gc-pins` · Permission: `schema_write`

Deletes catalog pins for fields that are no longer written or present in any live Parquet file. Envelope fields are never reclaimed. Reclamation modifies only catalog metadata, so a field sent again later pins fresh. See [reclaim unused pins](/operate/catalog/#reclaim-unused-pins).

**Parameters**

| Name | In | Type | Required | Description |
| --- | --- | --- | --- | --- |
| `dry_run` | body | boolean | no | Report candidates without deleting pins. Default `false`. |
| `older_than_secs` | body | integer | no | Minimum unobserved age in seconds. Default 30 days (`0` is accepted). `trawld` raises this to the retention horizon if longer. |

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" -H "Content-Type: application/json" \
  --data-binary @- "$TRAWL_URL/api/v1/schema/gc-pins" <<'EOF'
{
  "dry_run": true,
  "older_than_secs": 2592000
}
EOF
```

**Response**

```json
{
  "dry_run": true,
  "decided_at": "2026-09-11T08:00:00.000000Z",
  "requested_older_than_secs": 2592000,
  "retention_floor_secs": 7776000,
  "effective_older_than_secs": 7776000,
  "pins_examined": 3,
  "files_scanned": 12,
  "candidates": [{ "field": "old_field", "type": "VARCHAR", "last_seen": "2026-05-01T00:00:00.000000Z", "services": 1 }],
  "deleted": 0
}
```

| Field | Type | Description |
| --- | --- | --- |
| `decided_at` | string | Timestamp from which the unobserved cutoff is measured |
| `retention_floor_secs` | integer | Active retention horizon in seconds. Omitted when no finite horizon exists. |
| `effective_older_than_secs` | integer | Larger of `requested_older_than_secs` and `retention_floor_secs` |
| `pins_examined` | integer | Pins past the cutoff before scanning Parquet footers |
| `candidates` | array | Dead pins sorted by field name (`last_seen` omitted if never observed) |
| `deleted` | integer | Pins deleted (`0` on a dry run) |

**Errors**

| Status | Code | When |
| --- | --- | --- |
| 409 | `bad_request` | A repin or another reclamation run is active, a Parquet file could not be read reliably, the app-state store stalled for 5 s while the corpus gate was locked, or a repin claimed the catalog during the purge. Nothing was deleted. |
| 503 | `service_unavailable` | Ingest is disabled on this node, the purge timed out before commit after 60 s (nothing deleted), or commit confirmation timed out after 30 s (outcome unknown, so rerun with `dry_run: true` to inspect the catalog) |
