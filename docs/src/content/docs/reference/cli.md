---
title: CLI & TUI
description: Command syntax, options, defaults, exit codes, and output formats for the trawl binary.
---

The `trawl` binary runs the terminal UI, executes and validates queries, previews ingest batches, manages the field catalog, diagnoses connections, runs local Docker trials, serves the [MCP server](#mcp-mode), and drives a running TUI over a Unix socket. For catalog procedures, see [catalog administration](/operate/catalog/).

## Subcommands at a glance

| Subcommand | Description |
|------------|-------------|
| *(none)* | Open the interactive terminal UI ([TUI mode](#tui-mode)). |
| `query` | Execute a DSL query against a server or local Parquet files ([Query mode](#query-mode)). |
| `validate` | Parse and check a query without executing it ([Validate mode](#validate-mode)). |
| `preview-ingest` | Preview how `trawld` canonicalizes and validates a sample batch ([Preview ingest mode](#preview-ingest-mode)). |
| `schema` | Inspect fields and type conflicts, repin fields, reclaim pins, and acknowledge degraded pins ([Schema mode](#schema-mode)). |
| `doctor` | Verify configuration, transport, TLS, health, API key identity, and browser origin ([Doctor mode](#doctor-mode)). |
| `trial` | Create, inspect, stop, or delete a disposable local Docker stack ([Trial mode](#trial-mode)). |
| `mcp` | Run the MCP server on stdin and stdout for a configured profile ([MCP mode](#mcp-mode)). |
| `driver` | Control a running TUI session over a Unix socket ([Driver mode](#driver-mode)). |

## Global options

Every subcommand accepts these flags:

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| `-p, --profile` | `<NAME>` | *(none)* | Named profile from the config file. Overrides `[server]`. `trial` is reserved for [Trial mode](#trial-mode). |
| `--url` | `<URL>` | `https://localhost:5514` | Server API URL. |
| `--token` | `<TOKEN>` | *(none)* | API token. Cannot be combined with `--token-file`. |
| `--token-file` | `<PATH>` | *(none)* | Read the API token from a file. Cannot be combined with `--token`. |
| `--insecure` | *(flag)* | `false` | Skip TLS certificate verification. |
| `-c, --config` | `<PATH>` | `~/.config/trawl/config.toml` | Config file path. |
| `-V, --version` | *(flag)* | | Print the version and exit. |
| `-h, --help` | *(flag)* | | Print help and exit. |

Command-line flags override environment variables, which override the config file. Saved and exported tokens are bound to their associated URL and are never sent to a different server. See [Where a token goes](#where-a-token-goes). For profile, `[ui]`, and `[tail]` settings, see [client configuration](/reference/configuration/#client-configuration).

[`trawl doctor`](#doctor-mode) and [`trawl mcp`](#mcp-mode) enforce stricter option rules. Neither accepts ambient connection environment variables, `trawl doctor` has no default URL, and both reject unsupported flag combinations.

Whenever `insecure` is active from `--insecure`, `TRAWL_INSECURE`, `[server]`, or a profile, `trawl` prints one warning line to stderr before any other output. Stdout is unchanged.

### Where a token goes

`trawl` resolves the target URL first, using the highest-precedence source that is set:

1. `--url` on the command line
2. `TRAWL_URL`
3. `url` in the selected profile
4. `url` in `[server]`, or `https://localhost:5514` if unset

Next, `trawl` resolves the API token in this order:

1. `--token` on the command line
2. `--token-file PATH` on the command line
3. `TRAWL_TOKEN`
4. `token` in the selected profile
5. `token` in `[server]`

Tokens passed via `--token` or `--token-file` apply to any target URL. Passing both is a usage error. `--token-file` reads a regular UTF-8 file up to 4 KiB and trims surrounding whitespace. It fails if the file is missing, unreadable, empty, not a regular file, larger than 4 KiB, or invalid UTF-8. It has no environment variable equivalent.

All other token sources are bound to a specific API base URL:

- `token` in `[server]` binds to `url` in `[server]`.
- A profile's `token` binds to that profile's `url` (or `[server].url` if the profile omits `url`).
- A profile without its own `token` can use `[server].token` only when the resolved target equals `[server].url`. A profile that overrides only trust settings (such as `insecure = true`) therefore reuses `[server].token`.
- `TRAWL_TOKEN` binds to `TRAWL_URL` when both are set, otherwise it binds to the saved profile or `[server]` URL.

`trawl` sends a bound token only when the target matches its binding. If they differ, `trawl` exits with an error before sending any request. The error identifies the token source and target source, notes that the API bases differ, and suggests `--token` or `--token-file`, without printing any token, file path, or URL. When overriding `--url` to reach a different server, supply `--token` or `--token-file` even if `TRAWL_TOKEN` is set:

```bash
trawl --url https://lab-logs.example.com:5514 \
  --token-file ~/.config/trawl/lab.key query 'last=15m | head 20'
```

Token resolution never falls through to a lower-precedence source. An empty `TRAWL_TOKEN`, an unreadable `--token-file`, or a mismatched token binding fails immediately even if a matching token exists in the config file.

Two URLs share the same API base when their scheme, host, port, and path prefix match. Scheme and host are case-insensitive, default ports (`443` for `https`, `80` for `http`) match omitted ports, and a single trailing `/` is ignored, so `https://Logs.example.com:443/` equals `https://logs.example.com`. Different path prefixes (such as `/a` vs `/b` or `/Trawl` vs `/trawl`), different ports, `localhost` vs `127.0.0.1`, and a trailing dot on a hostname all define distinct bases.

Every URL `trawl` accepts from flags, environment variables, `[server]`, or a profile must be an `http` or `https` URL with a host. URLs cannot include credentials (`user@` or `user:password@`), a query string, a fragment, a backslash, or whitespace. Percent-encoded `%3F` or `%23` in the path is treated as a query or fragment and rejected. `trawl` validates every URL before reading any token and never echoes rejected URLs in error messages.

`trawl` honors `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`, and their lowercase forms. Requests routed through a proxy include the API token. Over `http`, the proxy can read the token directly. Over `https`, the proxy can read the token if `insecure` is enabled or if it presents a certificate trusted by the system store or `ca_cert`. To bypass proxies for a server, unset both uppercase and lowercase proxy variables or add the server to `NO_PROXY`.

### Pin a CA with `ca_cert`

`ca_cert` specifies a PEM file of trusted CA certificates under `[server]` or `[profiles.<name>]`. It has no CLI flag or environment variable. When set, `trawl` trusts only the CAs in that file rather than the system trust store, while keeping hostname verification active.

The path must be absolute or begin with `~`. A profile inherits `[server].ca_cert`, and setting `ca_cert = ""` in a profile clears the inherited value. `trawl` reads the file before its first request and fails if the file is missing, unreadable, or empty. Combining `ca_cert` with an effective `insecure` setting from any source is an error. See [client configuration](/reference/configuration/#client-configuration).

## Environment variables

| Variable | Equivalent flag | Description |
|----------|-----------------|-------------|
| `TRAWL_PROFILE` | `-p, --profile` | Named profile to select. |
| `TRAWL_URL` | `--url` | Server API URL. |
| `TRAWL_TOKEN` | `--token` | API token, bound to `TRAWL_URL` or the saved URL. See [Where a token goes](#where-a-token-goes). |
| `TRAWL_INSECURE` | `--insecure` | Skip TLS certificate verification. |
| `RUST_LOG` | *(TUI only, default `warn`)* | Tracing filter for `~/.config/trawl/tui.log`. |

`trawl doctor` rejects execution if `TRAWL_PROFILE`, `TRAWL_URL`, `TRAWL_TOKEN`, or `TRAWL_INSECURE` is set. See [Refused command lines](#refused-command-lines).

## Exit codes

| Code | Meaning |
|------|---------|
| `0` | Command succeeded. |
| `1` | Command failed. `trawl` writes the error to stderr (broken pipes exit silently). For `trawl doctor`, indicates verdict `fail`. For `trawl preview-ingest`, indicates a complete report with at least one rejected event. |
| `2` | Usage error or command line rejected by `trawl doctor` or `trawl mcp`. `trawl` writes the reason to stderr. For `trawl preview-ingest`, also indicates any error that prevents a complete report. |
| `3` | `trawl doctor` only. Indicates verdict `incomplete`. |

## TUI mode

```text
trawl [--driver [PATH]]
```

Run `trawl` with no subcommand to launch the interactive terminal UI, which includes a multi-tab query editor, schema browser, query history, saved queries, live tail over SSE, and result search. Tracing writes to `~/.config/trawl/tui.log` instead of stderr.

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| `--driver` | `[PATH]` | `~/.config/trawl/driver.sock` | Listen on a Unix socket for programmatic control. The socket path is optional. |

```bash
trawl -p dev
```

## Query mode

```text
trawl query <QUERY> [--data GLOB] [-f FORMAT] [-o PATH]
```

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| `--data` | `<GLOB>` | *(none)* | Parquet file glob for embedded local queries. Contacts no server. |
| `-f, --format` | `table\|json\|csv\|parquet` | `table` on a TTY, `json` on a pipe | Output format. |
| `-o, --output` | `<PATH>` | *(stdout)* | Write output to a file. Required for `parquet`. |

```bash
trawl query "_severity>=error last=1h | stats count() by service"
```

### Output formats

| Format | Shape | Notes |
|--------|-------|-------|
| `table` | Box-drawing table with a row-count footer. | Appends the incomplete-results footer when degraded pins apply. |
| `json` | Newline-delimited JSON, one object per row. | Ready to pipe into `jq`. |
| `csv` | RFC 4180 CSV. | Prefixes strings starting with `=`, `+`, `-`, `@`, tab, or `\|` with `'`. |
| `parquet` | Snappy-compressed Parquet file. | Requires `-o, --output`. |

```bash
trawl query "last=1h | stats count() by service" | jq '.service'
```

### Sender text on a terminal

Sender-supplied field names and values can include control characters (such as `ESC`), bidirectional controls, zero-width characters, and soft hyphens. `trawl query`, `trawl schema`, and status or result output from `trawl driver` neutralize these characters before writing to a terminal. `trawl driver capture` outputs the screen exactly as rendered by the TUI.

| Format | On a terminal | In a pipe or `-o` file |
|--------|---------------|------------------------|
| `table` | Replaces unsafe characters with `�` (U+FFFD) or printable escapes. Line breaks inside cell values can remain line breaks. | Same as on a terminal. |
| `json` | Encodes unsafe characters in keys and strings as `\uXXXX` escapes so JSON parsers read the original value. | Unchanged. |
| `csv` | Replaces unsafe characters with `�` or printable escapes. | Unchanged. |

These commands also sanitize unsafe characters on stderr, though line breaks inside quoted usage-error arguments can remain line breaks. `trawl schema` sanitizes `acked_by`, `note`, and repin cancel `detail` fields in every output format.

### The incomplete-results footer

When a query reads a field with a degraded pin, `table` output appends a warning line below the row count:

```text
note: results may be incomplete — degraded field(s): duration (see: trawl schema field duration)
```

With `-o, --output`, `trawl` writes this footer to stderr so the output file contains only data rows. `json`, `csv`, and `parquet` never print the footer because the HTTP response includes `degraded_fields`. Embedded mode reads no catalog and never prints it.

### Embedded mode

`--data` executes queries against local Parquet files using an ephemeral DuckDB connection, with no server, no hot buffer, no authentication, and no row limit.

```bash
trawl query --data 'data/**/*.parquet' "* | stats count() by service"
```

## Validate mode

```text
trawl validate <QUERY>
```

`trawl validate` parses a query and runs the semantic checks shared across both query lanes without executing it. Checks cover function names and argument counts, literal arguments (such as date units, format strings, and [JSON paths](/reference/dsl/#json-paths)), aggregate placement, and output column uniqueness.

When an API token is configured, `trawl` validates against the server. When no token is configured from any source, `trawl` runs the checks locally. A token bound to a different URL fails rather than falling back to local validation. See [Where a token goes](#where-a-token-goes).

An invalid query prints its diagnostics to stderr and exits non-zero:

```bash
trawl validate "_severity>=error | stats count() by host"
# refused: $[ has no array index
trawl validate '* | let k = json(message, "$[")'
```

## Preview ingest mode

```text
trawl preview-ingest [FILE|-] [--peer-ip IP] [--json]
```

Submits a sample batch to `POST /api/v1/ingest/preview` and prints how `trawld` canonicalizes, repairs, or rejects each event without storing anything. The input uses the same NDJSON or JSON array format as `/api/v1/ingest`, limited to 500 events and `[server] max_request_body_bytes` (128 KiB by default). Requires the `server_manage` permission. See [ingest preview](/operate/ingestion/#ingest-preview) for scope and guarantees.

| Argument or flag | Value | Default | Description |
|------------------|-------|---------|-------------|
| `FILE` | `<PATH>` or `-` | *(stdin)* | Input file. Omit or pass `-` to read from stdin. |
| `--peer-ip` | `<IP>` | *(none)* | Peer IP address `trawld` should simulate. If omitted, `trawld` uses `192.0.2.1` and flags events without `host` as sender-dependent. |
| `--json` | *(flag)* | `false` | Output the raw JSON report instead of a table. |

Table output includes a header line, one row per event in input order, and a footer summary. Control, bidirectional, and zero-width characters in sample values render as `�`.

The header line reports the peer IP, whether `--peer-ip` supplied it, whether it matches a trusted relay, and the shared arrival timestamp:

```text
peer 192.0.2.1 (placeholder, no --peer-ip given; an event without a host depends on the sender), not a trusted relay; arrival 2026-10-01T12:00:00.000000Z
peer 10.0.0.7 (given), not a trusted relay; arrival 2026-10-01T12:00:00.000000Z
```

Empty cells show `-`. Rejected rows show `-` in every column except `index`, `outcome`, `host`, and `reason or changes`.

| Column | Shows |
|--------|-------|
| `index` | Event position in the sample. Blank lines in NDJSON increment the index. |
| `outcome` | `accepted` or `rejected`. |
| `env` | Canonical `env`. |
| `service` | Canonical `service`. |
| `host` | Canonical `host`, followed by `(sender)` when derived from the peer IP (or `(sender)` alone on a rejected row with no `host` and no `--peer-ip`). |
| `_time` | Canonical timestamp and source field (such as `2026-01-01T10:00:00.000000Z (_time)`), `arrival` when no source existed, or `arrival (bad timestamp)` when the first source failed to parse. |
| `_severity` | OTel level and source field (such as `warn (level)` or `warn (level, skipped severity)`), numeric level if unnamed, `missing` if no source existed, or `unmapped (severity)` if none mapped. |
| `repairs` | Repair codes applied by `trawld`, one per line in execution order. |
| `reason or changes` | For rejected events, `<reason_code>: <message>`. For accepted events, one field change per line (`Level → level`, `ctx dropped`, `ctx truncated`, or `ctx stringified`). |

The footer summarizes totals and notes how many events depend on the sender address:

```text
5 event(s): 3 accepted, 2 rejected; 2 depend on the sender's address (pass --peer-ip)
```

```bash
trawl -p prod preview-ingest capture.ndjson
head -n 50 capture.ndjson | trawl -p prod preview-ingest - --json | jq '.events[] | select(.outcome == "rejected")'
```

Exit codes for `trawl preview-ingest`:

| Code | Meaning |
|------|---------|
| `0` | All events accepted. Repairs and sender-dependent hosts still exit `0`. |
| `1` | Complete report returned with at least one rejected event (including invalid JSON lines). |
| `2` | No complete report due to usage errors, unreadable input, connection or HTTP errors, or inconsistent report counts. HTTP `404` prints `trawl: this server does not ingest: ingest is disabled on it, or it predates the ingest preview`. |

## Schema mode

```text
trawl schema <SUBCOMMAND>
```

Schema subcommands inspect and manage the field catalog: pinned types, per-service observations, and type conflicts. Read commands require `schema_read`. Repin, cancellation, pin reclamation, and acknowledgement require `schema_write`. `trawl schema repin --wait` can follow its own job by ID with `schema_write` alone.

All schema subcommands accept `-f, --format` (`table`, `json`, or `csv`) with the same TTY auto-detection as `query`. `--last` accepts `s`, `m`, `h`, `d`, and `w`. Field names fold to ASCII lowercase.

### Fields

```text
trawl schema fields [--service NAME] [--last WINDOW] [--limit N] [--data GLOB] [-f FORMAT]
```

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| `--service` | `<NAME>` | *(all)* | Filter to fields observed for this service. |
| `--last` | `<WINDOW>` | *(all)* | Filter to fields observed within this window. |
| `--limit` | `<N>` | `500` | Maximum fields to list. Clamped by the server to the 10,000-pin cap. |
| `--data` | `<GLOB>` | *(none)* | Embedded listing over local Parquet files (names and physical types only). |

Output includes a `degraded` column, and catalog usage (`N/M pins used`) prints to stderr. Embedded mode runs a plain `DESCRIBE` with no catalog metadata.

```bash
trawl schema fields --service nginx --last 7d
```

### Field

```text
trawl schema field <NAME> [--limit N] [--after CURSOR] [-f FORMAT]
```

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| `--limit` | `<N>` | `100` | Service observations per page (maximum `1000`). |
| `--after` | `<CURSOR>` | *(first page)* | Opaque cursor from a previous page. Pass it unchanged. |

Shows the field's pinned type, degraded status, bounded conflict samples, and per-service observations. Conflict rows and lifetime totals cover different windows. See [degraded pins](/operate/catalog/#read-a-degraded-pin).

```bash
trawl schema field duration
```

### Conflicts

```text
trawl schema conflicts [--field NAME] [--service NAME] [--last WINDOW] [--limit N] [-f FORMAT]
```

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| `--field` | `<NAME>` | *(all)* | Filter to conflicts on this field. |
| `--service` | `<NAME>` | *(all)* | Filter to conflicts from this service. |
| `--last` | `<WINDOW>` | *(all)* | Filter to conflicts recorded within this window. |
| `--limit` | `<N>` | `100` | Maximum conflict rows (maximum `1000`). |

```bash
trawl schema conflicts --field duration --service envoy --last 7d
```

### Repin

```text
trawl schema repin <FIELD> --to TYPE [--dialect otel|syslog] [--dry-run] [--force]
    [--yes] [--wait] [--max-nulled-rows N] [--max-ambiguous-rows N] [-f FORMAT]
```

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| `--to` | `<TYPE>` | *(required)* | Target type: `BIGINT`, `DOUBLE`, `TIMESTAMP`, `BOOLEAN`, `VARCHAR`, or `SEVERITY` (case-insensitive). |
| `--dialect` | `otel\|syslog` | `otel` | Numeric severity ladder for historical rewrites. Valid only with `--to severity`. |
| `--dry-run` | *(flag)* | `false` | Scan and record a report job without rewriting the corpus. |
| `--force` | *(flag)* | `false` | Allow projected row nulling or run a same-type resurrection pass within the configured ceilings. |
| `--yes` | *(flag)* | `false` | Skip interactive confirmation. Required when stdin is not a TTY. |
| `--wait` | *(flag)* | `false` | Poll this job by ID until it reaches a terminal state. |
| `--max-nulled-rows` | `<N>` | derived | With `--force`, maximum rows the rewrite may null. |
| `--max-ambiguous-rows` | `<N>` | derived | With `--force` and `--to severity`, maximum dialect-ambiguous numbers allowed. |

Repin requires an ingest-enabled server. If you omit `--max-nulled-rows` or `--max-ambiguous-rows` with `--force`, `trawl` derives the ceiling from the preview scan with 10% headroom (minimum +10 rows) and prints the bound ceiling. `requires_force` in a dry-run report indicates whether execution without `--force` will be rejected.

With `--wait`, `trawl` exits `0` when the rewrite or dry-run report completes, and exits non-zero on any other terminal state or if the job disappears from status. See [the repin procedure](/operate/catalog/#repin-a-field) and [severity repinning](/operate/catalog/#repin-to-severity).

```bash
trawl schema repin duration --to BIGINT --dry-run
```

### Repin status

```text
trawl schema repin-status [-f FORMAT]
```

Requires `schema_read`. Returns the active repin job, or the most recent completed job when none is running. Takes no job ID. Use `trawl schema repin --wait` to track a specific job by ID.

```bash
trawl schema repin-status
```

### Repin cancel

```text
trawl schema repin-cancel [-f FORMAT]
```

Exits `0` when the server accepts the cancellation request, and non-zero if no job is running or cutover has already started. Acceptance confirms the request was queued, not that cancellation has finished. `json` and `csv` return a single record with verdict, detail, and job columns. `table` prints the status sentence above the job table. See [cancellation and verification](/operate/catalog/#cancel-the-repin).

```bash
trawl schema repin-cancel
```

### Reclaim dead pin slots

```text
trawl schema gc-pins [--dry-run] [--older-than WINDOW] [-f FORMAT]
```

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| `--dry-run` | *(flag)* | `false` | Report reclaimable pins without deleting metadata. There is no `--yes` prompt, so omitting `--dry-run` deletes immediately. |
| `--older-than` | `<WINDOW>` | `30d` | Minimum unobserved duration. Raised to the retention floor if the floor is longer. |

The output prints the requested window, retention floor, and effective window. Summary text prints to stderr for `json` and `csv`, and to stdout for `table`. See [pin reclamation](/operate/catalog/#reclaim-unused-pins).

```bash
trawl schema gc-pins --dry-run --older-than 90d
```

### Acknowledge a degraded pin

```text
trawl schema ack <FIELD> [--note TEXT | --clear] [-f FORMAT]
```

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| `--note` | `<TEXT>` | *(none)* | Reason for accepting the degraded pin (max 1024 bytes). Conflicts with `--clear`. |
| `--clear` | *(flag)* | `false` | Remove an existing acknowledgement. |

An acknowledgement covers only conflict evidence recorded before you run the command. A new conflict episode re-raises the degraded badge.

```bash
trawl schema ack duration --note "fix due Friday"
```

## Doctor mode

```text
trawl doctor --url URL [--token-env NAME | --token-file PATH] [--insecure] [--web-url ORIGIN] [-f FORMAT]
trawl doctor -p NAME [-c PATH] [--web-url ORIGIN] [-f FORMAT]
```

`trawl doctor` verifies a client connection from the local machine. It checks client configuration, API transport, TLS verification, server health, API key identity, and (with `--web-url`) the browser origin. It prints one line per check plus a verdict and exits with the verdict's exit code. It never runs queries, ingests events, or signs in with a key.

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| `--url` | `<URL>` | *(none)* | Target API URL. Ignores the config file. |
| `-p, --profile` | `<NAME>` | *(none)* | Client profile to check. Pass `trial` to check the [local trial](#the-reserved--p-trial-profile). |
| `--token-env` | `<NAME>` | *(none)* | With `--url`, read the API key from environment variable `NAME`. |
| `--token-file` | `<PATH>` | *(none)* | With `--url`, read the API key from this file. |
| `--insecure` | *(flag)* | `false` | With `--url`, disable certificate verification. `api.tls` fails and no key is sent. |
| `-c, --config` | `<PATH>` | `~/.config/trawl/config.toml` | With `--profile`, path to the config file. |
| `--web-url` | `<ORIGIN>` | *(none)* | Also check this `trawl-web` browser origin. |
| `-f, --format` | `table\|json` | `table` on a TTY, `json` on a pipe | Output format. |

```bash
trawl doctor -p prod --web-url https://trawl.example.com
```

### Target and key

Specify either `--url` or `--profile`, never both. `--url` has no default in doctor mode.

With `--url`, `trawl doctor` ignores the config file and reads a key only from `--token-env NAME` or `--token-file PATH`. If neither is given, `api.identity` reports `not_configured`. If the environment variable is unset, empty, or invalid UTF-8, or if the token file is missing, unreadable, empty, not a regular file, or larger than an API key, `connection.config` fails and identifies the source without printing its value.

With `--profile NAME`, the config file must exist and define `[profiles.NAME]` with a `url`. If the file, profile, or `url` is missing, `connection.config` fails and skips all API checks. When `--web-url` is also set, `web.*` checks still run independently. `trawl doctor` reads only the profile's own `token` and never falls back to `[server].token`, so a profile without `token` reports `not_configured` for `api.identity`. `ca_cert` and `insecure` inherit from `[server]` as usual.

`-p trial` resolves the [reserved trial profile](#the-reserved--p-trial-profile): the trial API URL, operator key, and pinned CA certificate.

### Trust

With `--url`, `trawl doctor` verifies the API certificate against system roots only. To check a server using a self-signed or private CA certificate, configure [`ca_cert`](#pin-a-ca-with-ca_cert) in a CLI profile and run `trawl doctor -p NAME`. When `ca_cert` is set, `trawl doctor` trusts only the CAs in that file.

`--web-url` must be an `https` origin, or an `http` origin on `localhost` or a loopback address (`127.0.0.1` or `[::1]`). `trawl doctor` verifies `--web-url` against system roots only, matching browser behavior. Private CAs on `--web-url` are not supported and fail `web.transport`.

### Refused command lines

`trawl doctor` exits `2` without making any network requests if any of these conditions hold:

- `TRAWL_URL`, `TRAWL_PROFILE`, `TRAWL_TOKEN`, or `TRAWL_INSECURE` is set, even to an empty string. The error identifies the variable name without its value. Unset the variable and pass `--url` or `--profile`.
- `--token` is passed. `trawl doctor` never accepts a raw key on the command line.
- Neither `--url` nor `--profile` is passed, or both are passed.
- `--profile` is combined with `--insecure`, `--token-env`, or `--token-file`.
- `-c` is combined with `--url`.
- `--token-env` and `--token-file` are both passed.
- `--url` or `--web-url` includes credentials (`user@` or `user:password@`), a query string, a fragment, or `%3F` or `%23` in the path. The error does not echo the URL.
- `--url` or `--web-url` is not an `http` or `https` URL with a host.
- `--web-url` includes a path or uses `http` with a non-loopback host.

A profile `url` containing credentials, a query, or a fragment fails `connection.config` instead of exiting `2`.

### Checks

Checks run in the order listed below. If a prerequisite is not `complete`, dependent checks report `not_sampled` with reason `blocked`, and `blocked_by` identifies the blocking check.

| ID | Proves | Prerequisite |
|----|--------|--------------|
| `connection.config` | Flags or profile resolve to a valid URL, trust mode, and key source (`source` identifies where they came from, such as ``CLI profile `prod` in ~/.config/trawl/config.toml``). | None |
| `api.transport` | A connection opens to the API origin via an unauthenticated `GET /api/v1/health`. | `connection.config` |
| `api.tls` | The API certificate verifies under system roots or the pinned CA. | `api.transport` |
| `api.health` | The health endpoint returns a valid Trawl health JSON document (`status`, `checks`, `version`) matching its HTTP status code. | `api.tls` |
| `api.health.<key>` | One row per check reported by `trawld`, sorted by name. | `api.health` |
| `api.health._invalid` | Server reported an invalid check name outside `[a-z][a-z0-9_]{0,63}` (always `failed`). | `api.health` |
| `api.identity` | `GET /api/v1/whoami` returns HTTP `200` and accepts the configured key. | `api.health` and a key |
| `web.transport` | `GET /healthz` on `--web-url` returns HTTP `200` with body `ok`. | `--web-url` set |
| `web.origin` | `trawl-web` accepts `--web-url` as a browser origin via `POST /api/auth/login`. | `web.transport` |

Check-specific failure and warning details:

- **`api.tls`.** An `http` URL fails with `connection is not TLS`. `--insecure` or `insecure = true` fails with `certificate not verified`.
- **`api.health`.** Valid pairs are HTTP `200` with `ok` or `degraded`, and HTTP `503` with `unavailable`. Missing `checks` or `version`, or any other HTTP status, fails with `not a trawl health answer`. Mismatched HTTP status and body status fail with `status and body disagree`. HTTP `503` with error code `request_limit_reached` returns `not_sampled` (`request_limit_reached`), meaning `trawld` hit its request cap and you should retry with backoff. No API key is sent during this check, and a failed `api.health` blocks key transmission.
- **`api.health.<key>`.** `ok` is `complete`. `api.health.duckdb` with `slow` is `complete` with detail `reported slow` and a next action, because the engine answered within the last minute past its latency budget. `api.health.corpus` with `rollup_pending` or `restart_backlog` returns `not_sampled` (`recovering`), meaning `trawld` is still completing restart recovery. `error`, `refusing`, and all other values are `failed`.
- **`api.health._invalid`.** Invalid check names are omitted from output. Because valid server check names never start with `_`, this ID never collides with a real check.
- **`api.identity`.** `detail` lists the key name (truncated to 32 characters), kind (`human` or `service`), and recognized Trawl permissions (such as `query` or `ingest`). Unrecognized permission strings are counted as `N unrecognized` and not printed. Unexpected kinds fail with `the answer is not a trawl whoami response`. HTTP `401` (rejected key) and HTTP `403` (no permissions) fail, and unexpected `2xx` statuses fail with `unexpected status`.
- **`web.transport`.** HTTP `429` returns `not_sampled` (`rate_limited`) and marks `web.origin` as `blocked`.
- **`web.origin`.** Sends `POST /api/auth/login` with `Origin: <web-url>` and an empty `api_key`. Only HTTP `400` with exact JSON body `{"error":{"code":"bad_request","message":"bad request"}}` is `complete`. HTTP `403` with exact JSON body `{"error":{"code":"forbidden","message":"cross-origin request rejected"}}` fails with `origin not in public_origins`. Extra JSON keys such as `details` do not match either exact body. HTTP `429` returns `not_sampled` (`rate_limited`). Any other response fails with `not a trawl-web login endpoint`.

`trawl doctor` sends your API key only to `GET /api/v1/whoami`, and only after `GET /api/v1/health` succeeds over verified TLS. Wrong hosts, untrusted certificates, `insecure` connections, and plaintext `http` URLs never receive the key.

Reports never reveal your API key or its prefix. In every server-supplied string (key name, health value, server version), any run of 8 or more characters from the key is replaced with `[redacted]`, and a health check name containing such a run is treated as invalid. Because redaction matches raw key characters, a malicious server that already possesses the key could encode it (for example, in base64) inside the key name. The 32-character cap on key names limits that exposure.

`web.*` checks do not depend on `api.*` checks and never send an API key. When `--web-url` is omitted, no `web.*` rows appear.

### Transport limits

`trawl doctor` applies these request timeouts, body caps, and protocol rules to every HTTP probe:

| Condition | Behavior |
|-----------|----------|
| Request timeout (10 s) | Returns `not_sampled` with reason `timed_out`. If response headers arrive before the timeout, `api.transport` and `api.tls` succeed and only the body-reading check returns `timed_out`. |
| Truncated response body | If the server closes the connection mid-body after headers arrive, `api.transport` and `api.tls` succeed and the body-reading check fails with `response body broken`. |
| HTTP `429` | Returns `not_sampled` with reason `rate_limited`. |
| HTTP redirect | Never followed. Fails with `redirect refused`. |
| Response size cap | Reads at most 64 KiB for health and `whoami` responses, and 4 KiB for `web.*` responses. Larger bodies fail with `response too large` regardless of HTTP status (even on HTTP `429`), without inspecting the partial body. |

### Outcomes and verdict

Every check produces one of four outcomes:

| Outcome | Meaning |
|---------|---------|
| `complete` | The check verified its assertion. |
| `failed` | The check observed evidence that the assertion failed. |
| `not_configured` | A required input (such as a key) was not provided. |
| `not_sampled` | The check could not run. `reason` is one of `blocked`, `rate_limited`, `recovering`, `request_limit_reached`, or `timed_out`. |

The verdict summarizes all check outcomes and determines the exit code:

| Verdict | When | Exit status |
|---------|------|-------------|
| `pass` | Every check is `complete` or `not_configured` | `0` |
| `fail` | At least one check is `failed` | `1` |
| `incomplete` | No check is `failed`, and at least one is `not_sampled` | `3` |

A refused command line exits `2`.

### Output

`table` prints the target, one line per check (ID, outcome, and any present reason, detail, source, blocking check, and next action), notes, and the verdict:

```text
target: https://trawl.example.com:5514 (CLI profile `prod` in ~/.config/trawl/config.toml)
connection.config           complete        trust: pinned CA from ca_cert in [profiles.prod]; key: token in [profiles.prod]; source: CLI profile `prod` in ~/.config/trawl/config.toml
api.transport               complete
api.tls                     complete        verified under the pinned CA
api.health                  complete        status: unavailable; server version 1.0.0
api.health.duckdb           failed          reported error; next: read the server's log for why duckdb reports error
api.health.ingest_capacity  complete        reported ok
api.identity                failed          key rejected; source: token in [profiles.prod]; next: check the key: it may be revoked, expired, or mistyped
verdict: fail (exit 1)
```

`json` prints one JSON object. Every key is present on every check object, with unobserved fields set to `null`:

| Key | Value |
|-----|-------|
| `version` | Schema version (`1`). |
| `vantage` | Execution vantage (`client`). |
| `target` | Object with `origin` (`scheme://host:port`, or `null` if `connection.config` failed) and `source`. |
| `verdict` | `pass`, `fail`, or `incomplete`. |
| `checks` | Ordered array of checks, each with `id`, `outcome`, `reason`, `detail`, `source`, `blocked_by`, and `next_action`. |
| `notes` | Report-level informational notes (such as CLI and server version mismatch, or `ingest_capacity` ok while the key lacks `ingest`). Notes never change outcomes. |

Neither format ever outputs a key, key prefix, raw response body, TLS library error text, or URL credentials.

### Side effects

`trawl doctor` sends only `GET /api/v1/health` and `GET /api/v1/whoami` to the API, plus `GET /healthz` and `POST /api/auth/login` to `--web-url`. None of these alter configuration, though three minor effects occur:

- `GET /api/v1/whoami` updates the API key's last-used timestamp.
- `GET /api/v1/whoami` counts toward the key's rate limit on `trawld`. `trawld` does not rate-limit `/api/v1/health` or `/healthz`, though an upstream reverse proxy might.
- Any HTTP `5xx` response triggered by a probe emits a standard `http_failure` event.

### Limits

`web.origin` proves that `trawl-web` accepts its browser origin, not that `trawl-web` can reach `trawld`. To check proxy-to-API connectivity from the web proxy host, run `trawl-web --doctor`. See [Check the web proxy with `trawl-web --doctor`](/reference/configuration/#check-the-web-proxy-with-trawl-web---doctor).

`trawl doctor` does not ingest a test event, so it does not verify end-to-end ingestion.

## Trial mode

```text
trawl trial <VERB>
```

`trawl trial` manages a disposable Trawl stack in Docker on loopback with sample data. It requires Linux with Docker Engine and Docker Compose v2.20 or later over a local `unix://` socket. See [Your first query](/getting-started/first-query/) for a walkthrough and trust boundaries. Trial commands run before reading `~/.config/trawl/config.toml`, so a broken client config never blocks them.

| Verb | Description |
|------|-------------|
| `up` | Create or resume the trial stack. Pulls missing images, initializes PostgreSQL and the Fleet schema, generates TLS certificates, mints operator and ingest keys, starts `trawld` and `trawl-web`, verifies one authenticated query, and loads sample data. Prints URLs and token file paths, never raw tokens. |
| `status` | Print the trial ID, URLs, image IDs and digests, certificate fingerprint, sample timestamp range, setup phases, and container states. Warns on stderr if `TRAWL_URL` or `TRAWL_TOKEN` is set, `TRAWL_INSECURE` is `true`, or `TRAWL_PROFILE` selects a profile other than `trial`. |
| `key` | Print the operator token followed by a single newline to stdout. |
| `stop` | Stop the trial containers while preserving databases, keys, samples, and state for a later `up`. |
| `down` | List all containers, volumes, and networks belonging to this trial ID, prompt `Delete all of it? [y/N]` on a TTY, and delete them along with the trial directory. |

### Up

```text
trawl trial up [--api-port PORT] [--web-port PORT] [--image REFERENCE] [--no-sample-data]
```

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| `--api-port` | `<PORT>` | `15514` | Loopback port for the HTTPS API. |
| `--web-port` | `<PORT>` | `18090` | Loopback port for the browser UI. |
| `--image` | `<REFERENCE>` | `ghcr.io/jakub/trawl:<CLI version>` | Override the Trawl container image. Default tag strips `+` build metadata (for example, CLI `1.1.0-rc.1+build.7` uses `ghcr.io/jakub/trawl:1.1.0-rc.1`). `up` and `status` print overrides. |
| `--no-sample-data` | *(flag)* | `false` | Skip loading sample events. |

`up` and `status` print the browser URL as `http://127.0.0.1:<web-port>`. Browsers try IPv6 `::1` first for `localhost`, where the trial does not listen and another local service could.

Every `up` restarts `trawl-web` with a fresh session key, invalidating any earlier browser sessions.

A new trial operator can [publish agent skills](/reference/web-ui/#agent-skills) when the selected image supports publishing. The CLI checks whether the image’s Fleet migration registered `skill_write` and records the exact operator role in `state.json` before creating keys. An older image or a trial created before skill publishing keeps the earlier permission set. Upgrading the CLI alone never adds `skill_write` to the trial. On every `up`, the CLI checks the operator and ingest keys against the exact permissions for that trial.

Ports and the image reference are fixed at creation time. When resuming a stopped trial, omitting a flag reuses the saved value, while passing a different value fails and directs you to `down`. Sample events load once and are never posted again on resume. A trial originally created with `--no-sample-data` loads samples on a later `up` without that flag, provided the sample services still have no events.

If `up` cannot verify a sample ingest or finds pre-existing events in the sample services, it stops without posting samples. Running `trawl trial up --no-sample-data` permanently declines samples for that trial (`status` reports them as declined). To start over with samples, run `trawl trial down --yes` followed by `trawl trial up`.

Before creating resources, `up` verifies Docker prerequisites and reports the exact missing piece: missing `docker` binary, missing Compose plugin or version below 2.20, unreachable daemon, or a `DOCKER_HOST` or Docker context not using `unix://`. Port conflicts report the port and flag to change it. Existing `trawl-trial` projects or `trawl-trial-claim` containers from a different trial ID fail without modifying anything.

### Down

```text
trawl trial down [--yes]
```

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| `--yes` | *(flag)* | `false` | Delete without prompting. Required when stdin is not a TTY. |

Without a TTY and without `--yes`, `down` exits `1` and deletes nothing. Before prompting, `down` waits up to one minute for any one-off helper containers left by an interrupted `trawl trial` command, lists them alongside the other resources, and deletes nothing until confirmed. It deletes only resources labeled with this trial ID and reads state written by any CLI version. If no trial exists, it prints a notice and exits `0`.

Teardown recovery behavior:

- **Teardown marker present, no `state.json`.** If the trial directory is already gone and Docker has no resources for that trial ID, `down` finishes the interrupted teardown, removes the marker without prompting, and exits `0`. If the trial directory still exists without `state.json`, `down` lists it as one line, prompts, and removes the entire directory. An unreadable marker exits non-zero without deleting the marker.
- **Trial directory present, no `state.json`, no marker.** `down` lists the directory and each top-level entry (even if empty) and prompts before deleting. Listed subdirectories are deleted recursively. If a new top-level entry appears while `down` waits for confirmation, `down` preserves that entry and the directory and exits non-zero.

### State and lock

The trial directory is `$XDG_STATE_HOME/trawl/trial` (or `~/.local/state/trawl/trial` if `XDG_STATE_HOME` is unset). It uses mode `0700` and stores `state.json`, `compose.json`, `ca.pem`, and `0600` token files (`operator.token` and `ingest.token`). Symlinks at the trial directory or its parent are rejected. When tearing down a trial, `down` lists the directory as one line and deletes everything inside it, including files added during the prompt.

`up`, `stop`, and `down` acquire an exclusive lock on `$XDG_STATE_HOME/trawl/trial.lock` outside the trial directory. Concurrent commands wait and print a waiting notice. `status`, `key`, and `-p trial` do not acquire the lock.

Before deleting resources, `down` creates `$XDG_STATE_HOME/trawl/trial.teardown` beside the trial directory and deletes it once cleanup completes. While `trial.teardown` exists, `up` fails without changing state and instructs you to run `trawl trial down` before creating a new trial. `status` prints the same instruction and exits `0`. `stop` ignores the marker. `up` also fails with the same remedy if an initialized trial is missing one of its Docker volumes.

### The reserved `-p trial` profile

`-p trial` (or `TRAWL_PROFILE=trial`) connects any `trawl` subcommand or the TUI to the running trial. It reads `https://127.0.0.1:<api-port>`, the operator token, and `ca.pem` from the trial directory without modifying `~/.config/trawl/config.toml`. It exits `1` without sending requests when:

- `TRAWL_URL` or `TRAWL_TOKEN` is set (even empty), or `--url`, `--token`, or `--token-file` is passed.
- The config file defines `[profiles.trial]`.
- `--insecure` or `TRAWL_INSECURE` is enabled (conflicts with pinned `ca_cert`).
- The trial directory is missing or setup is incomplete (the error suggests `trawl trial up`).
- The subcommand is `trawl driver`. Start the TUI with `trawl -p trial --driver` and invoke `trawl driver` without `-p trial`.

Every trial verb writes its error to stderr and exits `1` on refusal without creating or deleting resources.

## MCP mode

```text
trawl mcp --profile NAME [--token-file PATH]
```

`trawl mcp` serves the Model Context Protocol server over stdin and stdout for one configured profile. It rejects `--url`, `--token`, `--insecure`, and the environment variables `TRAWL_URL`, `TRAWL_TOKEN`, `TRAWL_PROFILE`, and `TRAWL_INSECURE`, exiting `2` on refusal. See the [MCP server reference](/reference/mcp/#command) for exact rules, exit codes, and tools, or [Query with AI agents](/use/agents/) for setup instructions.

## Driver mode

```text
trawl driver [--socket PATH] <SUBCOMMAND>
```

Driver subcommands control a TUI started with `--driver`. Each invocation opens one socket connection and closes it on completion.

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| `--socket` | `<PATH>` | `~/.config/trawl/driver.sock` | Path to the driver Unix socket. |

| Subcommand | Arguments | Description |
|------------|-----------|-------------|
| `status` | | Print TUI state as JSON. |
| `query <QUERY>` | `-f, --format`, `--timeout <MS>` (default `300000`) | Load the query in the editor, run it, and print results. |
| `set-query <QUERY>` | | Load the query in the editor without running it. |
| `capture` | `--width <N>` (default `120`), `--height <N>` (default `40`) | Render the current TUI screen as plain text. |
| `key <KEY>` | | Send one keystroke, such as `ctrl+enter`, `F5`, or `a`. |
| `keys <KEYS>...` | | Send multiple keystrokes in order. |
| `get-results` | `--tab <N>`, `-f, --format` | Export structured results from a tab (0-based, defaults to active tab). |
| `quit` | | Ask the TUI to exit cleanly. |

`parquet` is not supported in driver mode. Starting a TUI removes any existing file at `--driver`, so give automated sessions a dedicated socket path:

```bash
trawl driver --socket /tmp/session.sock capture --width 160 --height 50
```
