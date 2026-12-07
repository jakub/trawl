---
title: Investigations API
description: Create and manage shared investigations, append keeps, findings, and notes, attach captures as evidence, and control evidence retention.
---

An investigation is a shared, titled workspace where humans and AI agents collaborate on an incident or question. It stores a sequenced log of executed steps, kept evidence rows, findings, and notes. The [`investigation` tool](/reference/mcp/#investigation) in `trawl mcp` wraps these routes.

## Investigations

Investigations belong to the installation rather than to an individual API key. Every key with `query` and `investigation_read` can read every investigation, allowing people and agents to work in the same log under separate keys.

All routes enforce the standard [request count](/reference/configuration/#the-request-limit), interactive [rate limit](/reference/api/#rate-limiting), and [error envelope](/reference/api/#error-envelope). All timestamps use RFC 3339 UTC with microseconds. Standard errors shared across endpoints (such as `401 auth_error`, `429` interactive rate limits, and `503 service_unavailable` when the app-state store is unreachable) follow the [error envelope](/reference/api/#error-envelope) and are omitted from individual route tables unless a route adds specific behavior.

**Authority levels.** Every investigation route requires a combination of permissions:

| Authority | Required permissions | Routes |
|-----------|----------------------|--------|
| Read | `query` and `investigation_read` | List, read, and [kept evidence](#kept-evidence) reads |
| Write | Read plus `investigation_write` | Create, append, overwrite, and [attach a capture](#attach-a-capture-to-an-investigation) |
| Manage | Write plus `server_manage` | Extend retention and delete |

A key with `server_manage` alone cannot extend retention or delete an investigation without the Write permissions. On direct investigation routes, `trawld` verifies authority before parsing the path, query string, or body, so an unauthorized key always receives `403 forbidden`. On the four [attach a capture](#attach-a-capture-to-an-investigation) routes, `trawld` checks `query` first, parses the body to detect the `investigation` field, and then checks Write authority before making any write. Any key with Write authority can close or reopen any investigation. Creator identity is recorded for attribution only and grants no special privilege.

**IDs.** An investigation ID is 32 lowercase hex digits representing a client-generated random 128-bit value. Client-minted IDs let callers safely retry a `PUT` request after a lost response. Any malformed path ID returns `400 bad_request`, and an unknown ID returns `404 not_found` (`investigation not found`).

**Actors.** Every investigation and log entry records the key that wrote it:

| Field | Type | Description |
|-------|------|-------------|
| `prefix` | string | Immutable 8-character key prefix matching [current key](/reference/api/operations/#current-key). |
| `name` | string | Key display name at the time of the write. |

`trawld` copies both values on write so history stays readable even after a key is renamed, revoked, or expired. Actors never expose internal key IDs.

**Sequences and optimistic concurrency.** Every write increments the investigation's `seq` by 1. Each log entry stores `seq` (the sequence that created it, which is also a finding's ID) and `updated_seq` (the sequence of its latest modification). Only a `step` entry changes after creation, when its outcome is written. Creating an investigation starts at sequence `0` and writes no log entry.

Appends (`keep`, `finding`, and `note`) do not require an expected sequence, so concurrent appends succeed independently. Overwrites (`title`, `question`, `status`, and finding status) and retention extensions require `expected_seq`. If the investigation's `seq` has moved, `trawld` rejects the request with `409 sequence_conflict` and includes both sequence numbers in `error.conflict`:

```json
{
  "error": {
    "code": "sequence_conflict",
    "message": "the investigation changed: the request expected sequence 7 and it is now 8; read it again and retry",
    "conflict": { "expected": 7, "current": 8 }
  }
}
```

Read the investigation again and retry with the updated `seq`.

**Status.** An investigation is either `open` or `closed`. A closed investigation rejects all writes with `409 investigation_closed`, except reopening via [overwrite](#overwrite-a-title-question-or-status) and extending retention via [extend evidence retention](#extend-evidence-retention). Attached captures admitted before closing still finish and record their outcomes.

**Field limits.** `trawld` validates all bounds before persisting data and rejects violations with `400 bad_request` specifying the field and limit. Lengths are UTF-8 byte counts, NUL characters are forbidden in all text fields, and required text fields cannot be blank:

| Field | Limit |
|-------|-------|
| `title` | 200 bytes, required |
| `question` | 2,048 bytes, required |
| `scope` | 2,048 bytes |
| Note `text` | 4,096 bytes, required |
| Finding `statement` | 4,096 bytes, required |
| Finding `remaining_question` | 1,024 bytes |
| Finding `references`, `counterevidence` | 32 rows each |
| Keep `rows` | 1 to 200 row indices |
| Keep `reason` | 1,024 bytes, required |
| Attached capture `purpose` | 1,024 bytes |

**Evidence retention.** Kept evidence files follow two timestamps configured in [`[investigation]`](/reference/configuration/#investigation): `retain_until` defaults to 7 days after the last write (`evidence_idle_secs`), and `retain_ceiling` defaults to 30 days after creation (`evidence_ceiling_secs`). Each write slides `retain_until` forward up to `retain_ceiling`. Reads do not slide `retain_until`. Only Manage authority can [extend evidence retention](#extend-evidence-retention) past the ceiling.

Once `retain_until` passes, `trawld` deletes the evidence files while preserving their metadata records and all investigation text (steps, keeps, findings, and notes). Any write arriving after `retain_until` prunes expired evidence first before sliding the clock, so a late write never resurrects expired files.

### List investigations

`GET /api/v1/investigations` · Authority: Read

Lists up to 200 investigations across the installation with no pagination. Open investigations appear first, followed by closed investigations, each group ordered by most recent update first.

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" "$TRAWL_URL/api/v1/investigations"
```

**Response**

```json
{
  "investigations": [
    {
      "id": "6d0c4f7e2a9b41c38e5f0a1b2c3d4e5f",
      "title": "502s on checkout",
      "status": "open",
      "seq": 8,
      "created_at": "2026-10-24T09:00:00.000000Z",
      "updated_at": "2026-10-24T09:41:20.000000Z",
      "created_by": { "prefix": "q7Rk2LmP", "name": "claude-agent" },
      "updated_by": { "prefix": "Hn4vX9aT", "name": "jakub" }
    },
    {
      "id": "0f9e8d7c6b5a49382716a5b4c3d2e1f0",
      "title": "Disk alerts on web-03",
      "status": "closed",
      "seq": 5,
      "created_at": "2026-10-20T14:12:09.000000Z",
      "updated_at": "2026-10-21T08:03:44.000000Z",
      "created_by": { "prefix": "Hn4vX9aT", "name": "jakub" },
      "updated_by": { "prefix": "Hn4vX9aT", "name": "jakub" }
    }
  ]
}
```

Each entry includes the summary fields of an [investigation](#create-an-investigation): `id`, `title`, `status`, `seq`, `created_at`, `updated_at`, `created_by`, and `updated_by`.

**Errors**

| Status | Code | When |
|--------|------|------|
| 403 | `forbidden` | The key lacks `query` or `investigation_read`. |

### Create an investigation

`PUT /api/v1/investigations/{id}` · Authority: Write

Creates an investigation under a client-generated `id`. Sending the same `id` and identical fields from the same key is idempotent and returns `200 OK` with the existing investigation. Sending an existing `id` from a different key or with different fields returns `409 investigation_exists`.

**Parameters**

| Name | In | Type | Required | Description |
|------|----|------|----------|-------------|
| `id` | path | string | yes | Client-minted 32 lowercase hex digit ID. |
| `title` | body | string | yes | Short investigation title. |
| `question` | body | string | yes | Primary question to investigate. |
| `scope` | body | string | no | Optional scope description. Defaults to empty string. |

Unknown body fields are rejected.

**Request**

```json
{
  "title": "502s on checkout",
  "question": "Why does checkout return 502 since 09:00?",
  "scope": "env=prod, service=nginx and shop-api"
}
```

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" \
  -X PUT -H "Content-Type: application/json" \
  --data-binary @request.json \
  "$TRAWL_URL/api/v1/investigations/6d0c4f7e2a9b41c38e5f0a1b2c3d4e5f"
```

**Response**

Returns `201 Created` when newly created, or `200 OK` on an idempotent retry by the same creator with identical fields.

```json
{
  "id": "6d0c4f7e2a9b41c38e5f0a1b2c3d4e5f",
  "title": "502s on checkout",
  "question": "Why does checkout return 502 since 09:00?",
  "scope": "env=prod, service=nginx and shop-api",
  "status": "open",
  "seq": 0,
  "created_at": "2026-10-24T09:00:00.000000Z",
  "updated_at": "2026-10-24T09:00:00.000000Z",
  "retain_until": "2026-10-31T09:00:00.000000Z",
  "retain_ceiling": "2026-11-23T09:00:00.000000Z",
  "created_by": { "prefix": "q7Rk2LmP", "name": "claude-agent" },
  "updated_by": { "prefix": "q7Rk2LmP", "name": "claude-agent" }
}
```

| Field | Type | Description |
|-------|------|-------------|
| `id` | string | Investigation ID. |
| `title`, `question` | string | Current title and question. |
| `scope` | string | Scope description (empty if omitted at creation). |
| `status` | string | `open` or `closed`. |
| `seq` | integer | Latest sequence number. |
| `created_at`, `updated_at` | string | Creation and last-modified timestamps. |
| `retain_until` | string | Timestamp when kept evidence files expire unless slid forward by a write. |
| `retain_ceiling` | string | Upper bound for automatic retention slides (30 days after creation unless extended). |
| `created_by`, `updated_by` | object | [Actors](#investigations) who created and last updated the investigation. |

**Errors**

| Status | Code | When |
|--------|------|------|
| 400 | `bad_request` | Invalid ID format, blank required field, length or NUL violation, unknown field, or invalid JSON. |
| 403 | `forbidden` | The key lacks `query`, `investigation_read`, or `investigation_write`. |
| 409 | `investigation_exists` | An investigation with this ID already exists with a different creator or different fields. |

### Read an investigation

`GET /api/v1/investigations/{id}` · Authority: Read

Returns the investigation metadata and log entries whose `updated_seq` is greater than `since`, ordered by `updated_seq` ascending. Polling clients pass the previous response's `through_seq` as the next `since` to receive every new entry and every newly completed step outcome once.

**Parameters**

| Name | In | Type | Required | Description |
|------|----|------|----------|-------------|
| `id` | path | string | yes | Investigation ID. |
| `since` | query | integer | no | Return entries with `updated_seq` strictly greater than this value. Default `0` (all entries). |
| `limit` | query | integer | no | Maximum entries to return, 1 to 200. Default `100`. |

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" \
  "$TRAWL_URL/api/v1/investigations/6d0c4f7e2a9b41c38e5f0a1b2c3d4e5f?since=3"
```

**Response**

```json
{
  "investigation": {
    "id": "6d0c4f7e2a9b41c38e5f0a1b2c3d4e5f",
    "title": "502s on checkout",
    "question": "Why does checkout return 502 since 09:00?",
    "scope": "env=prod, service=nginx and shop-api",
    "status": "open",
    "seq": 8,
    "created_at": "2026-10-24T09:00:00.000000Z",
    "updated_at": "2026-10-24T09:41:20.000000Z",
    "retain_until": "2026-10-31T09:41:20.000000Z",
    "retain_ceiling": "2026-11-23T09:00:00.000000Z",
    "created_by": { "prefix": "q7Rk2LmP", "name": "claude-agent" },
    "updated_by": { "prefix": "Hn4vX9aT", "name": "jakub" }
  },
  "entries": [
    {
      "seq": 4,
      "updated_seq": 4,
      "actor": { "prefix": "Hn4vX9aT", "name": "jakub" },
      "at": "2026-10-24T09:12:31.000000Z",
      "payload": { "kind": "note", "text": "Deploy 4812 of shop-api went out at 08:58." }
    },
    {
      "seq": 5,
      "updated_seq": 6,
      "actor": { "prefix": "q7Rk2LmP", "name": "claude-agent" },
      "at": "2026-10-24T09:20:02.000000Z",
      "payload": {
        "kind": "step",
        "executed": "earliest=\"2026-10-24T08:20:02.000000Z\" latest=\"2026-10-24T09:20:02.000000Z\" service=shop-api level=error\n| sort -_time, -_ingested",
        "bounds": { "earliest": "2026-10-24T08:20:02.000000Z", "latest": "2026-10-24T09:20:02.000000Z" },
        "request_id": "01JBA5W2Q7Z3N8M4K6P0R9T1V2",
        "query_id": 2214,
        "purpose": "Check whether shop-api logs errors after the deploy",
        "outcome": { "outcome": "success", "result_id": "a1b2c3d4e5f60718293a4b5c6d7e8f90", "rows": 12, "total_rows": 12, "duration_ms": 318 }
      }
    },
    {
      "seq": 7,
      "updated_seq": 7,
      "actor": { "prefix": "q7Rk2LmP", "name": "claude-agent" },
      "at": "2026-10-24T09:31:47.000000Z",
      "payload": {
        "kind": "finding",
        "statement": "The 502s start when shop-api begins refusing database connections after deploy 4812.",
        "status": "hypothesis",
        "references": [
          { "result_id": "4f2a9c1e7b3d40e8a6c5f1d2e3b4a597", "row": 0 },
          { "result_id": "a1b2c3d4e5f60718293a4b5c6d7e8f90", "row": 1 }
        ],
        "counterevidence": [],
        "remaining_question": "Why does the connection pool not recover?"
      }
    },
    {
      "seq": 8,
      "updated_seq": 8,
      "actor": { "prefix": "Hn4vX9aT", "name": "jakub" },
      "at": "2026-10-24T09:41:20.000000Z",
      "payload": { "kind": "finding_status", "finding_seq": 7, "status": "supported" }
    }
  ],
  "through_seq": 8,
  "more": false
}
```

| Field | Type | Description |
|-------|------|-------------|
| `investigation` | object | Investigation metadata matching [create an investigation](#create-an-investigation). |
| `entries` | array | Up to `limit` entries with `updated_seq` greater than `since`, in ascending `updated_seq` order. |
| `entries[].seq` | integer | Sequence number that created the entry (also a finding's ID). |
| `entries[].updated_seq` | integer | Sequence number of the entry's latest update (equals `seq` except for completed steps). |
| `entries[].actor` | object | Actor who wrote the entry (for a step, the key whose request started the capture). |
| `entries[].at` | string | Timestamp when the entry was created. |
| `entries[].payload` | object | Tagged payload discriminated by `kind` (see table below). |
| `through_seq` | integer | Cursor to pass as `since` on the next read. Equals `investigation.seq` when `more` is `false`. |
| `more` | boolean | `true` when additional entries exist beyond `through_seq`. |

**Entry payload kinds**

| `kind` | Source | Fields |
|--------|--------|--------|
| `step` | `trawld`, via [attach a capture](#attach-a-capture-to-an-investigation) | `executed`, optional `bounds` (`earliest`, `latest`, omitted for `from saved`), `request_id` (`X-Request-Id`), `query_id` ([`query_timing`](/architecture/reports-telemetry/#query-timing) ID), optional `purpose`, and optional `outcome` (omitted while running). |
| `keep` | [Append](#append-a-keep-a-finding-or-a-note) | `result_id`, `rows`, and `reason`. |
| `finding` | [Append](#append-a-keep-a-finding-or-a-note) | `statement`, initial `status`, `references`, `counterevidence`, and optional `remaining_question`. |
| `finding_status` | [Overwrite a finding's status](#overwrite-a-findings-status) | `finding_seq` and new `status`. |
| `note` | [Append](#append-a-keep-a-finding-or-a-note) | `text`. |
| `status` | [Overwrite](#overwrite-a-title-question-or-status) | `status` (`open` or `closed`). |
| `title` | [Overwrite](#overwrite-a-title-question-or-status) | `title`. |
| `question` | [Overwrite](#overwrite-a-title-question-or-status) | `question`. |

A finding's effective status is the `status` from its latest `finding_status` entry, or its original `status` if none exists. `trawld` verifies that cited rows exist and are readable, not that they logically prove the finding's statement.

**Step outcome fields**

| Field | Type | Description |
|-------|------|-------------|
| `outcome` | string | `success` (result kept), `refused` (rejected by evidence budget or queue after step creation), `timeout` (deadline exceeded), `failed` (execution failed), `aborted` (client disconnected before commit), or `interrupted` (`trawld` stopped mid-run and marked the step on restart). |
| `code` | string | [Error code](/reference/api/#error-envelope) for `failed`, `timeout`, or `refused` steps. Omitted for `success`, `aborted`, and `interrupted`. |
| `result_id` | string | Kept result ID on `success`. |
| `rows` | integer | Number of captured rows on `success`. |
| `total_rows` | integer | Total rows produced before capture truncation on `success` (matches `result.total_rows`). |
| `duration_ms` | integer | Execution duration in milliseconds when work ran. |

Requests rejected before step creation record no step entry.

**Errors**

| Status | Code | When |
|--------|------|------|
| 400 | `bad_request` | Invalid ID format, `limit` outside 1 to 200, or unknown or non-integer query parameter. |
| 403 | `forbidden` | The key lacks `query` or `investigation_read`. |
| 404 | `not_found` | No investigation exists with this ID. |

### Append a keep, a finding, or a note

`POST /api/v1/investigations/{id}/entries` · Authority: Write

Appends a `keep`, `finding`, or `note` entry to an open investigation. Because appends require no `expected_seq`, concurrent writes from multiple collaborators never conflict.

**Parameters**

| Name | In | Type | Required | Description |
|------|----|------|----------|-------------|
| `id` | path | string | yes | Investigation ID. |
| `kind` | body | string | yes | Entry type: `keep`, `finding`, or `note`. |
| `result_id` | body | string | for `keep` | Captured result ID whose rows to keep. |
| `rows` | body | array | for `keep` | 0-based row indices from `result_id` (1 to 200 entries). |
| `reason` | body | string | for `keep` | Explanation of why the rows matter. |
| `statement` | body | string | for `finding` | Claim or conclusion. |
| `status` | body | string | for `finding` | `hypothesis`, `supported`, `refuted`, or `unresolved`. |
| `references` | body | array | for `finding` | Supporting row citations `{"result_id": "...", "row": N}`. May be empty. |
| `counterevidence` | body | array | no | Contradicting row citations in the same shape. |
| `remaining_question` | body | string | no | Open question remaining after this finding. |
| `text` | body | string | for `note` | Note body. |
| `seen_seq` | body | integer | no | Latest `seq` observed by the caller. When provided, the response includes `activity`. |

The body rejects any field that does not belong to the chosen `kind`.

**Request**

A `keep` entry:

```json
{
  "kind": "keep",
  "result_id": "4f2a9c1e7b3d40e8a6c5f1d2e3b4a597",
  "rows": [0, 4],
  "reason": "The first 502 and the first upstream reset, 40 ms apart"
}
```

A `finding` entry citing rows from two captures:

```json
{
  "kind": "finding",
  "statement": "The 502s start when shop-api begins refusing database connections after deploy 4812.",
  "status": "hypothesis",
  "references": [
    { "result_id": "4f2a9c1e7b3d40e8a6c5f1d2e3b4a597", "row": 0 },
    { "result_id": "a1b2c3d4e5f60718293a4b5c6d7e8f90", "row": 1 }
  ],
  "remaining_question": "Why does the connection pool not recover?",
  "seen_seq": 6
}
```

A `note` entry:

```json
{ "kind": "note", "text": "Deploy 4812 of shop-api went out at 08:58." }
```

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" \
  -H "Content-Type: application/json" \
  --data-binary @request.json \
  "$TRAWL_URL/api/v1/investigations/6d0c4f7e2a9b41c38e5f0a1b2c3d4e5f/entries"
```

**Response**

Returns `201 Created` with the appended entry. For the `finding` request above:

```json
{
  "entry": {
    "seq": 7,
    "updated_seq": 7,
    "actor": { "prefix": "q7Rk2LmP", "name": "claude-agent" },
    "at": "2026-10-24T09:31:47.000000Z",
    "payload": {
      "kind": "finding",
      "statement": "The 502s start when shop-api begins refusing database connections after deploy 4812.",
      "status": "hypothesis",
      "references": [
        { "result_id": "4f2a9c1e7b3d40e8a6c5f1d2e3b4a597", "row": 0 },
        { "result_id": "a1b2c3d4e5f60718293a4b5c6d7e8f90", "row": 1 }
      ],
      "counterevidence": [],
      "remaining_question": "Why does the connection pool not recover?"
    }
  },
  "activity": { "entries": [], "through_seq": 7, "more": false }
}
```

| Field | Type | Description |
|-------|------|-------------|
| `entry` | object | Written log entry, matching the entry format in [read an investigation](#read-an-investigation). |
| `activity` | object | Included when `seen_seq` was sent. Lists entries modified by other keys after `seen_seq` (`entries`, `through_seq`, `more`), returning at most 50 entries and excluding the caller's own writes. |

If `activity.more` is `true`, call [read an investigation](#read-an-investigation) with `since` set to `through_seq` to fetch the remaining entries. `trawld` reads `activity` after committing the entry. If that follow-up read fails, the entry stays committed and `activity` returns an empty `entries` array with `through_seq` equal to `seen_seq` and `more` set to `true`.

Every result cited by a `keep` or `finding` must already be [kept evidence](#kept-evidence) of this investigation or an unexpired temporary capture owned by the calling key, and every cited row index must be below `captured_rows`. Citing an owned temporary capture promotes it to kept evidence in place without copying the file and charges its stored bytes (file plus any `correlation` document) once against the evidence budgets.

Citing a result kept by a different investigation returns `409 bad_request`. Every other invalid citation (nonexistent ID, another key's temporary result, expired or deleted result, or missing temporary file) returns `400 bad_request` with the uniform message `... cites result ID, which is not kept evidence of this investigation` so error text never leaks hidden capture IDs.

**Errors**

| Status | Code | When |
|--------|------|------|
| 400 | `bad_request` | Invalid ID format, blank or over-limit field, NUL character, empty `rows`, malformed or uncitable result citation, out-of-range row index, or invalid JSON. |
| 403 | `forbidden` | The key lacks `query`, `investigation_read`, or `investigation_write`. |
| 404 | `not_found` | No investigation exists with this ID. |
| 409 | `investigation_closed` | The investigation is closed. Reopen it before appending. |
| 409 | `bad_request` | A citation references a result kept by another investigation. |
| 409 | `evidence_budget_exceeded` | Promoting a temporary capture would exceed the investigation or installation evidence budget (message reports the limit and combined kept plus reserved bytes). |
| 429 | `capture_busy` | The query deadline (`[server] timeout_secs`) elapsed while checking evidence budgets or waiting on a database connection, lock, or response during temporary-result promotion. Nothing was written. Includes `Retry-After` (`1` on database wait timeout). |

### Overwrite a title, question, or status

`PATCH /api/v1/investigations/{id}` · Authority: Write

Updates exactly one of `title`, `question`, or `status` if the investigation's current `seq` matches `expected_seq`, appending a corresponding log entry. To update two fields, send two requests using the new `seq` returned by the first. A closed investigation accepts only `"status": "open"`.

**Parameters**

| Name | In | Type | Required | Description |
|------|----|------|----------|-------------|
| `id` | path | string | yes | Investigation ID. |
| `expected_seq` | body | integer | yes | Last `seq` observed by the caller. |
| `seen_seq` | body | integer | no | Latest `seq` observed for `activity` reporting (does not count toward the single-field rule). |
| `title` | body | string | one of three | Replacement title. |
| `question` | body | string | one of three | Replacement question. |
| `status` | body | string | one of three | `open` or `closed`. |

**Request**

```json
{ "expected_seq": 8, "seen_seq": 8, "status": "closed" }
```

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" \
  -X PATCH -H "Content-Type: application/json" \
  --data-binary @request.json \
  "$TRAWL_URL/api/v1/investigations/6d0c4f7e2a9b41c38e5f0a1b2c3d4e5f"
```

**Response**

Returns `200 OK` with the updated investigation, the written entry, and optional `activity`:

```json
{
  "investigation": {
    "id": "6d0c4f7e2a9b41c38e5f0a1b2c3d4e5f",
    "title": "502s on checkout",
    "question": "Why does checkout return 502 since 09:00?",
    "scope": "env=prod, service=nginx and shop-api",
    "status": "closed",
    "seq": 9,
    "created_at": "2026-10-24T09:00:00.000000Z",
    "updated_at": "2026-10-24T10:02:15.000000Z",
    "retain_until": "2026-10-31T10:02:15.000000Z",
    "retain_ceiling": "2026-11-23T09:00:00.000000Z",
    "created_by": { "prefix": "q7Rk2LmP", "name": "claude-agent" },
    "updated_by": { "prefix": "Hn4vX9aT", "name": "jakub" }
  },
  "entry": {
    "seq": 9,
    "updated_seq": 9,
    "actor": { "prefix": "Hn4vX9aT", "name": "jakub" },
    "at": "2026-10-24T10:02:15.000000Z",
    "payload": { "kind": "status", "status": "closed" }
  },
  "activity": { "entries": [], "through_seq": 9, "more": false }
}
```

| Field | Type | Description |
|-------|------|-------------|
| `investigation` | object | Investigation state read in the same transaction as the write, so `investigation.seq` equals `entry.seq`. |
| `entry` | object | The `title`, `question`, or `status` entry written. |
| `activity` | object | Included when `seen_seq` was sent, following the same rules and limits as [append](#append-a-keep-a-finding-or-a-note). |

**Errors**

| Status | Code | When |
|--------|------|------|
| 400 | `bad_request` | Invalid ID, zero or multiple patch fields supplied, blank or over-limit text, NUL character, or invalid JSON. |
| 403 | `forbidden` | The key lacks `query`, `investigation_read`, or `investigation_write`. |
| 404 | `not_found` | No investigation exists with this ID. |
| 409 | `investigation_closed` | The investigation is closed and the patch is not reopening it (checked before `expected_seq`). |
| 409 | `sequence_conflict` | The investigation's `seq` no longer matches `expected_seq`. |

### Overwrite a finding's status

`PUT /api/v1/investigations/{id}/findings/{seq}/status` · Authority: Write

Updates the status of the finding created at `{seq}` on an open investigation if `seq` still matches `expected_seq`. `trawld` appends a new `finding_status` entry without changing the original finding's `updated_seq`.

**Parameters**

| Name | In | Type | Required | Description |
|------|----|------|----------|-------------|
| `id` | path | string | yes | Investigation ID. |
| `seq` | path | integer | yes | Creation `seq` of the target finding. |
| `expected_seq` | body | integer | yes | Last investigation `seq` observed by the caller. |
| `seen_seq` | body | integer | no | Latest `seq` observed for `activity` reporting. |
| `status` | body | string | yes | New status: `hypothesis`, `supported`, `refuted`, or `unresolved`. |

**Request**

```json
{ "expected_seq": 7, "seen_seq": 6, "status": "supported" }
```

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" \
  -X PUT -H "Content-Type: application/json" \
  --data-binary @request.json \
  "$TRAWL_URL/api/v1/investigations/6d0c4f7e2a9b41c38e5f0a1b2c3d4e5f/findings/7/status"
```

**Response**

Returns the written `finding_status` entry and optional `activity` in the same shape as [append](#append-a-keep-a-finding-or-a-note). In this example, `activity` contains the finding another key added after sequence 6:

```json
{
  "entry": {
    "seq": 8,
    "updated_seq": 8,
    "actor": { "prefix": "Hn4vX9aT", "name": "jakub" },
    "at": "2026-10-24T09:41:20.000000Z",
    "payload": { "kind": "finding_status", "finding_seq": 7, "status": "supported" }
  },
  "activity": {
    "entries": [
      {
        "seq": 7,
        "updated_seq": 7,
        "actor": { "prefix": "q7Rk2LmP", "name": "claude-agent" },
        "at": "2026-10-24T09:31:47.000000Z",
        "payload": {
          "kind": "finding",
          "statement": "The 502s start when shop-api begins refusing database connections after deploy 4812.",
          "status": "hypothesis",
          "references": [
            { "result_id": "4f2a9c1e7b3d40e8a6c5f1d2e3b4a597", "row": 0 },
            { "result_id": "a1b2c3d4e5f60718293a4b5c6d7e8f90", "row": 1 }
          ],
          "counterevidence": [],
          "remaining_question": "Why does the connection pool not recover?"
        }
      }
    ],
    "through_seq": 8,
    "more": false
  }
}
```

**Errors**

| Status | Code | When |
|--------|------|------|
| 400 | `bad_request` | Invalid ID, non-integer `{seq}`, or invalid JSON body. |
| 403 | `forbidden` | The key lacks `query`, `investigation_read`, or `investigation_write`. |
| 404 | `not_found` | Investigation does not exist, or `{seq}` is not a finding in this investigation (`finding not found or unauthorized`). |
| 409 | `investigation_closed` | The investigation is closed. |
| 409 | `sequence_conflict` | The investigation's `seq` no longer matches `expected_seq`. |

### Extend evidence retention

`PUT /api/v1/investigations/{id}/retention` · Authority: Manage

Extends `retain_until` (and raises `retain_ceiling` to match if `retain_until` is later) when the investigation's `seq` equals `expected_seq`. This operation works on both open and closed investigations, increments `seq` without adding a log entry, never shortens retention, and cannot restore evidence files that were already pruned.

**Parameters**

| Name | In | Type | Required | Description |
|------|----|------|----------|-------------|
| `id` | path | string | yes | Investigation ID. |
| `expected_seq` | body | integer | yes | Last investigation `seq` observed by the caller. |
| `retain_until` | body | string | yes | RFC 3339 UTC timestamp (such as `2026-12-31T00:00:00Z`) at or after both now and the current `retain_until`. |

**Request**

```json
{ "expected_seq": 9, "retain_until": "2026-12-31T00:00:00Z" }
```

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" \
  -X PUT -H "Content-Type: application/json" \
  --data-binary @request.json \
  "$TRAWL_URL/api/v1/investigations/6d0c4f7e2a9b41c38e5f0a1b2c3d4e5f/retention"
```

**Response**

```json
{
  "id": "6d0c4f7e2a9b41c38e5f0a1b2c3d4e5f",
  "title": "502s on checkout",
  "question": "Why does checkout return 502 since 09:00?",
  "scope": "env=prod, service=nginx and shop-api",
  "status": "closed",
  "seq": 10,
  "created_at": "2026-10-24T09:00:00.000000Z",
  "updated_at": "2026-10-25T08:15:00.000000Z",
  "retain_until": "2026-12-31T00:00:00.000000Z",
  "retain_ceiling": "2026-12-31T00:00:00.000000Z",
  "created_by": { "prefix": "q7Rk2LmP", "name": "claude-agent" },
  "updated_by": { "prefix": "Op5mW2cE", "name": "alice-ops" }
}
```

**Errors**

| Status | Code | When |
|--------|------|------|
| 400 | `bad_request` | Invalid ID, non-UTC or unparseable `retain_until`, timestamp in the past or earlier than current `retain_until`, or invalid JSON. |
| 403 | `forbidden` | The key lacks `server_manage` or any Write permission. |
| 404 | `not_found` | No investigation exists with this ID. |
| 409 | `sequence_conflict` | The investigation's `seq` no longer matches `expected_seq`. |

### Delete an investigation

`DELETE /api/v1/investigations/{id}` · Authority: Manage

Permanently deletes an investigation, its log entries, and its kept evidence files, returning `204 No Content`. `trawld` rejects deletion while any attached step is still running so every step records an outcome first. After deletion, kept results stop being shared evidence: other keys receive `404 not_found`, and the capturing key receives `410 result_gone` until the tombstone expires.

**Parameters**

| Name | In | Type | Required | Description |
|------|----|------|----------|-------------|
| `id` | path | string | yes | Investigation ID. |

**Request**

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" -X DELETE \
  "$TRAWL_URL/api/v1/investigations/6d0c4f7e2a9b41c38e5f0a1b2c3d4e5f"
```

**Errors**

| Status | Code | When |
|--------|------|------|
| 400 | `bad_request` | Invalid ID format. |
| 403 | `forbidden` | The key lacks `server_manage` or any Write permission. |
| 404 | `not_found` | No investigation exists with this ID. |
| 409 | `bad_request` | An attached step is still running. Retry once the step completes. |

### Attach a capture to an investigation

`POST /api/v1/results`, `POST /api/v1/results/context`, `POST /api/v1/results/sightings`, or `POST /api/v1/results/compare` (with `investigation`) · Authority: Write

Including an `investigation` object on any [capture](/reference/api/captures/#capture-a-result) or [correlation read](/reference/api/captures/#correlation-reads) attaches the execution to that investigation. `trawld` appends a `step` entry, stores the result directly as `kept` evidence (with no `expires_at`), and adds `step_seq` and optional `activity` to the response.

**Parameters**

In addition to the route's own parameters:

| Name | In | Type | Required | Description |
|------|----|------|----------|-------------|
| `investigation.id` | body | string | yes | Target investigation ID. |
| `investigation.seen_seq` | body | integer | no | Latest `seq` observed by the caller. When set, the response includes `activity`. |
| `investigation.purpose` | body | string | no | Optional explanation of why the query ran (at most 1,024 bytes), recorded on the step. |

`investigation` rejects unknown fields.

**Request (search capture)**

```json
{
  "query": "service=shop-api level=error",
  "window": { "last": "1h" },
  "investigation": {
    "id": "6d0c4f7e2a9b41c38e5f0a1b2c3d4e5f",
    "seen_seq": 3,
    "purpose": "Check whether shop-api logs errors after the deploy"
  }
}
```

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" \
  -H "Content-Type: application/json" \
  --data-binary @request.json \
  "$TRAWL_URL/api/v1/results"
```

**Response (search capture)**

```json
{
  "result": {
    "id": "a1b2c3d4e5f60718293a4b5c6d7e8f90",
    "query": "service=shop-api level=error",
    "executed_query": "earliest=\"2026-10-24T08:20:02.000000Z\" latest=\"2026-10-24T09:20:02.000000Z\" service=shop-api level=error\n| sort -_time, -_ingested",
    "source": "live",
    "shape": "events",
    "earliest": "2026-10-24T08:20:02.000000Z",
    "latest": "2026-10-24T09:20:02.000000Z",
    "created_at": "2026-10-24T09:20:02.329114Z",
    "state": "kept",
    "columns": [
      { "name": "_time", "type": "timestamp", "stored_as": "native" },
      { "name": "_ingested", "type": "timestamp", "stored_as": "native" },
      { "name": "service", "type": "string", "stored_as": "native" },
      { "name": "message", "type": "string", "stored_as": "native" },
      { "name": "_raw", "type": "string", "stored_as": "native" }
    ],
    "captured_rows": 12,
    "total_rows": 12,
    "wire_bytes": 4310,
    "file_bytes": 6144,
    "truncated": false,
    "column_facts": [
      { "nulls": 0, "distinct": 6, "distinct_capped": true, "min": { "type": "string", "value": "2026-10-24T08:58:41.112003Z" }, "max": { "type": "string", "value": "2026-10-24T09:19:57.004512Z" } },
      { "nulls": 0, "distinct": 6, "distinct_capped": true },
      { "nulls": 0, "distinct": 1, "distinct_capped": false, "values": [{ "value": { "type": "string", "value": "shop-api" }, "count": 12 }] },
      { "nulls": 0, "distinct": 2, "distinct_capped": false, "values": [{ "value": { "type": "string", "value": "db pool exhausted: connection refused" }, "count": 11 }, { "value": { "type": "string", "value": "health check failed" }, "count": 1 }] },
      { "nulls": 0, "distinct": 6, "distinct_capped": true }
    ],
    "format_version": 1,
    "investigation_id": "6d0c4f7e2a9b41c38e5f0a1b2c3d4e5f"
  },
  "execution": { "started_at": "2026-10-24T09:20:02.011205Z", "duration_ms": 318 },
  "activity": {
    "entries": [
      {
        "seq": 4,
        "updated_seq": 4,
        "actor": { "prefix": "Hn4vX9aT", "name": "jakub" },
        "at": "2026-10-24T09:12:31.000000Z",
        "payload": { "kind": "note", "text": "Deploy 4812 of shop-api went out at 08:58." }
      }
    ],
    "through_seq": 6,
    "more": false
  },
  "step_seq": 5
}
```

Failed attached captures do not return `activity`.

**Request (correlation read)**

Correlation reads attach identically. This `sightings` read continues from `through_seq` 6:

```json
{
  "literal": "10.0.4.17",
  "window": { "last": "24h" },
  "investigation": {
    "id": "6d0c4f7e2a9b41c38e5f0a1b2c3d4e5f",
    "seen_seq": 6,
    "purpose": "Find where the client behind the errors appears"
  }
}
```

```bash
curl --fail-with-body --config "$TRAWL_CURL_CONFIG" \
  -H "Content-Type: application/json" \
  --data-binary @sightings-request.json \
  "$TRAWL_URL/api/v1/results/sightings"
```

**Response (correlation read)**

Returns a standard [sightings response](/reference/api/captures/#find-where-a-literal-appears) with `state: "kept"`, `investigation_id`, `step_seq`, and `activity`:

```json
{
  "result": {
    "id": "c4d5e6f708192a3b4c5d6e7f80910a1b",
    "query": "\"10.0.4.17\"\n| eventstats count() as sighting_count, min(_time) as sighting_first, max(_time) as sighting_last by service, env",
    "executed_query": "earliest=\"2026-10-23T09:24:11.000000Z\" latest=\"2026-10-24T09:24:11.000000Z\" \"10.0.4.17\"\n| eventstats count() as sighting_count, min(_time) as sighting_first, max(_time) as sighting_last by service, env\n| sort -_time, -_ingested",
    "source": "live",
    "shape": "events",
    "earliest": "2026-10-23T09:24:11.000000Z",
    "latest": "2026-10-24T09:24:11.000000Z",
    "created_at": "2026-10-24T09:24:11.502318Z",
    "state": "kept",
    "columns": [
      { "name": "_time", "type": "timestamp", "stored_as": "native" },
      { "name": "_ingested", "type": "timestamp", "stored_as": "native" },
      { "name": "env", "type": "string", "stored_as": "native" },
      { "name": "service", "type": "string", "stored_as": "native" },
      { "name": "message", "type": "string", "stored_as": "native" },
      { "name": "remote_addr", "type": "string", "stored_as": "native" },
      { "name": "_raw", "type": "string", "stored_as": "native" },
      { "name": "sighting_count", "type": "integer", "stored_as": "native" },
      { "name": "sighting_first", "type": "timestamp", "stored_as": "native" },
      { "name": "sighting_last", "type": "timestamp", "stored_as": "native" }
    ],
    "captured_rows": 214,
    "total_rows": 214,
    "wire_bytes": 71840,
    "file_bytes": 16384,
    "truncated": false,
    "column_facts": [
      { "nulls": 0, "distinct": 6, "distinct_capped": true, "min": { "type": "string", "value": "2026-10-23T09:31:07.220118Z" }, "max": { "type": "string", "value": "2026-10-24T09:23:58.114207Z" } },
      { "nulls": 0, "distinct": 6, "distinct_capped": true },
      { "nulls": 0, "distinct": 1, "distinct_capped": false, "values": [{ "value": { "type": "string", "value": "prod" }, "count": 214 }] },
      { "nulls": 0, "distinct": 2, "distinct_capped": false, "values": [{ "value": { "type": "string", "value": "nginx" }, "count": 206 }, { "value": { "type": "string", "value": "sshd" }, "count": 8 }] },
      { "nulls": 0, "distinct": 6, "distinct_capped": true },
      { "nulls": 8, "distinct": 1, "distinct_capped": false, "values": [{ "value": { "type": "string", "value": "10.0.4.17" }, "count": 206 }] },
      { "nulls": 0, "distinct": 6, "distinct_capped": true },
      { "nulls": 0, "distinct": 2, "distinct_capped": false, "values": [{ "value": { "type": "integer", "value": "206" }, "count": 206 }, { "value": { "type": "integer", "value": "8" }, "count": 8 }] },
      { "nulls": 0, "distinct": 2, "distinct_capped": false, "values": [{ "value": { "type": "string", "value": "2026-10-23T09:31:07.220118Z" }, "count": 206 }, { "value": { "type": "string", "value": "2026-10-23T22:05:41.337019Z" }, "count": 8 }] },
      { "nulls": 0, "distinct": 2, "distinct_capped": false, "values": [{ "value": { "type": "string", "value": "2026-10-24T09:23:58.114207Z" }, "count": 206 }, { "value": { "type": "string", "value": "2026-10-24T03:12:09.882340Z" }, "count": 8 }] }
    ],
    "format_version": 1,
    "investigation_id": "6d0c4f7e2a9b41c38e5f0a1b2c3d4e5f",
    "kind": "sightings",
    "correlation": {
      "kind": "sightings",
      "literal": "10.0.4.17",
      "matches_total": 214,
      "captured": 214,
      "groups": [
        { "env": "prod", "service": "nginx", "count": 206, "first_seen": "2026-10-23T09:31:07.220118Z", "last_seen": "2026-10-24T09:23:58.114207Z" },
        { "env": "prod", "service": "sshd", "count": 8, "first_seen": "2026-10-23T22:05:41.337019Z", "last_seen": "2026-10-24T03:12:09.882340Z" }
      ],
      "fields": [
        { "field": "remote_addr", "rows": 206 },
        { "field": "message", "rows": 8 }
      ],
      "fields_omitted": 0,
      "raw_only_rows": 0,
      "denominators": { "field_counts_over": 214, "service_counts_over": 214 },
      "follow_ups": [
        "\"10.0.4.17\" service=nginx",
        "\"10.0.4.17\"\n| timechart span=1h count() by service"
      ]
    }
  },
  "execution": { "started_at": "2026-10-24T09:24:11.003417Z", "duration_ms": 499 },
  "activity": { "entries": [], "through_seq": 8, "more": false },
  "step_seq": 7
}
```

For an attached correlation read, `trawld` persists the `correlation` document alongside the capture file and counts both against the evidence budgets.

**Execution lifecycle**

Attached captures run these checks in order on top of standard capture validation:

1. **Authority.** `trawld` checks `query` before parsing the body, then checks Write authority once the body parses as valid JSON and contains `investigation`.
2. **Input validation.** `trawld` validates `purpose`, route-specific correlation checks (including `context` focus lookup), and [capture bounds](/reference/api/captures/#bounds). Failures here reject before creating a step.
3. **Step creation.** Each key has a slot share of `[capture] per_key_running + queue_depth` in-flight steps. If all slots are occupied, `trawld` immediately returns `429 capture_busy` (`Retry-After: 1`) without creating a step. Otherwise, `trawld` appends the `step` entry (rejecting unknown investigations with `404` and closed ones with `409 investigation_closed`, and returning `429 capture_busy` if the capture deadline elapses while waiting on the app-state store).
4. **Evidence budget reservation.** Instead of temporary capture quotas, `trawld` reserves 8 MiB (`[capture] max_file_bytes`) against the investigation evidence budget (default 64 MiB) and the installation evidence budget (default 1 GiB). Exceeding either budget returns `409 evidence_budget_exceeded` (not `429`, because evidence frees only on retention expiration or deletion) and records a `refused` step outcome. On commit, `trawld` adjusts the charge to the actual stored bytes of the file and any `correlation` document.
5. **Outcome recording.**
   - `trawld` writes the step outcome (`success`, `refused`, `timeout`, `failed`, or `aborted`) once when work finishes, even if the HTTP client disconnects before commit. On `success`, the kept result, step outcome, and incremented `seq` commit in a single transaction so `updated_seq` is greater than `seq`.
   - Detached outcomes (such as `aborted`) are written asynchronously in the background and retried if the app-state store is temporarily busy or locked.
   - Any step still running when `trawld` stops is marked `interrupted` on the next startup.

**Errors**

Every error from [capture a result](/reference/api/captures/#capture-a-result) applies, plus these attachment-specific errors:

| Status | Code | When |
|--------|------|------|
| 400 | `bad_request` | Malformed `investigation.id`, `purpose` exceeding 1,024 bytes or containing NUL, or unknown field in `investigation`. |
| 403 | `forbidden` | The key lacks `query`, `investigation_read`, or `investigation_write`. |
| 404 | `not_found` | No investigation exists with this ID. |
| 409 | `investigation_closed` | The investigation is closed. |
| 409 | `evidence_budget_exceeded` | Investigation or installation evidence budget cannot fit the 8 MiB reservation. |
| 429 | `capture_busy` | The key's in-flight step share is full, or the capture deadline elapsed while writing the step to the app-state store. Includes `Retry-After: 1`. |

### Kept evidence

A kept result is a [captured result](/reference/api/captures/) with `state: "kept"`, an `investigation_id`, and no `expires_at`. Its file stays in the [results root](/reference/configuration/#the-results-root) until the investigation's `retain_until` passes, without copying when promoted from a temporary capture. Evidence budgets count each kept result's stored bytes (file plus any `correlation` document) once, regardless of how many keeps or findings cite it. Before checking a new reservation, `trawld` prunes any evidence whose investigation is already past `retain_until`.

Any key with `query` and `investigation_read` can read any investigation's kept results through [read a page](/reference/api/captures/#read-a-page-of-a-captured-result) and [read one cell](/reference/api/captures/#read-one-cell-of-a-captured-result), regardless of which key created them. Another key's unkept temporary capture remains hidden and returns `404 not_found`.

When `retain_until` passes, `trawld` transitions the result's state to `pruned` and removes its file and `correlation` document. Subsequent reads return `410 result_gone` with the message `the investigation's evidence retention ended, so this result's file was removed; the findings that cite it remain`. This applies across the hourly sweep, startup sweep, post-deadline writes, and on-demand reads hitting an expired kept result. Pruned evidence continues returning `410 result_gone` for as long as its investigation exists so citations in findings remain identifiable.

Kept results survive restarts, do not appear in [list captured results](/reference/api/captures/#list-captured-results) (which lists only the calling key's temporary captures), and do not count against temporary [capture quotas](/reference/api/captures/#admission-and-quotas).
