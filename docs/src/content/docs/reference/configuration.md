---
title: Configuration reference
description: Reference for trawld, trawl-web, and trawl client configuration keys, environment variables, limits, and diagnostics.
---

`trawld` and `trawl-web` read one shared TOML configuration file, located at `~/.trawl/trawld.toml` by default or `/etc/trawl/trawld.toml` in packaged installations. The `trawl` CLI and TUI read `~/.config/trawl/config.toml`.

## Sections at a glance

| File | Section | Purpose |
|------|---------|---------|
| `trawld.toml` | [`[server]`](#server) | HTTPS listener, query limits, TLS, rate limits, and logging |
| `trawld.toml` | [`[data]`](#data) | Parquet corpus directory |
| `trawld.toml` | [`[auth]`](#auth) | Fleet keystore connection and audit polling |
| `trawld.toml` | [`[ingest]`](#ingest) | HTTP ingest, WAL, hot buffer, compaction, and derivation sources |
| `trawld.toml` | [`[retention]`](#retention) | Age-based and disk-pressure retention policies |
| `trawld.toml` | [`[scheduler]`](#scheduler) | Scheduled query polling, retention, and catch-up limits |
| `trawld.toml` | [`[capture]`](#capture) | Captured result size, TTL, and concurrency limits |
| `trawld.toml` | [`[investigation]`](#investigation) | Investigation evidence retention and byte budgets |
| `trawld.toml` | [`[syslog]`](#syslog) | Native UDP and TCP syslog listener |
| `trawld.toml` | [`[web]`](#web) | `trawl-web` session proxy, TLS verification, and browser origins |
| `trawld.toml` | [`[web.mcp]`](#webmcp) | `trawl-web` MCP listener over stateless streamable HTTP |
| `trawld.toml` | [`[storage]`](#storage) | Trawl app-state database connection |
| `config.toml` | [`[server]`](#default-connection-server) | Default CLI and TUI server connection |
| `config.toml` | [`[profiles.<name>]`](#profilesname) | Named CLI, TUI, and MCP server profiles |
| `config.toml` | [`[ui]`](#ui) | Terminal UI appearance and display time zone |
| `config.toml` | [`[tail]`](#tail) | Live tail buffer size |

## Minimal server configuration

Only four settings have no working default: `[data] path`, a Fleet keystore URL, an app-state database URL, and `[web] public_origins`.

```toml
[server]
http_addr = "0.0.0.0:5514"

[data]
path = "/var/lib/trawl/data"

[auth]
database_url = "postgres://fleet:CHANGE_ME@db.example.com:5432/fleet"

[storage]
database_url = "postgres://trawl:CHANGE_ME@db.example.com:5432/trawl"

[web]
public_origins = ["https://trawl.example.com"]
cookie_secret_path = "/var/lib/trawl/web.cookie"
```

## Server configuration

Pass a configuration file to `trawld` with `--config` or `TRAWL_CONFIG`:

```bash
trawld --config /etc/trawl/trawld.toml
```

### Validate without starting the daemon

```bash
trawld --check-config --config /etc/trawl/trawld.toml
```

Check mode requires an explicit `--config` path or `TRAWL_CONFIG`. It validates TOML syntax, setting names and types, config constraints, ingest derivation settings, syslog peer settings, and the presence of both database URLs. It exits with code `0` when valid and a nonzero code on error.

Check mode applies environment overrides the same way startup does, but it performs no I/O outside reading the configuration file. It does not connect to databases, bind listeners, generate keys or certificates, start crash capture, write data or log files, or verify credentials, network reachability, certificate contents, or filesystem permissions.

All typed sections reject unknown keys, including nested sections. Dynamic tables (`retention.env.<name>`, `syslog.source_service_map`, and `syslog.sender_timezones`) accept operator-defined keys, but retention entries still reject unknown fields and syslog keys must be valid IP addresses. Validation errors identify the setting path without printing values or surrounding configuration text.

### Server environment variables

| Variable | Description |
|----------|-------------|
| `TRAWL_CONFIG` | Config file path. Equivalent to `--config` |
| `TRAWL_QUERY_LOG` | NDJSON query debug log path. Overrides `[server] query_log` |
| `TRAWL_HTTP_ADDR` | HTTPS listen address. Overrides `[server] http_addr` |
| `FLEET_DATABASE_URL` | Fleet keystore PostgreSQL URL. Overrides `[auth] database_url` |
| `TRAWL_DATABASE_URL` | Trawl app-state PostgreSQL URL. Overrides `[storage] database_url` |
| `RUST_LOG` | Tracing filter. Unset or invalid values use the packaged filter, and an invalid value logs one warning. See [restore missing log lines](/operate/health/#restore-missing-log-lines) |

`trawld` ignores `DATABASE_URL`, which is used by `fleet-admin`.

### Value syntax

Byte-size keys accept an integer byte count or a string with a 1024-based suffix (`B`, `K`, `M`, `G`, or `T`). Variants such as `KB`, `KiB`, and lowercase forms mean the same thing, and decimals such as `"1.5G"` are valid.

```toml
max_body_bytes = "16M"   # 16 * 1024 * 1024 = 16777216
```

Path keys expand a leading `~/` to `$HOME/` at startup.

### `[server]`

Configures the HTTPS listener, query limits, TLS, and logging.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `http_addr` | string | `"127.0.0.1:5514"` | HTTPS listen address |
| `timeout_secs` | integer | `30` | Query deadline in seconds, measured from authentication and including queue waits |
| `max_concurrent_queries` | integer | *(CPU count, max 8)* | DuckDB executor pool size (defaults to 4 if CPU count is unreadable). Must be greater than `0` |
| `query_scratch_dir` | path | `<data.path>.query-scratch` | Directory for query spill, hot-buffer snapshots, and export or capture staging. See [query scratch and budgets](#query-scratch-and-budgets) |
| `results_dir` | path | `<data.path>.results` | Directory for [captured results](/reference/api/captures/). See [the results root](#the-results-root) |
| `link_origin` | string | *(none)* | Browser origin prepended to Search links (for example, `"https://trawl.example.com"`). Set by `config.server.linkOrigin` on Helm |
| `query_spill_max_bytes` | byte size | `"4GiB"` | Shared spill cap in `query_scratch_dir` across all queries. Must be greater than `0` |
| `query_memory_limit` | byte size | `"2GiB"` | DuckDB memory limit for the query database. Must be greater than `0` |
| `query_threads` | integer | `4` | DuckDB worker threads for the query database, independent of `max_concurrent_queries`. Must be greater than `0` |
| `max_result_rows` | integer | `100000` | Maximum rows returned by a single query |
| `max_export_rows` | integer | `1000000` | Maximum rows returned by an export (independent of `max_result_rows`) |
| `max_request_body_bytes` | byte size | `"128K"` | Request body limit on all routes except `/api/v1/ingest`, `/api/v1/health`, and `/metrics` |
| `max_concurrent_requests` | integer | `32` | Maximum in-flight requests on the HTTPS listener (`1` to `65536`). See [the request limit](#the-request-limit) |
| `shutdown_drain_secs` | integer | `30` | Graceful shutdown wait time in seconds for in-flight requests |
| `log_file` | path | *(none)* | Owner-only JSON log file, opened only when `[ingest] enabled` or `internal_telemetry` is `false` |
| `tls_cert_path` | path | *(generated)* | Path to PEM certificate file |
| `tls_key_path` | path | *(generated)* | Path to PEM private key file |
| `tls_reload_interval_secs` | integer | `300` | Interval in seconds to poll certificate files for updates. `0` disables reloading |
| `query_log` | path | *(none)* | NDJSON query debug log path. See [the query debug log](#the-query-debug-log) |
| `query_log_max_bytes` | byte size | `"100M"` | Size cap for `query_log`, retaining one `<path>.1` rollover file. `0` disables rollover |
| `cors_allowed_origins` | string array | `[]` | Allowed CORS origins. An empty list sends no CORS headers |
| `schema_cache_ttl_secs` | integer | `60` | Cache lifetime for unscoped `GET /schema`, `/schema/values`, and background schema refresh. Must be greater than `0` |
| `max_query_history` | integer | `1000` | Completed queries retained in the in-memory ring buffer |
| `max_sse_connections` | integer | `32` | Maximum concurrent SSE streams before `trawld` returns `429` |
| `monitor_refresh_ms` | integer | `1000` | Refresh interval for the TTY monitor dashboard. Must be greater than `0` |

Behavior details for `[server]` keys:

- **Zero values.** `0` disables a limit only where the table explicitly says so.
- **TLS generation.** Set both `tls_cert_path` and `tls_key_path`, or omit both. When omitted, `trawld` generates a self-signed ECDSA P-256 certificate at startup with SANs for `localhost`, `127.0.0.1`, and `::1`. Using `state_dir` as the parent of `[data] path`, `trawld` writes the certificate to `{state_dir}/tls/cert.pem` (mode `0644` in a `0755` directory) and the private key to `{state_dir}/tls-key/key.pem` (in a `0700` directory).
- **Query timeouts.** `timeout_secs` covers queue waits, execution, and best-effort history writes, but not request-body reading or response delivery. Expiry before execution starts returns `503`, and expiry after execution starts returns `504`. A timed-out worker keeps its executor permit until it finishes. See [diagnose a 503 or 504 from a query](/operate/health/#diagnose-a-503-or-504-from-a-query).
- **Search link origin.** `link_origin` is used by the [MCP server](/reference/mcp/#the-search-url) to build clickable Search URLs. `trawld` never derives an origin from `Host`, `X-Forwarded-*`, or `Forwarded` headers, and emits no link when `link_origin` is unset. Valid values use `https` (or `http` for loopback hosts `localhost`, `127.0.0.0/8`, and `::1`), a host, and an optional port. `trawld` strips one trailing `/` and rejects userinfo, paths, queries, and fragments.
- **Request body limits.** `trawld` checks route permissions before reading a request body, so an unauthorized key receives `403` without consuming body memory. `/api/v1/ingest` uses `[ingest] max_body_bytes`, while `/api/v1/health` and `/metrics` read no body.
- **Log file.** When both `[ingest] enabled` and `internal_telemetry` are `true`, `trawld` sends server events through the ingest pipeline and does not open `log_file`. File logging begins after database and storage admission, and earlier JSON events go to stderr. `log_file` must not alias the data root's `EPOCH`, `CATALOG`, or `REPIN` markers. `trawld` creates it with mode `0600`, tightens looser permissions on open, and fails startup if the path is a symlink, owned by another user, or cannot be restricted to its owner.
- **Schema cache.** A `?service=` schema read always bypasses `schema_cache_ttl_secs`.
- **Shared query memory.** Every permit in `max_concurrent_queries` shares `query_memory_limit` and `query_spill_max_bytes`. A query that exceeds either limit fails with `503` `query_resource_exhausted`.

#### The request limit

`max_concurrent_requests` limits in-flight requests across all routes and methods on `trawld`'s HTTPS listener, including unmatched paths and `405` responses. `trawld` uses HTTP/1.1 only, so each request on a connection counts once. Syslog and `trawl-web` have separate limits. Values outside `1` to `65536` fail startup with an error referencing `server.max_concurrent_requests`.

When the limit is full, `trawld` rejects new requests immediately without queuing, reading the body, or running the handler. It returns `503` with error code `request_limit_reached`, `Cache-Control: no-store`, no `Retry-After` header, and the message:

```text
trawld is at its HTTP request limit ([server] max_concurrent_requests); the request was not processed; retry later with backoff
```

Because `trawld` closes or rejects the request before reading the body, an uploading client may observe a connection reset instead of `503`. This check runs before `401`, `403`, `404`, `405`, `413`, and `429`.

Two fixed allowances operate alongside `max_concurrent_requests`. Neither can be configured, and no allowance borrows from another:

- **Probe allowance (3 requests).** Covers `GET` and `HEAD` on `/api/v1/health` and `/metrics` so liveness probes, readiness probes, Prometheus scrapes, doctor checks, and browser health reads can reach `trawld` under load. Exhausting it returns `503` `request_limit_reached` with the message `trawld is at its HTTP probe allowance; the request was not processed; retry later with backoff`.
- **Control allowance (4 requests).** Covers `GET` and `HEAD` on `/api/v1/queries` and `DELETE` on `/api/v1/queries/{id}` so operators can list and cancel queries under load. Exhausting it returns `503` `request_limit_reached` with the message `trawld is at its HTTP control allowance; the request was not processed; retry later with backoff`.

`trawld` assigns each request to an allowance based on the matched route and method, never raw paths, query strings, or headers. Authentication, rate limits, and ownership checks still apply. Because allowances are acquired before authentication (to bound token verification work), callers with invalid tokens can fill the probe or control allowances. Mitigate floods at the network layer.

Request counting follows four lifecycle rules:

- **Standard requests.** A request occupies a slot from arrival until `trawld` produces response headers or the client disconnects. Response streaming, established SSE streams, queries, and exports do not occupy slots after response headers or disconnect.
- **Ingest work after disconnect.** Decoding an ingest body, writing and finalizing the ingest WAL, and building an [ingest preview](/reference/api/query-ingest/#preview-ingest) report keep their slot until finished, even if the client disconnects, because they still retain the request body in memory.
- **Investigation writes after disconnect.** Attached capture step admission (including writing an `aborted` outcome) and promoting a cited result into an investigation also keep their slot until finished, up to `[capture] deadline_secs`. Before commit, database waits, transaction starts, statements, and rollbacks stop at the deadline, closing any connection with an unanswered query or no time to roll back. A commit already sent before the deadline finishes normally. Removing pruned evidence files runs outside the request slot.
- **Background step outcomes and per-key lanes.** `trawld` writes detached step outcomes sequentially on at most one database connection, bounding each attempt by `[capture] deadline_secs` (except an in-flight commit) and retrying stalled attempts in rotation. Each API key may have at most `[capture] per_key_running + queue_depth` pending step outcomes. Additional attached captures from that key immediately return `429` `capture_busy` with `Retry-After: 1` without appending a step or occupying a request slot, isolating stalled keys from other keys.

`max_concurrent_requests` bounds in-flight body memory rather than total process memory. At the defaults, 32 ingest requests can buffer up to `32 * (16 MiB + 16 MiB)` = `1 GiB` for wire and decoded bodies. Token verification adds a separate ceiling of 4 concurrent Argon2id checks at 128 MiB each (`512 MiB`). Size `max_concurrent_requests` alongside `[ingest] max_body_bytes` and available memory.

`/metrics` exposes all three allowances with `allowance` set to `regular`, `probe`, or `control`:

| Metric | Meaning |
|--------|---------|
| `trawl_http_requests_in_progress{allowance}` | Requests currently in progress |
| `trawl_http_requests_refused_total{allowance}` | Requests rejected with `request_limit_reached` |
| `trawl_http_request_allowance{allowance}` | Configured capacity (`max_concurrent_requests`, `3`, or `4`) |

Each rejection logs an `http_failure` event with `cause_kind="request_limit_reached"`, capped at 60 events per minute across all allowances. During floods, read exact rates from `trawl_http_requests_refused_total`. See [trace a server failure](/operate/health/#trace-a-server-failure).

#### Query scratch and budgets

Searches, exports, and field samples share one DuckDB query database. When a query needs more memory than `query_memory_limit`, DuckDB spills temporary data to `query_scratch_dir`.

| Key | DuckDB setting | Default | Rejected at startup |
|-----|----------------|---------|---------------------|
| `query_scratch_dir` | *(none)* | `<data.path>.query-scratch` | Empty, relative, or `..` paths, glob metacharacters (`*`, `?`, `[`, `]`, `{`, `}`), or any overlap with the data root, WAL directory, or repin staging roots |
| `query_spill_max_bytes` | `max_temp_directory_size` | `"4GiB"` | `0`, values overflowing 64 bits, or values DuckDB rejects |
| `query_memory_limit` | `memory_limit` | `"2GiB"` | `0`, values overflowing 64 bits, or values DuckDB rejects |
| `query_threads` | `threads` | `4` | `0` or values overflowing 32 bits |

Startup rejections identify the offending key (for example, `server.query_scratch_dir must not be inside the data root (data.path)`), and `trawld --check-config` catches lexical errors before launch. `trawld` applies the three DuckDB budgets once at startup before cloning executor connections, so all queries, exports, and field samples share them. `trawld` does not check `query_spill_max_bytes` against free disk space, so size the volume using [the disk arithmetic](#the-disk-arithmetic).

##### Contents of the scratch directory

`trawld` writes four categories of temporary files to `query_scratch_dir` and never writes large query data to `TMPDIR`:

- **DuckDB spill directories** (`trawl-spill-*`, mode `0700`)
- **Hot-buffer snapshots** (`trawl-snapshot-*.ndjson`), at most `max_concurrent_queries + 1` files, each up to the serialized hot-buffer size
- **Parquet export staging files** (`trawl-export-*.parquet`), at most `max_concurrent_queries` files, bounded indirectly by `max_export_rows`
- **Capture staging files** (`trawl-stage-*.ndjson`), at most `[capture] installation_running` files, each up to `[capture] max_rows` rows

Finalized capture files go to [the results root](#the-results-root) rather than scratch because startup empties scratch. Compaction, rollup, conformance, and repin spill under the data root under `[ingest] compaction_memory_limit`.

`query_spill_max_bytes` caps DuckDB-accounted bytes. Because DuckDB accounts each temp file by its highest block in use while keeping up to one extra block when shrinking, each live temp file can overshoot by one block of its size class (32, 64, 96, 128, 160, 192, 224, or 256 KiB). While each class stays within one file (under 4,000 blocks), total overshoot is at most 1,179,648 bytes. At larger spill sizes, a class adds more files and total overshoot scales by one block per live file.

##### Default scratch locations by channel

Because the default is a sibling of `[data] path`, it lands on the data volume in every installation channel:

| Install channel | Default path | Notes |
|-----------------|--------------|-------|
| Helm | `/var/lib/trawl/data.query-scratch` | `config.server.queryScratchDir` must stay under `/var/lib/trawl` and not overlap `crashDump.mountPath`. `/tmp` is never used |
| Debian | `/var/lib/trawl/data.query-scratch` | Covered by `StateDirectory` and `ReadWritePaths`. Other paths require a systemd drop-in extending `ReadWritePaths=` |
| `trawl trial` | `/var/lib/trawl/data.query-scratch` | Pinned on the `trawld` volume |
| Tarball | `<data.path>.query-scratch` | Created by `trawld`. Requires write access to the parent of `[data] path` |

A query-only node with a read-only data root must set `query_scratch_dir` to a writable path, or startup fails with an error referencing `[server] query_scratch_dir`.

##### Scratch locking and boot cleanup

At startup, `trawld` sets `query_scratch_dir` to mode `0700`, opens its final component without following symlinks, checks for overlaps against the data root, WAL directory, and repin staging roots (by device, inode, and Linux mount table), and acquires an exclusive `flock`. A second `trawld` instance sharing the same directory fails startup with `the query scratch directory ... is locked by another trawld`. Give every `trawld` instance on a host its own scratch directory.

Under the lock, `trawld` cleans up leftovers from prior crashes:

- `trawl-spill-*` directories containing only DuckDB temp files (`duckdb_temp_storage_*.tmp` and `duckdb_temp_block-*.block`)
- `trawl-snapshot-*.ndjson` files
- `trawl-export-*.parquet` files and adjacent `tmp_`-prefixed DuckDB files
- `trawl-stage-*.ndjson` files

If `query_scratch_dir` contains any unexpected file, symlink, special file, foreign-owned file, nested mount, or unknown file inside a spill directory, `trawld` deletes nothing and fails startup with an error naming the entry and `[server] query_scratch_dir`. Startup also fails if the directory is owned by another user, keeps group or other permission bits, or runs on Linux without mount-ID inspection (requires Linux 5.8 or later, `statx`, and readable procfs).

##### Budget exhaustion

When a query exceeds `query_memory_limit`, `query_spill_max_bytes`, or regex memory bounds, `trawld` returns `503` `query_resource_exhausted` and continues serving other traffic. See [query resource exhausted](/reference/api/#query-resource-exhausted). To increase query capacity, raise `query_memory_limit` first, then `query_spill_max_bytes`, and update container memory limits accordingly.

##### The memory arithmetic

DuckDB limits bound DuckDB-managed memory, not the process resident set. The Helm chart gives `trawld` an `8Gi` memory limit (`1Gi` request), and the Debian unit sets `MemoryMax=8G`. That ceiling must cover all components that can peak together:

| Component | Ceiling at defaults |
|-----------|---------------------|
| Query database (`query_memory_limit`) | 2 GiB |
| Maintenance databases (`compaction_memory_limit`, at most 2 concurrent: compaction or rollup alongside repin) | 2 GiB |
| Ingest request bodies (`max_concurrent_requests` × 2 × `[ingest] max_body_bytes`) | 1 GiB |
| Token verification (4 concurrent Argon2id checks × 128 MiB) | 512 MiB |
| Regex reservation (compiled live-stream patterns and batch RE2 allowances, fixed and not configurable) | 1.25 GiB |
| **Subtotal** | **6.75 GiB** |

The hot buffer, self-telemetry buffer, parse structures, response buffers, DuckDB overhead outside its limit, and allocator overhead add on top (DuckDB's RE2 engine is accounted inside the 1.25 GiB regex reservation). At the defaults, worst-case peak sizing is roughly 7.35 to 7.85 GiB within the 8 GiB limit. An idle `trawld` runs well below the 1 GiB pod request. If you raise `max_concurrent_requests`, `query_memory_limit`, or `compaction_memory_limit`, raise the container or unit memory limit by the same amount.

##### The disk arithmetic

Query spill, snapshots, export staging, and capture staging consume free space on the data volume, which `[retention] min_free_disk_bytes` monitors. The default 6 GiB floor covers the 4 GiB spill budget, `max_concurrent_queries + 1` hot-buffer snapshots (900 MiB at 8 permits), and export staging. Heavy queries can trigger disk-pressure retention early without starving the WAL. If you raise `query_spill_max_bytes`, raise `min_free_disk_bytes` by the same amount.

By default, the results root shares the data volume and can store up to `[capture] installation_bytes` (512 MiB) plus `[investigation] evidence_installation_bytes` (1 GiB). Disk-pressure retention never deletes captures or evidence, so count those quotas as reserved space.

#### The results root

`[server] results_dir` stores [captured results](/reference/api/captures/) as mode-`0600` Parquet files (`<id>.parquet`). Its default `<data.path>.results` lands on the data volume across all install channels (`/var/lib/trawl/data.results` on Helm, Debian, and `trawl trial`). On Helm, `config.server.resultsDir` must stay under `/var/lib/trawl` and not overlap `query_scratch_dir` or `crashDump.mountPath`. On Debian, paths outside `/var/lib/trawl` require extending `ReadWritePaths=` in a systemd drop-in.

Unlike query scratch, captures must survive restarts until expiry, so startup reconciles `results_dir` rather than emptying it.

| Condition rejected at startup | When checked |
|-------------------------------|--------------|
| Empty, relative, or `..` path, or glob metacharacters | Config parse and `trawld --check-config` |
| Equal to, inside, or above the data root, WAL directory, repin staging roots, or `query_scratch_dir` | Config parse and startup (device, inode, and Linux mount table) |
| Final path component is a symlink, or directory is owned by another user | Startup |
| Directory is locked by another `trawld` process | Startup (`the results root ... is locked by another trawld`) |

A query-only node with a read-only data volume must set `results_dir` to a writable directory.

At startup, `trawld` creates `results_dir` with mode `0700` if absent, opens it without following symlinks, removes group and other permissions, and takes an exclusive `flock`. [`trawld --doctor`](#check-the-installation-with-trawld---doctor) checks this root under `server.data.root`.

| Entry | Purpose |
|-------|---------|
| `<id>.parquet` | Completed captured result (`id` is 32 lowercase hex digits) |
| `.stage-*.parquet` | In-progress capture file renamed to `<id>.parquet` once synced |

`trawld` leaves unknown entries untouched and logs `results_root_foreign_entry`.

After admitting the app-state database and before serving traffic, `trawld` reconciles `results_dir` against database records:

- Removes leftover `.stage-*.parquet` files and orphaned `<id>.parquet` files
- Marks live captures whose files are missing so reads return `409` `result_unavailable`
- Expires temporary captures past `expires_at` and deletes their files
- Prunes the oldest temporary captures exceeding `[capture] per_key_*` or `installation_*` quotas so reads return `410` `result_gone`

Reconciliation failures abort startup. While running, a background sweep expires due captures, removes tombstone records past `[capture] tombstone_secs`, and deletes orphaned files older than `[capture] deadline_secs`. See [captured result outcomes](/reference/api/captures/#captured-result-outcomes).

#### The operator rules for mounts

`trawld` verifies at startup that `query_scratch_dir` and `results_dir` do not overlap the data root, WAL directory, or repin staging roots. On Linux, it reads mount IDs to compare paths within the same mount (by device and inode) and across mounts on the same filesystem (by source path).

This check requires Linux 5.8 or later, `statx`, and readable procfs. Startup fails if the check cannot run or if a root path cannot be traversed (unless the missing component does not exist yet or is not a directory). Non-Linux platforms walk parent directories only.

Keep these mount rules when operating `trawld`:

- **Sibling bind mounts are safe.** Mounting separate sibling directories (such as `data` and `results`) from one filesystem passes validation.
- **Do not mount inside a root.** Retention deletes date directories recursively and will traverse mounts placed beneath them.
- **Do not alias roots through overlayfs or duplicate network mounts.** Startup checks cannot detect those aliases.
- **Do not change mounts or move bind-mount sources after startup.** Layout verification runs once at boot.
- **Expect lexical checks offline.** `trawld --check-config` and `trawld --doctor` check path strings only. Bind-mount overlaps are caught at startup.

#### `[server.rate_limit]`

Each API key receives an independent token bucket per route class.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `default_rpm` | integer | `100` | Requests per minute per key on interactive API routes. `0` disables |
| `ingest_rpm` | integer | `1000` | Requests per minute per key on `/api/v1/ingest`. `0` disables |

```toml
[server.rate_limit]
default_rpm = 100
ingest_rpm = 1000
```

Notes:

- Only keys with the `ingest` permission use `ingest_rpm`. A key without `ingest` draws from `default_rpm` when posting to `/api/v1/ingest` and receives `403`.
- A role's `rate_rpm` in the Fleet keystore overrides the class default for every key assigned that role, using the largest `rate_rpm` across the key's roles. That value applies independently to each route class the key uses.
- Because `rate_rpm` is always greater than `0`, a role override re-enables rate limiting even when the class default is `0`.

#### The query debug log

`[server] query_log`, `TRAWL_QUERY_LOG`, or `--query-log` writes an owner-only NDJSON log with one entry per query execution. Each entry includes caller identity, raw query text, SQL parameters, source paths, and result samples, so keep it in a private directory. Startup fails if the path is a symlink, owned by another user, or cannot be restricted to its owner. See [enable the query debug log](/operate/health/#enable-the-query-debug-log).

### Helm TLS selection

The Helm chart's `tls.mode` selects how `trawld` obtains its TLS certificate:

- `auto`: `trawld` generates a self-signed certificate.
- `secret`: mounts an existing Secret named by `tls.secretName`.
- `certManager`: creates a cert-manager `Certificate` requiring `tls.certManager.issuerRef.name` and `tls.certManager.dnsNames`. Issuer kind defaults to `ClusterIssuer` and group defaults to `cert-manager.io`. Namespaced `Issuer` resources must reside in the release namespace.

Both Secret-backed modes mount `tls.crt` and `tls.key` at `/etc/trawl/tls/` and configure `trawld` to use them. Browser-ingress TLS is configured separately under `ingress.tls`. See [configure the daemon API certificate](/operate/deploy-kubernetes/#configure-the-daemon-api-certificate).

When `web.enabled` is `true`, the chart also configures how the `trawl-web` sidecar verifies `trawld`:

| `tls.mode` | Required sidecar values | Rendered `[web]` keys |
|------------|-------------------------|-----------------------|
| `auto` | None (`tls.upstreamServerName` and `tls.upstreamCa` are rejected) | `upstream_ca_path = "{state_dir}/tls/cert.pem"` from the data volume mounted read-only |
| `secret` | `tls.upstreamServerName` and `tls.upstreamCa` | `upstream_url`, `upstream_connect_addr = "127.0.0.1:<port>"`, and `upstream_ca_path` (unless `upstreamCa` is `system`) |
| `certManager` | `tls.upstreamCa` (`tls.upstreamServerName` defaults to the first non-wildcard `dnsNames` entry) | Same keys as `secret` |

`tls.upstreamCa` accepts `secret` (pins `ca.crt` from the TLS Secret), `system` (uses platform roots), or an absolute path to a CA file mounted with `web.extraVolumes` and `web.extraVolumeMounts`.

### `[data]`

Configures the Parquet corpus directory owned by `trawld`. For ad-hoc local files or globs, use `trawl query --data` instead.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `path` | string | *(required)* | Parquet data directory. Glob metacharacters (`*`, `?`, `[`, `]`, `{`, `}`) and `..` components are rejected |

```toml
[data]
path = "/var/lib/trawl/data"
```

Notes:

- Point `path` at a subdirectory inside the storage volume rather than the mount point itself. Repins stage `data.repin-next/` and `data.repin-aside/` as sibling directories, and hardlinks and renames cannot cross filesystems. Packaged layouts mount the volume at `/var/lib/trawl` and store data at `/var/lib/trawl/data`.
- Keep the entire corpus on one filesystem. A repin fails before modifying anything if the data root is a mount point or contains a nested mount.

### `[auth]`

Connects `trawld` to the Fleet keystore PostgreSQL database for API keys and roles.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `database_url` | string | *(required unless `FLEET_DATABASE_URL` is set)* | Fleet keystore PostgreSQL URL. `FLEET_DATABASE_URL` overrides this key |
| `audit_interval_secs` | integer | `30` | Interval in seconds to poll the keystore for key and role changes. `0` disables polling |

```toml
[auth]
database_url = "postgres://fleet:CHANGE_ME@db.example.com:5432/fleet"
```

Notes:

- The Fleet keystore must be reachable and migrated with `fleet-admin migrate` before `trawld` starts. See [provision the databases](/operate/deployment/#provision-the-databases).
- `trawld` validates API keys on every request, so key revocations take effect immediately.
- Audit polling emits `key_created`, `key_revoked`, `key_roles_changed`, `role_created`, `role_changed`, and `role_deleted` events reflecting what each poll observed, including each key's roles and resolved permissions at poll time.
- If the initial keystore snapshot fails, `trawld` retries every `audit_interval_secs` and logs `audit_error` with `phase` (`init` or `poll`) and `operation` (`list_keys` or `list_roles`). Once an initial snapshot succeeds after failures, `trawld` logs `audit_gap` (with `unaudited_from`, `unaudited_until`, `attempts`, and `reconstruction = "none"`) before `audit_start`. Failed later polls retain the prior snapshot so the next poll diffs against it.

### `[ingest]`

Configures HTTP ingestion, the write-ahead log, the hot buffer, compaction, and field derivation.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `enabled` | bool | `true` | Enable `POST /api/v1/ingest` |
| `max_body_bytes` | byte size | `"16M"` | Maximum ingest body size, applied both on the wire and after gzip decoding |
| `wal_dir` | path | `{data.path}/wal/` | Write-ahead log directory. `..` components are rejected |
| `compaction_interval_secs` | integer | `10` | Interval in seconds between WAL-to-Parquet compaction cycles. Must be greater than `0` when ingest is enabled |
| `internal_telemetry` | bool | `true` | Ingest `trawld` server events into the pipeline as `service=trawld` |
| `daily_rollup` | bool | `true` | Merge hourly Parquet files into daily files for older dates |
| `event_bus_capacity` | integer | `4096` | Broadcast channel size for SSE live tail. Full channels cause slow subscribers to lag |
| `hot_buffer_max_events` | integer | `100000` | Maximum events in the hot buffer before writes are rejected |
| `hot_buffer_max_bytes` | byte size | `"100M"` | Maximum serialized NDJSON bytes in the hot buffer before writes are rejected |
| `stats_interval_secs` | integer | `60` | Interval in seconds for emitting server stats telemetry. Must be greater than `0` |
| `telemetry_flush_interval_secs` | integer | `1` | Interval in seconds for flushing buffered tracing events to the WAL. Must be greater than `0` |
| `telemetry_buffer_max_bytes` | byte size | `"16M"` | Total estimated memory budget for self-telemetry while the WAL is unhealthy. Minimum `"64K"` |
| `compaction_chunk_size` | integer | `500` | Maximum WAL files merged per compaction chunk (`1` to `4096`) |
| `compaction_memory_limit` | string | `"1GiB"` | DuckDB memory limit per compaction, rollup, conform, or repin database (`GiB` and `MiB` are 1024-based, while `GB` and `MB` are 1000-based) |
| `default_env` | string | `"prod"` | Default `env` applied to events without one (recorded as `env.defaulted`). Must be in `envs` |
| `envs` | string array | `[default_env]` | Allowed environment names matching `[a-z0-9_-]{1,32}`. `wal` and `scheduled` are reserved |
| `trusted_relays` | CIDR array | `[]` | Peer CIDR ranges whose addresses `trawld` never stamps as `host` |
| `severity_from` | source array | `["severity", "severity_text", "level"]` | Wire fields used to derive `_severity`, in precedence order |
| `time_from` | source array | `["_time", "timestamp", "@timestamp"]` | Wire fields used to derive `_time`, in precedence order. Must include `_time` |

```toml
[ingest]
enabled = true
max_body_bytes = "16M"
default_env = "prod"
envs = ["prod", "lab"]
```

Behavior details for `[ingest]` keys:

- **Ingest body limits.** A gzip-compressed request can buffer both its compressed wire body and decoded body at once (up to `2 × max_body_bytes`). Keys lacking the `ingest` permission are rejected before `trawld` reads the body.
- **Hot-buffer admission.** Incoming writes must fit both `hot_buffer_max_events` and `hot_buffer_max_bytes`. HTTP and syslog may use up to `15/16` of each cap, while internal telemetry may use the full cap. Admitted events remain until compaction drains them. If you lower either cap across a restart and surviving WAL events no longer fit during boot [hydration](/architecture/data-flow/#hydration), searches return `503` `corpus_recovering` until compaction drains the backlog. See [hot-buffer admission](/architecture/data-flow/#hot-buffer-admission).
- **Self-telemetry budget.** `telemetry_buffer_max_bytes` must be at least `64K` (`65536` bytes) to leave room for drop accounting. Set `internal_telemetry = false` to disable self-telemetry. Above the budget, `trawld` drops the oldest queued batches first, then incoming events, incrementing `trawl_telemetry_events_dropped_total{reason="buffer_cap"}`.
- **Maintenance memory exhaustion.** At most two maintenance DuckDB instances run concurrently alongside the query database (see [the memory arithmetic](#the-memory-arithmetic)). When a maintenance statement hits `compaction_memory_limit`, `trawld` logs `maintenance_resource_exhausted` and increments `trawl_maintenance_resource_exhausted_total`:
  - Compaction and rollup keep their inputs and retry on the next cycle.
  - A repin statement without a fallback fails the repin job (submit a new job after adjusting the limit).
  - Boot conformance leaves the file incomplete and retries on the next boot.
  - Optional sampling falls back cleanly: compaction and conformance record conflicts without samples, and repin scans fall back to plain counts.
- **Environment allowlist.** `envs` gates writes only. Removing an environment blocks new writes while existing data remains visible and ages out normally. Invalid entries fail startup.
- **Trusted relays.** Events without `host` from a `trusted_relays` peer are rejected on HTTP and stored without `host` on syslog. Peer addresses canonicalize before matching, so IPv4-mapped addresses such as `::ffff:192.0.2.7` match IPv4 CIDRs. Behind NAT or a load balancer that rewrites source IPs, add the translator to `trusted_relays` or configure senders to supply `host`, otherwise `trawld` stamps the translator's IP as `host` (`host.from_peer`). Invalid CIDRs fail startup.

#### Derivation sources (`severity_from` and `time_from`)

Derivation reads source fields without removing or modifying them, so each source remains an ordinary column under its original name. The default lists match the packaged `trawld.toml` and Helm chart:

```toml
[ingest]
severity_from = ["severity", "severity_text", "level"]
time_from = ["_time", "timestamp", "@timestamp"]
```

Each entry accepts a bare field name or a typed table specifying `dialect`. For a forwarder whose `syslog_severity` field contains numeric syslog severities:

```toml
[ingest]
severity_from = ["level", { field = "syslog_severity", dialect = "syslog" }]
time_from = ["_time", "timestamp", "@timestamp"]
```

`dialect` accepts `otel` or `syslog` and applies only to numeric values. Text values such as `"error"` always map through the standard token table. OTel numbers map `1` through `24` ascending, while syslog numbers map `0` (emerg) through `7` (debug) descending.

`trawld` validates both lists at startup and fails on any invalid entry, identifying the list and index:

| Rule | Applies to |
|------|------------|
| Non-empty field name, at most 255 bytes | Both |
| Already ASCII-lowercase | Both |
| No duplicate field names in one list | Both |
| At most 8 entries | Both |
| No `_`-prefixed reserved names | `severity_from` |
| Must include `_time` (the only allowed reserved name) | `time_from` |
| `dialect` must be `otel` or `syslog` | `severity_from` |
| `dialect` is forbidden | `time_from` |
| Empty list is allowed (derives nothing) | `severity_from` |

Producer profiles prepend their own fixed sources ahead of configured lists without counting toward the 8-entry limit. Changes apply only to newly ingested events. See [severity derivation](/reference/events/#severity-derivation).

### `[retention]`

Age retention deletes date directories older than each environment's limit. Disk-pressure retention runs installation-wide.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `max_age_days` | integer | `90` | Delete data older than this many days in environments without an override. `0` keeps data indefinitely |
| `min_free_disk_bytes` | byte size | `"6GiB"` | Delete date directories when free disk drops below this threshold. `0` disables. See [the disk arithmetic](#the-disk-arithmetic) |
| `retention_interval_secs` | integer | `3600` | Interval in seconds between retention sweeps. Must be greater than `0` |

```toml
[retention]
max_age_days = 90
min_free_disk_bytes = "6GiB"
retention_interval_secs = 3600

# Sub-tables go last: a scalar after this header lands inside it.
[retention.env.prod]
max_age_days = 365
```

Notes:

- Disk-pressure deletion ranks directories by `age / effective_max_age_days` descending, then older date, then path. Environments with `max_age_days = 0` rank last but remain eligible. See [free disk space](/operate/retention/#free-disk-space).
- The largest global or per-environment age limit sets both the `/schema` observation window and the pin garbage-collection floor. Any `0` disables that window, and `?all=true` lifts it.
- Active repin markers or staging roots suppress both retention sweeps. See [clear suppressed retention](/operate/retention/#clear-suppressed-retention).

#### `[retention.env.<name>]`

Overrides `max_age_days` for one environment.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `max_age_days` | integer | *(required)* | Delete this environment's data older than this many days. `0` keeps it indefinitely |

Notes:

- Both `[retention]` and `[retention.env.<name>]` reject unknown keys, and `max_age_days` is required inside each override table.
- Environment keys must match `[a-z0-9_-]{1,32}` and cannot be `wal` or `scheduled`. Invalid keys fail startup.
- Overrides for environments omitted from `ingest.envs` are allowed. An override whose directory does not exist under `[data] path` logs a `retention_env_without_dir` warning at boot.
- Place global `[retention]` keys before `[retention.env.<name>]` sub-tables so TOML does not attach them to a sub-table.
- Per-environment disk floors and byte quotas are not supported.

### `[scheduler]`

Configures scheduled query execution and report run retention.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `enabled` | bool | `true` | Enable scheduled query execution |
| `poll_interval_secs` | integer | `10` | Interval in seconds to check for due schedules. Must be greater than `0` |
| `max_runs_per_schedule` | integer | `100` | Completed runs retained per schedule (running runs are never counted or deleted). Must be at least `1` |
| `report_retention_days` | integer | `30` | Delete completed runs started more than this many days ago (`1` to `36500`) |
| `max_catchup_intervals` | integer | `24` | Maximum schedule intervals covered by one `since_last` catch-up run (`1` to `1000000`) |

```toml
[scheduler]
enabled = true
poll_interval_secs = 10
max_catchup_intervals = 24
```

Notes:

- `poll_interval_secs` controls polling frequency only. Schedules execute against their planned time boundaries.
- Runs missed during downtime coalesce into one window. Beyond `max_catchup_intervals` (measured in schedule intervals, not hours), `trawld` clamps the start forward to `window_end - max_catchup_intervals * interval`, marks the run `window_truncated: true`, and increments `trawl_scheduler_window_truncated_total`. Manual runs of `since_last` schedules clamp the same way.
- Concurrency limits are derived from `[server] max_concurrent_queries` and are not separately configurable:
  - **Scheduled runs:** `max(1, max_concurrent_queries / 2)` (rounded down). Excess due schedules wait for a later poll and coalesce.
  - **Manual runs:** 1 per key and `max(1, max_concurrent_queries / 4)` installation-wide. Excess manual runs return `429` `manual_run_busy`. See [run a saved query now](/reference/api/reports/#run-a-saved-query-now).
- Database lock waits for schedule claims and due-schedule listings time out after 5 seconds without claiming a run. Timed-out manual claims return `503` `service_unavailable`.
- Window modes, `lag`, and watermarks are configured per schedule. See [scheduled reports](/architecture/reports-telemetry/#scheduled-reports) and [schedules](/reference/api/reports/#schedules).

`/metrics` reports run leases with `origin` set to `scheduled` or `manual`:

| Metric | Meaning |
|--------|---------|
| `trawl_net_run_leases_in_use{origin}` | Active runs currently occupying a lease until work finishes |
| `trawl_net_run_lease_limit{origin}` | Lease cap (`max(1, max_concurrent_queries / 2)` or `max(1, max_concurrent_queries / 4)`) |

### `[capture]`

Configures quotas, sizes, and lifetimes for [captured results](/reference/api/captures/) stored in [the results root](#the-results-root). All keys are optional.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `max_rows` | integer | `5000` | Maximum rows per capture. `events` captures keep the most recent rows, while `whole` captures reject overflow |
| `max_wire_bytes` | byte size | `"4MiB"` | Maximum wire cell bytes per capture, and default or cap for cell read `length`. Minimum `4` bytes |
| `max_file_bytes` | byte size | `"8MiB"` | Maximum combined size of one capture file and its facts document, reserved before execution |
| `ttl_secs` | integer | `900` | Capture lifetime in seconds. Also sets sweep interval (`1s` to `1h`) when the scheduler is disabled |
| `default_window_secs` | integer | `900` | Default lookback window in seconds when a capture omits time bounds |
| `max_span_secs` | integer | `604800` | Maximum time span one capture may cover (7 days) |
| `deadline_secs` | integer | `15` | End-to-end capture timeout in seconds (capped by `[server] timeout_secs`). Also bounds attached step admission and background outcome writes |
| `source_max_bytes` | byte size | `"1GiB"` | Maximum stored bytes a capture may select to scan before failing with `capture_source_too_large` |
| `per_key_results` | integer | `64` | Maximum live captures per API key |
| `per_key_bytes` | byte size | `"64MiB"` | Maximum combined capture file and facts bytes per API key |
| `installation_results` | integer | `512` | Maximum live captures across the installation |
| `installation_bytes` | byte size | `"512MiB"` | Maximum combined capture bytes across the installation |
| `per_key_running` | integer | `1` | Maximum concurrent running captures per API key |
| `installation_running` | integer | `2` | Maximum concurrent running captures across the installation (using executor pool permits) |
| `queue_depth` | integer | `4` | Maximum queued captures per API key before returning `capture_busy` |
| `page_max_rows` | integer | `200` | Maximum and default `limit` for capture page reads |
| `tombstone_secs` | integer | `86400` | Retention period in seconds for expired capture tombstones (returns `result_gone` instead of `not_found`) |

```toml
[capture]
ttl_secs = 900
per_key_results = 64
per_key_bytes = "64MiB"
```

Notes:

- `trawld` fails startup if any key is `0`, if an unknown key is present, if `max_wire_bytes` is below `4` bytes, or if any nested limit exceeds its parent (`per_key_results > installation_results`, `per_key_bytes > installation_bytes`, `per_key_running > installation_running`, `page_max_rows > max_rows`, `default_window_secs > max_span_secs`, or `max_wire_bytes > max_file_bytes`).
- Each capture reserves `max_file_bytes` against quotas before execution, even if the final file is smaller.
- Lowering a quota takes effect at the next startup, pruning the oldest temporary captures over the new limit.

### `[investigation]`

Configures retention and byte budgets for captured results kept as investigation evidence in [the results root](#the-results-root). Investigation text (steps, findings, notes, and keeps) remains until an operator deletes the investigation. All keys are optional and advertised by [`GET /api/v1/capabilities`](/reference/api/operations/#server-capabilities).

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `evidence_idle_secs` | integer | `604800` | Seconds evidence files stay after the investigation's last change (7 days) |
| `evidence_ceiling_secs` | integer | `2592000` | Maximum seconds evidence stays after creation (30 days) unless extended by `server_manage` |
| `evidence_per_investigation_bytes` | byte size | `"64MiB"` | Maximum evidence bytes (files and `correlation` documents) per investigation |
| `evidence_installation_bytes` | byte size | `"1GiB"` | Maximum evidence bytes across the entire installation |

```toml
[investigation]
evidence_idle_secs = 604800
evidence_per_investigation_bytes = "64MiB"
```

Notes:

- `trawld` fails startup if any key is `0`, if an unknown key is present, if `evidence_idle_secs > evidence_ceiling_secs`, if `evidence_per_investigation_bytes > evidence_installation_bytes`, or if `[capture] max_file_bytes > evidence_per_investigation_bytes`.
- Exceeding an evidence budget returns `409` `evidence_budget_exceeded` (not `429`), because evidence frees only when it expires or an operator deletes an investigation.
- Once an investigation passes `retain_until`, `trawld` prunes its evidence before checking the next reservation without waiting for the background sweep.

### `[syslog]`

Configures the native UDP and TCP syslog listener. See [syslog listener fields](/reference/events/#syslog-listener-fields) for the field mapping.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `enabled` | bool | `false` | Enable the syslog listener (requires `[ingest] enabled = true`) |
| `udp_addr` | string | `"0.0.0.0:1514"` | UDP listen address |
| `udp_enabled` | bool | `true` | Enable the UDP listener |
| `tcp_addr` | string | `"0.0.0.0:1514"` | TCP listen address |
| `tcp_enabled` | bool | `true` | Enable the TCP listener |
| `max_tcp_connections` | integer | `256` | Maximum concurrent TCP connections |
| `batch_interval_ms` | integer | `500` | Batch flush interval in milliseconds |
| `batch_max_events` | integer | `1000` | Maximum events per batch before a forced flush |
| `default_service` | string | `"syslog"` | Fallback service name when no APP-NAME or `source_service_map` entry matches |
| `tcp_idle_timeout_secs` | integer | `60` | Idle timeout in seconds before closing a TCP connection |
| `max_events_per_connection` | integer | `100000` | Maximum events accepted on one TCP connection before closing it |
| `allow_cidrs` | string array | `[]` | Allowed source CIDRs. Empty allows all sources. Malformed entries fail startup |
| `source_service_map` | map | `{}` | Map of source IP address to service name. Overrides frame APP-NAME |
| `default_timezone` | string | *(none)* | Time zone for RFC 3164 timestamps without an offset. Unset means `UTC` |
| `sender_timezones` | map | `{}` | Map of source IP address to time zone. Overrides `default_timezone` for that peer |
| `channel_capacity` | integer | `10000` | Event queue capacity between listeners and the batcher |

```toml
[syslog]
enabled = true
udp_addr = "0.0.0.0:1514"
tcp_addr = "0.0.0.0:1514"
allow_cidrs = ["192.0.2.0/24", "198.51.100.0/24"]
default_service = "syslog"
default_timezone = "UTC"

[syslog.source_service_map]
"192.0.2.1" = "firewall"
"192.0.2.10" = "unifi"

[syslog.sender_timezones]
"192.0.2.1" = "America/Chicago"
"2001:db8::10" = "+05:30"
```

Notes:

- **CIDR matching.** Bare IPs in `allow_cidrs` act as `/32` (IPv4) or `/128` (IPv6). Peer addresses canonicalize before matching, so write IPv4 rules in IPv4 form. Broad IPv6 ranges such as `::/0` or `::ffff:0:0/95` also match IPv4 peers. UDP source IPs can be spoofed on a local network, so `allow_cidrs` does not authenticate UDP traffic.
- **Exact peer IP keys.** Keys in `source_service_map` and `sender_timezones` must be single IP addresses, never CIDRs. `trawld`, `--check-config`, and `--doctor` canonicalize mapped forms such as `::ffff:192.0.2.1` to their IPv4 form, and conflicting values for the same canonical IP fail startup.
- **Time zones.** Accepted values are `UTC`, fixed offsets `±HH:MM` (such as `+05:30` or `-03:00`), or case-sensitive IANA names containing `/` (such as `Europe/Warsaw`). `local`, abbreviations (`EST`, `CET`, `Zulu`), and POSIX TZ strings (`EST5EDT`) are rejected. Avoid `Etc/GMT±N` because IANA inverts its sign (`Etc/GMT-5` is UTC+5). Write `+05:00` instead. Zone rules ship inside `trawld`.
- **Timestamp rules.** Configured zones apply only to RFC 3164 timestamps lacking an offset, and wire offsets always take precedence. `sender_timezones` matches the transport peer, so a relay forwarding multiple zones should send RFC 5424 timestamps with offsets. See [time derivation](/reference/events/#time-derivation).
- **Validation when disabled.** `trawld` validates `[syslog]` settings even when `enabled = false`, reporting setting names and reasons without printing values. If `[ingest] enabled = false`, `trawld` logs a warning and disables syslog.

### `[web]`

Configures the `trawl-web` browser session proxy, which reads the same `trawld.toml` and runs as a separate service (`trawl-web.service` on Debian or a sidecar container in Helm).

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `bind_addr` | string | `"127.0.0.1:8090"` | Proxy listen address. Place behind a reverse proxy for external access |
| `upstream_url` | string | *(derived from `[server] http_addr`)* | HTTPS URL used to reach `trawld` |
| `upstream_ca_path` | path | *(none)* | PEM CA bundle trusted for `trawld`. Unset uses the platform trust store |
| `upstream_connect_addr` | string | *(none)* | Target `IP:port` (such as `"127.0.0.1:5514"` or `"[::1]:5514"`) while TLS verifies the DNS host in `upstream_url` |
| `cookie_secret_path` | path | *(none)* | Path to a 32-byte AEAD cookie-encryption key file |
| `cookie_secret_env` | string | *(none)* | Environment variable name containing a base64-encoded cookie key |
| `session_ttl_secs` | integer | `86400` | Browser session lifetime in seconds |
| `allow_insecure_cookies` | bool | `false` | Omit `Secure` from session cookies. Enable only for plain HTTP loopback access |
| `public_origins` | string array | *(required)* | Allowed browser origins for session cookies. Empty lists fail startup |
| `shared_domain` | string | *(none)* | Parent domain for a shared `fleet_session` SSO cookie (such as `".example.com"`). Unset scopes cookies to the origin |

```toml
[web]
public_origins = ["https://trawl.example.com"]
bind_addr = "127.0.0.1:8090"
cookie_secret_path = "/var/lib/trawl/web.cookie"
session_ttl_secs = 86400
```

Behavior details for `[web]` keys:

- **Upstream URL and TLS.** `upstream_url` must use `https`, may include a path prefix, and must not include userinfo, a query, or a fragment (wildcard binds in `[server] http_addr` rewrite to loopback). `upstream_connect_addr` requires a DNS host in `upstream_url` and the same port (default `443`). `trawl-web` always verifies `trawld`'s certificate, never follows redirects, and ignores proxy environment variables such as `HTTPS_PROXY`. See [configure TLS](/operate/access/#configure-tls).
- **CA file loading.** When `upstream_ca_path` is set, `trawl-web` trusts only those CAs while still verifying the hostname. An empty path or unparseable file fails startup. A file that does not exist yet is allowed at startup. Until it appears, requests needing `trawld` return `503` `upstream certificate not available`. `trawl-web` re-reads the file every 30 seconds and on the first request after creation, retaining the last valid CA if a later reload fails to parse.
- **Session keys.** If neither `cookie_secret_path` nor `cookie_secret_env` is set, `trawl-web` generates an ephemeral key at startup and sessions end on restart. The Debian `trawl-server` package creates a persistent key at `/var/lib/trawl/web.cookie` and preserves it across upgrades.
- **Shared SSO sessions.** `shared_domain` shares `fleet_session` across Fleet applications under one parent domain when they share the same cookie key. See [share a browser session across Fleet applications](/operate/access/#share-a-browser-session-across-fleet-applications).
- **Proxy scope.** `trawl-web` proxies cookie-authenticated browser traffic only and blocks `/api/v1/ingest`. Bearer-token clients connect to `trawld` directly.

#### The browser-origin allowlist

`public_origins` enforces CSRF protection. When a request includes an `Origin` header, `trawl-web` matches the entire origin against this list before reading the session cookie. Requests without `Origin` pass so scripted clients work. List the exact origins shown in the browser address bar:

- Scheme, host, and port must match. Only default ports normalize (`https://x` equals `https://x:443`).
- Distinct host forms count as separate origins: list `http://localhost:8090`, `http://127.0.0.1:8090`, and `http://[::1]:8090` separately. A trailing DNS root dot (`https://trawl.example.com.`) is also distinct.
- Behind a TLS-terminating reverse proxy, list the external browser origin, not the proxy backend address. `trawl-web` never reads `Forwarded` or `X-Forwarded-*` headers.
- Empty lists fail startup, with no wildcard or host-only fallback.
- Sibling Fleet app origins are rejected unless listed, even when sharing `fleet_session`. A compromised sibling on a shared domain can still overwrite or clear the cookie via `Set-Cookie`.

The Debian package configures both loopback forms for its default bind:

```toml
[web]
public_origins = ["http://127.0.0.1:8090", "http://localhost:8090"]
```

#### `trawl-web` environment variables

Environment variables override matching `[web]` keys. `FLEET_SESSION_*` variables log a notice when overriding file values.

| Variable | Description |
|----------|-------------|
| `FLEET_SESSION_PUBLIC_ORIGINS` | Comma-separated browser origins. Replaces `[web] public_origins` completely. Invalid entries fail startup with their index |
| `FLEET_SESSION_AEAD_KEY` | Base64-encoded session AEAD key. Overrides `cookie_secret_path` and `cookie_secret_env` |
| `FLEET_SESSION_COOKIE_DOMAIN` | Cookie `Domain=`. An empty value produces a host-only cookie |
| `FLEET_SESSION_COOKIE_SECURE` | `true` or `false`. Setting `false` omits `Secure` on the session cookie |
| `FLEET_SESSION_COOKIE_PATH` | Cookie `Path=`. Only `/` is accepted (no `[web]` counterpart) |
| `TRAWL_WEB_BIND_ADDR` | Overrides `[web] bind_addr`. Non-UTF-8 values fail startup |
| `TRAWL_WEB_UPSTREAM_CA_PATH` | Overrides `[web] upstream_ca_path`. Empty values fall back to `[web]`, and non-UTF-8 values fail startup |

The Helm chart passes `FLEET_SESSION_PUBLIC_ORIGINS` to the sidecar in addition to rendering `public_origins` into `trawld.toml`.

### `[web.mcp]`

Configures the MCP listener in `trawl-web`. It serves the [MCP tools](/reference/mcp/) over stateless streamable HTTP on its own address, apart from the browser listener. It is off by default. See [Serve MCP over HTTP](/reference/mcp/#http-transport) for what the listener accepts and refuses.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `enabled` | bool | `false` | Serve `POST /mcp` on its own listener |
| `bind_addr` | string | *(required when enabled)* | MCP listen address, such as `"0.0.0.0:8091"`. Must differ from `[web] bind_addr` |
| `allowed_hosts` | string array | *(required when enabled)* | `Host` header values the listener accepts. Empty lists fail startup |
| `tool_timeout_secs` | integer | `50` | Deadline for one MCP request, from admission to reply. Must be 1 to 59 |
| `timezone` | string | `"UTC"` | Display zone for times in MCP replies: `"UTC"`, `"local"`, or a fixed offset such as `"+02:00"` |

```toml
[web.mcp]
enabled = true
bind_addr = "0.0.0.0:8091"
allowed_hosts = ["trawl-mcp.trawl.svc.cluster.local", "logs.example.com:8091"]
tool_timeout_secs = 50
timezone = "UTC"
```

Behavior details for `[web.mcp]` keys:

- **No stored key.** The listener has no key setting. Each request carries the caller's own trawl API key as `Authorization: Bearer`, and `trawld` checks it on every backend request.
- **Allowed hosts.** Each entry is a host or `host:port`, without a scheme, path, or wildcard. An entry with a port matches only that port. A bare host matches that host on any port. Hosts compare without regard to case. Nothing falls back to loopback: list `localhost` or `127.0.0.1` explicitly if local clients connect.
- **Deadline.** `tool_timeout_secs` stays below 60 because Cloudflare's MCP server portal ends each upstream tool call at 60 seconds. With the 50-second default, a slow tool call ends with trawl's own error text before the portal's.
- **Request body cap.** The listener refuses a body larger than [`[server] max_request_body_bytes`](#server).
- **Validation.** `trawld` and `trawl-web` both refuse an invalid `[web.mcp]` table at startup, even when `enabled = false`.

### `[storage]`

Connects `trawld` to the dedicated PostgreSQL app-state database for query history, saved queries, schedules, report runs, captures, and investigations.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `database_url` | string | *(required unless `TRAWL_DATABASE_URL` is set)* | Trawl app-state PostgreSQL URL. `TRAWL_DATABASE_URL` overrides this key. Never falls back to `[auth]` |

```toml
[storage]
database_url = "postgres://trawl:CHANGE_ME@db.example.com:5432/trawl"
```

Notes:

- `trawld` runs schema migrations at boot and keeps a session advisory lock for its lifetime, preventing a second `trawld` instance from sharing the same database.
- Provision a dedicated database whose role owns its schema. See [provision the databases](/operate/deployment/#provision-the-databases).

---

## Client configuration

The `trawl` CLI and TUI read `~/.config/trawl/config.toml`. CLI flags override environment variables, which override config file values, except that a saved token is sent only to the URL it was saved for. See [global options](/reference/cli/#global-options) and [where a token goes](/reference/cli/#where-a-token-goes).

Every `url` must use `http` or `https` with a host. URLs containing credentials (`user@`), queries, fragments, or encoded `%3F` or `%23` in the path are rejected.

### Default connection (`[server]`)

Used when no `--profile` is selected.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `url` | string | `"https://localhost:5514"` | Server URL |
| `token` | string | *(none)* | API key sent only to `url` |
| `insecure` | bool | `false` | Accept self-signed TLS certificates and print a warning to stderr |
| `ca_cert` | path | *(none)* | PEM CA bundle trusted for this server (must be absolute or start with `~`). Conflicts with `insecure` |

### `[profiles.<name>]`

Defines named server connections selected via `-p <name>`, `--profile <name>`, or `TRAWL_PROFILE=<name>`.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `url` | string | *(inherits `[server]`)* | Server URL |
| `token` | string | *(`[server].token` if URL matches)* | API key sent only to the profile's URL |
| `insecure` | bool | *(inherits `[server]`)* | Accept self-signed TLS certificates |
| `ca_cert` | path | *(inherits `[server]`)* | PEM CA bundle. Set to `""` to clear an inherited `ca_cert` |

```toml
[server]
url = "https://trawl.example.com:5514"
token = "flt_prod_token"

[profiles.dev]
url = "https://localhost:5514"
token = "flt_dev_token"
ca_cert = "~/.config/trawl/dev-ca.pem"

[profiles.quicktest]
insecure = true
```

A profile's `token` binds to its resolved URL (its own `url` or `[server].url` if omitted). A profile without `token` inherits `[server].token` only when its URL matches `[server].url`. In the example above, `-p quicktest` sends `flt_prod_token` to `[server].url`. If a profile defines a different `url` without its own `token`, `trawl` will not send `[server].token`. Set `token` on the profile or pass `--token` or `--token-file`.

Two URLs match when their scheme, host, port, and path prefix match. Case in the scheme and host, default ports, and one trailing `/` are ignored. Different path prefixes, ports, `localhost` versus `127.0.0.1`, or trailing host dots are distinct URLs.

### `[ui]`

Configures terminal UI preferences and display time zone.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `theme` | string | `"default"` | Theme name or path to a theme file |
| `enable_mouse` | bool | `true` | Enable mouse support in the TUI |
| `auto_save_history` | bool | `true` | Save query history automatically |
| `tab_width` | integer | `2` | Editor tab width in spaces |
| `timezone` | string | `"local"` | Display time zone for the CLI, TUI, and `trawl mcp` `orient` (`"local"`, `"UTC"`, or `±HH:MM`) |

```toml
[ui]
timezone = "UTC"
```

Notes:

- `local` uses the client machine's time zone (not the `trawld` host's) and follows daylight saving time per instant. For example, on a Berlin autumn transition, `2026-10-25T00:30:00Z` prints as `2026-10-25 02:30:00 +02:00`, while `2026-10-25T01:30:00Z` prints as `2026-10-25 02:30:00 +01:00`.
- `UTC` and `local` are case-insensitive. Fixed offsets must match `+HH:MM` or `-HH:MM` (`00` to `23` hours, `00` to `59` minutes). IANA zone names such as `Europe/Berlin` are not accepted here.
- `trawld` returns UTC timestamps and the client converts `timestamp` columns (including inside lists), leaving text strings unconverted. `trawl query --format json` and `--format csv` use the display zone, while `--format parquet` and `POST /api/v1/export` write UTC.
- If `local` cannot represent an instant, table and TUI views print UTC with a `not converted` marker, while JSON and CSV write UTC with `Z`.
- Invalid values produce a usage error before sending a request (`trawl query`), opening the TUI (`trawl`), or serving MCP (`trawl mcp`). Commands that print no timestamps (including `--format parquet`) do not check `timezone`.

### `[tail]`

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `max_events` | integer | `1000` | Live tail buffer size in events |

```toml
[tail]
max_events = 1000
```

---

## Configuration diagnostics

Both `trawld` and `trawl-web` include a `--doctor` diagnostic mode that verifies configuration, permissions, TLS, and connectivity from the server host without mutating state.

### Check the installation with `trawld --doctor`

```bash
trawld --doctor --config /etc/trawl/trawld.toml
trawld --doctor --config /etc/trawl/trawld.toml --format json
```

`trawld --doctor` verifies from the server host whether `trawld` can start and serve with the selected configuration. It reads the config file and current process environment, tests both databases and `trawld`'s own listener, and outputs one row per check. `--format` accepts `table` or `json` (defaulting to `table` on a TTY and `json` otherwise). Both formats report the same fields, and the JSON schema is versioned.

You must pass `--config PATH` explicitly, because relying on `TRAWL_CONFIG` alone exits with code `2`. `--doctor` does not inspect another process's environment or source a systemd `EnvironmentFile`, so run it as the service user with the service's environment. See [verify the installation](/operate/deployment/#verify-the-installation) for per-channel commands, and [`trawl doctor`](/reference/cli/#doctor-mode) for client-side verification.

#### Checks

A check runs only if its prerequisites completed. Otherwise, it reports `not_sampled` with reason `blocked` and lists the prerequisite in `blocked_by`.

| Check | Asserts | Prerequisite |
|-------|---------|--------------|
| `server.config` | The file loads and passes all `--check-config` rules | none |
| `server.identity` | Effective user and UID of the diagnostic run | none |
| `server.fleet.connect` | Connection to the Fleet keystore authenticates | `server.config` |
| `server.fleet.schema` | Fleet keystore migration ledger is current | `server.fleet.connect` |
| `server.app.connect` | Connection to the app-state database authenticates | `server.config` |
| `server.app.schema` | `trawld` boot accepts the app-state migration ledger | `server.app.connect` |
| `server.app.writer` | Reports whether a session owns `trawld`'s writer lock (does not prove it runs on this host) | `server.app.connect` |
| `server.data.root` | Data root, WAL directory (on ingest nodes), and `results_dir` exist or can be created and restricted to the service user | `server.config` |
| `server.data.epoch` | Data root `EPOCH` is current, or boot will initialize it | `server.data.root` |
| `server.data.identity` | Data root belongs to the catalog in the app-state database | `server.data.epoch`, `server.app.schema` |
| `server.data.conformance` | Conformance is recorded or will run at boot (`not_configured` on query-only nodes) | `server.data.identity` |
| `server.recovery.repin` | No repin marker exists, or boot can finish its phase | `server.data.epoch` |
| `server.recovery.publication` | Publication and rollup markers are readable, valid, and provable by recovery | `server.data.epoch` |
| `server.tls.material` | Certificate and key parse, match, and are in date, or boot can generate them | `server.config` |
| `server.listener.identity` | Listener presents the exact certificate on disk | `server.tls.material` |
| `server.listener.health` | Health endpoint responds without reporting `unavailable`, followed by per-check `server.listener.health.<key>` rows | `server.listener.identity` |

Detailed rules for storage, recovery, TLS, and listener checks:

- **Storage roots (`server.data.root`).** Verifies read and write access (or creation in the nearest existing parent) for the data root, the WAL directory on ingest nodes (even when `[ingest] wal_dir` points inside the data root), and `[server] results_dir`. It does not check every parent directory opened for sync. It also predicts how startup restricts storage roots to their owner (the data root, any WAL directory outside it, existing repin siblings, and `results_dir`). A WAL directory under the data root counts as inside it only when reached without symlinks or nested mounts and mount IDs are available. Otherwise, it is checked as a separate root. A root with group or other permissions reports `complete` with reason `will_tighten`. The check fails if a root is a symlink, if a WAL directory, repin sibling, or `results_dir` is not a directory, if another user owns the root, or if tightening is needed on a read-only filesystem.
- **Publication and rollup markers (`server.recovery.publication`).** An unprovable rollup marker fails the row and reports its environment, day, service, and failed proof. A provable rollup marker stays pending until the ingest node boots, and query-only nodes reject corpus reads until then. See [resolve an unresolved rollup marker](/architecture/recovery/#resolve-an-unresolved-rollup-marker).
- **TLS material (`server.tls.material`).** A directory at `tls/key.pem` fails the check because startup cannot remove it. When startup would generate a certificate pair, the check fails if the running user cannot create `tls/` or `tls-key/` in the parent directory or if either directory is on a read-only filesystem.
- **Listener probes (`server.listener.identity` and `server.listener.health`).** Listener checks connect to `trawld`'s listener without an API key, trust only the configured or generated certificate, and do not verify hostnames (`trawl doctor` verifies hostnames from clients). An `unavailable` response fails `server.listener.health` regardless of individual checks. Any unexpected check names collapse into one `failed` `server.listener.health._invalid` row without printing them. A `503` `request_limit_reached` response reports `not_sampled` with reason `request_limit_reached` and no per-check rows. Retry later with backoff.

#### Outcomes

| Outcome | Meaning |
|---------|---------|
| `complete` | The assertion succeeded |
| `failed` | The assertion failed. Resolve before starting `trawld` |
| `not_configured` | Configuration disables the checked feature (such as conformance on a query-only node) |
| `not_sampled` | The check could not run. See the `reason` field |

A `not_sampled` row is neither a pass nor a failure. Shared reason codes include `blocked`, `permission_denied`, `timed_out`, `not_listening`, `migration_in_progress`, `unproven`, `request_limit_reached`, and `ran_as_root`. Only `trawld --doctor` reports these additional codes:

| Reason | Meaning |
|--------|---------|
| `session_not_read_only` | Database session did not start read-only with doctor timeouts, so no queries ran. Check URL `options` and `PGOPTIONS`, and connect directly instead of through a pooler that strips startup options |
| `connection_lost` | Database connection dropped after authentication or before completing startup |
| `query_failed` | A read-only database query returned an error after authentication |
| `protocol_error` | Database server sent an unreadable message, so the connection was dropped and other checks continued. Verify the URL targets PostgreSQL |
| `not_postgres` | With `failed`: under `sslmode=disable` or `allow`, the target did not reply as PostgreSQL, so the doctor aborted. Verify host and port |
| `interrupted` | Listener closed or reset the connection before completing TLS or the health response |
| `ambiguous_address` | Listener address resolved to multiple IPs and none served the on-disk certificate. Set `[server] http_addr` to one explicit IP and port |

Special states:

- **First-start initialization (`will_initialize`).** When state is absent or uninitialized because `trawld` has not started yet (an empty or behind app-state schema, an absent or empty data root on an ingest node, or an absent generated certificate), the check reports `complete` with reason `will_initialize`. A fresh installation exits with code `3` because its listener is `not_sampled` (`not_listening`), and exits `1` only if something must be fixed before first start. States that boot rejects always fail: an empty or behind Fleet schema (run `fleet-admin migrate`), an unsupported epoch, an owned root without an epoch, or a dirty, ahead, or foreign migration ledger.
- **Permission tightening (`will_tighten`).** At every start, `trawld` strips group and other permissions from storage roots without modifying contents beneath them. `server.data.root` predicts this as `complete` with reason `will_tighten` and changes nothing itself. Startup can still fail if an immutable attribute blocks chmod. Failed rows identify roots by kind only (never path or owner), whereas startup errors print path, owner, and mode.
- **Active migrations.** An active migration lock on a fresh or behind schema reports `not_sampled` (`migration_in_progress`). A current schema reports `complete` even while locked, and a dirty ledger always reports `failed`.
- **Catalog mismatch.** Always reports `failed` on every node type when the data root belongs to a different catalog than the app-state database. Resolve by pointing the app-state database at the matching catalog, restoring both database and data from the same backup, pointing `[data] path` at a new root, or starting an ingest node intentionally to adopt the corpus (lossy if fields are already pinned).

#### Exit codes

| Code | Meaning |
|------|---------|
| `0` | `pass`: every check is `complete` or `not_configured` |
| `1` | `fail`: at least one check is `failed` |
| `2` | Usage error, such as a missing `--config` |
| `3` | `incomplete`: no check failed, and at least one is `not_sampled` |

Failures take precedence over `not_sampled`. `trawl doctor` uses the same exit codes.

#### Run as root

Because root can read files the service user cannot, a root run cannot prove service-user access. `server.data.root` reports `not_sampled` with reason `ran_as_root` instead of testing permissions, read-only filesystems, or ownership, though missing uncreatable directories, non-directory roots, and symlink roots still fail. Likewise, `server.tls.material` skips writability checks on `tls/` and `tls-key/` and reports `ran_as_root` if generated directories or keys belong to another UID. Content checks still run, and dependent checks proceed, but a root run never exits `0`. Run the doctor as the service user to verify filesystem access.

#### Side effects

`trawld --doctor` writes nothing, acquires no locks, runs no migrations, and disables crash-dump capture even if `TRAWL_CRASH_DUMP_DIR` is set. It opens read-only database sessions with bounded reads and timeouts, never sends API keys or events, and reads each database TLS file once.

The doctor trusts the database servers and credential files configured in `trawld.toml`. Because the PostgreSQL driver does not bound server messages, under `sslmode=disable` or `allow` the doctor sends an unauthenticated startup probe first and reads 5 bytes to reject non-PostgreSQL servers (failing with `not_postgres` if the type is not `R`, `E`, or `v`, or if length exceeds 8 KiB). Under stricter `sslmode` values, the driver sends `SSLRequest` directly.

On a real PostgreSQL server, this probe registers as one extra connection attempt. SCRAM logs only the connection when `log_connections` is enabled, `trust` or `peer` opens a brief read-only session, and PAM lockout modules such as `pam_faillock` may count a failed attempt.

A health probe that triggers a `503` from a running `trawld` emits an `http_failure` telemetry event on that server.

#### What the output never contains

Rows identify configuration sources (such as `FLEET_DATABASE_URL from the environment`), never values. Output omits URLs, hostnames, passwords, certificate details, catalog IDs, listener addresses, and driver or OS error strings. It may include selected config or credential file paths and the running user and UID.

### Check the web proxy with `trawl-web --doctor`

```bash
trawl-web --doctor --config /etc/trawl/trawld.toml
trawl-web --doctor --config /etc/trawl/trawld.toml --format json
```

`trawl-web --doctor` verifies from the proxy host whether `trawl-web` can start, preserve browser sessions across restarts, and reach `trawld` with verified TLS. It reads the config file and current process environment, sends one health request to `trawld` through the proxy's client, and prints one row per check. `--format` accepts `table` or `json` (defaulting to `table` on a TTY and `json` otherwise). The JSON output shares the versioned schema with `trawld --doctor`, with `vantage` set to `web`.

You must pass `--config PATH` explicitly, because relying on `TRAWL_CONFIG` alone exits with code `2`. Run it as the service user with the service's environment (see [verify the installation](/operate/deployment/#verify-the-installation)). `trawl-web --doctor` does not inspect `trawld`'s databases, corpus, or listener certificate. Use `trawld --doctor` for those.

#### Checks

A check runs only if its prerequisites completed. Otherwise, it reports `not_sampled` with reason `blocked` and lists the prerequisite in `blocked_by`.

| Check | Asserts | Prerequisite |
|-------|---------|--------------|
| `proxy.config` | Config parses as the full `trawld.toml` schema and `bind_addr` resolves as `host:port` (failures exit `1`, not `2`) | none |
| `proxy.identity` | Effective user and UID of the diagnostic run | none |
| `proxy.public_origins` | Non-empty list of valid browser origins resolves, reporting the config or `FLEET_SESSION_PUBLIC_ORIGINS` source | `proxy.config` |
| `proxy.cookie_settings` | Cookie domain, path, `Secure` flag, and lifetime resolve. Fails if `Secure` is off with any non-loopback origin (`localhost`, `127.0.0.0/8`, `[::1]`) | `proxy.config`, `proxy.public_origins` |
| `proxy.cookie_key` | Persistent cookie key source resolves and is readable (32-byte file or base64 env var), or `not_configured` (`ephemeral_each_start`) if none is set | `proxy.config` |
| `proxy.upstream.trust` | `upstream_url` is `https` without credentials, `upstream_connect_addr` matches it, and platform roots or PEM `upstream_ca_path` load | `proxy.config` |
| `proxy.upstream.health` | `GET /api/v1/health` verifies `trawld`'s certificate and returns non-`unavailable` health, followed by `proxy.upstream.health.<key>` rows | `proxy.upstream.trust` |

Details on upstream health and file checks:

- **Cookie key and CA readability.** If the running user cannot read `cookie_secret_path` or `upstream_ca_path`, the check reports `not_sampled` with reason `permission_denied`. An absent `upstream_ca_path` reports `not_sampled` with reason `ca_not_present`.
- **Per-check rows.** Only checks reported by `trawld` get `proxy.upstream.health.<key>` rows. Unexpected check names collapse into one `failed` `proxy.upstream.health._invalid` row without printing them.
- **Health request failure modes.** The probe follows the exact path and hostname verification used by signed-in browser traffic:
  - Rejected TCP connection: `failed` with reason `connection_refused`
  - Unverified certificate: `failed` with reason `certificate_not_trusted`
  - HTTP redirect: `failed` with reason `redirect_refused`
  - Other TLS handshake error: `failed` with a summary sentence
  - Other HTTP status (such as `502` from an intermediate proxy): `failed` with the status code (never misreported as a certificate error)
  - Connection or response timeout: `not_sampled` with reason `timed_out`
  - Corpus recovering after restart: `not_sampled` with reason `recovering`
  - Request limit reached: `not_sampled` with reason `request_limit_reached` and no per-check rows (uses the [probe allowance](#the-request-limit), so retry later with backoff)

#### Outcomes

| Outcome | Meaning |
|---------|---------|
| `complete` | The assertion succeeded |
| `failed` | The assertion failed |
| `not_configured` | No persistent cookie key is configured, so browser sessions end on restart |
| `not_sampled` | The check could not run. See the `reason` field |

Shared `not_sampled` reasons include `blocked`, `permission_denied`, `timed_out`, `too_large`, `interrupted`, `unreadable`, `recovering`, `request_limit_reached`, `ca_not_present`, and `ran_as_root`. Only `trawl-web --doctor` reports these codes:

| Reason | Meaning |
|--------|---------|
| `ca_not_present` | With `not_sampled`: `upstream_ca_path` does not exist yet. Start `trawld` to generate it, then re-run. Until then, `trawl-web` returns `503` for upstream requests |
| `ephemeral_each_start` | With `not_configured`: no cookie key source is set, so `trawl-web` generates a new key on every start. Set `cookie_secret_path` to persist sessions |
| `connection_refused` | With `failed`: upstream rejected the TCP connection. Verify `trawld` is running and check `upstream_url` and `upstream_connect_addr` |
| `certificate_not_trusted` | With `failed`: `trawld`'s certificate did not verify against resolved trust or did not match the `upstream_url` hostname |
| `redirect_refused` | With `failed`: upstream returned a redirect. `trawld`'s health endpoint never redirects, so the upstream address reached a different server |

A configuration with no cookie key can still exit `0` because `not_configured` is not a failure. Before `trawld`'s first start on a Debian installation, `proxy.upstream.trust` reports `not_sampled` (`ca_not_present`), `proxy.upstream.health` is `blocked`, and the doctor exits `3`.

#### Exit codes

| Code | Meaning |
|------|---------|
| `0` | `pass`: every check is `complete` or `not_configured` |
| `1` | `fail`: at least one check is `failed` |
| `2` | Usage error, such as `--config` missing from the command line |
| `3` | `incomplete`: no check failed, and at least one is `not_sampled` |

Failures take precedence over `not_sampled`. `trawld --doctor` and `trawl doctor` use the same exit codes.

#### Run as root

Because root bypasses file permissions, a root run cannot prove that the `trawl-web` user can read its files. `proxy.identity` reports `not_sampled` with reason `ran_as_root` (unlike `trawld --doctor`, where identity stays `complete`), so a root run never exits `0` even when using an environment key and platform trust. When using `cookie_secret_path`, a valid file also reports `not_sampled` (`ran_as_root`), while invalid file content (such as a wrong key length) still fails. Environment keys are validated normally. Run as the service user to verify file access.

#### Side effects

`trawl-web --doctor` never binds `bind_addr`, generates keys, touches databases, logs config values, or writes files. Because it does not bind the listen address, an address conflict with another process is caught only at startup. It reads the config, cookie key, and CA files once each under size and time limits, and resolves hostnames in `bind_addr` via the system resolver.

It sends one unauthenticated `GET /api/v1/health` request (no API key, `Authorization` header, or cookie), rejects redirects, never retries, ignores `HTTPS_PROXY`, enforces connection and response timeouts, and reads at most 64 KiB. If `upstream_url` contains credentials, `proxy.upstream.trust` fails and no request is sent. A health probe that triggers a `503` from `trawld` emits an `http_failure` telemetry event on that server.

#### What the output never contains

Rows identify configuration sources (such as `FLEET_SESSION_PUBLIC_ORIGINS` or the config file), never values. Output omits origins, hostnames, upstream URLs, listen addresses, certificate subjects or SANs, key bytes, and TOML or OS error text. It may include selected config, cookie key, and CA file paths, the running user and UID, and the `cookie_secret_env` variable name if it is a plain identifier that does not decode as a key.
