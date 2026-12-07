---
title: Field catalog and repin
description: Inspect pinned fields, acknowledge or repin degraded pins, recover lost repin responses, and reclaim unused pin slots.
---

A **field pin** locks a dynamic field name to one Parquet column type across the corpus, and any incoming value that does not match that type is nulled in the typed column while its original value stays in `_raw`. A **degraded pin** means `trawld` has recorded sustained type conflicts for that field (spanning at least 24 hours with either 100 shelved rows or 3 conflict episodes), indicating that either a sender is emitting bad data or the field was pinned to the wrong type.

The commands below target the server in `TRAWL_PROFILE`. Inspecting fields requires `schema_read`, while acknowledging, repinning, and reclaiming pins require `schema_write`. A key with `schema_write` alone can read only the repin jobs it created, and reading other jobs also requires `schema_read`. Repin and pin reclamation must run against an ingest-enabled node (query-only nodes return HTTP 503). See [Schema mode](/reference/cli/#schema-mode) for flags and the [schema API reference](/reference/api/schema/) for status codes and response fields.

## Inspect a field

1. List pinned fields observed in a time window:

   ```bash
   trawl -p "$TRAWL_PROFILE" schema fields --last 7d
   ```

   The output includes a `degraded` column, and stderr prints `<pinned>/<capacity> pins used, <n> degraded (see: trawl schema field <name>)`.

2. Inspect one field's pinned type, services, and conflict evidence:

   ```bash
   trawl -p "$TRAWL_PROFILE" schema field duration
   ```

   The service list returns 100 rows per page (up to 1000). When more rows remain, stderr prints a cursor to pass with `--after`:

   ```bash
   trawl -p "$TRAWL_PROFILE" schema field duration --limit 500 --after '<cursor>'
   ```

3. List conflict rows for the field:

   ```bash
   trawl -p "$TRAWL_PROFILE" schema conflicts --field duration --last 7d
   ```

   Each row identifies the sending service and counts `rows_nulled` in that window. Every shelved value stays preserved in `_raw`.

If a sender is emitting malformed values, fix the sender. If the field itself was pinned to the wrong type, repin the field. See [Events and repairs](/reference/events/) for conformance rules.

## Read a degraded pin

When a field crosses the degraded threshold (at least 24 hours of conflict evidence and either 100 shelved rows or 3 conflict episodes), `trawl schema field <name>` prints field details including a suggested dry-run command:

```text
degraded pin:
  since:          2026-08-01T10:00:00.000000Z
  senders:        2
  episodes:       41
  rows shelved:   1290 (lifetime)
  sample values:
    - n/a
    - pending
  suggested:      VARCHAR
  trawl schema repin duration --to varchar --dry-run
```

`rows shelved` is a lifetime total, whereas `rows_nulled` in `schema conflicts` counts only the requested window. The suggested command runs in `--dry-run` mode and rewrites nothing.

Fixing a sender stops new conflicts but does not erase past conflict evidence. To recover shelved values from `_raw` under the existing type and clear the degraded badge, run a same-type repin with `--to <current type> --force` as shown in [Preview the repin](#preview-the-repin).

## Acknowledge a degraded pin

To keep the current pinned type and silence the degraded badge for existing evidence:

```bash
trawl -p "$TRAWL_PROFILE" schema ack duration --note "sender ships a fix on Friday"
```

The command prints one row (`field`, `acked_at`, `acked_by`, `evidence_through`, and `note`) followed by:

```text
acknowledged through 41 conflict episode(s); the next episode raises the badge again
```

`--note` is optional and accepts up to 1024 bytes. `trawld` returns 404 if the field is not pinned and 409 if the field is below the degraded threshold. Running a repin clears any existing acknowledgement.

To withdraw an acknowledgement (do not combine `--clear` with `--note`):

```bash
trawl -p "$TRAWL_PROFILE" schema ack duration --clear
```

```text
acknowledgement cleared: duration (the badge returns if the evidence still indicts the pin)
```

## Repin a field

A repin rewrites the stored corpus for one field to a new type and recovers shelved values from `_raw`. While a repin runs, retention pauses and rewritten Parquet files temporarily occupy double disk space until cleanup completes. Envelope fields such as `_severity` cannot be repinned.

### Preview the repin

1. Run a dry run first. Passing `--yes` executes the rewrite immediately without previewing, so `--dry-run` is your only way to inspect impact beforehand:

   ```bash
   trawl -p "$TRAWL_PROFILE" schema repin duration --to varchar --dry-run
   ```

   This prints `repin duration: dry run`, the job row, and field details. If the scan takes longer than `[server] timeout_secs`, `trawld` returns early with the job ID and the CLI polls until the report finishes. Review `rows_carrying`, `projected_nulls`, `ambiguous_numerals`, up to five `unmapped_samples`, and `requires_force`. When `requires_force` is `true`, executing without `--force` is rejected.

2. To preview a same-type pass that only recovers shelved values from `_raw`, specify the current type:

   ```bash
   trawl -p "$TRAWL_PROFILE" schema repin duration --to bigint --force --dry-run
   ```

### Repin to severity

Repinning with `--to severity` maps a sender's custom level field onto the `_severity` ladder so range comparisons such as `level>=warn` work. Preview with the sender's dialect:

```bash
trawl -p "$TRAWL_PROFILE" schema repin level --to severity --dry-run
trawl -p "$TRAWL_PROFILE" schema repin level --to severity --dialect syslog --dry-run
```

`--dialect` accepts `otel` (numerals 1 to 24 counting up) or `syslog` (numerals 0 to 7 counting down) and is valid only with `--to severity`. Because numerals 1 to 7 overlap both scales, a corpus containing those numerals is rejected unless you pass `--dialect syslog` or `--force`.

`--dialect` applies only while rewriting stored history. After cutover, `level` is a severity field and new incoming events parse under the OTel scale. For example, with `--dialect syslog`, a stored raw `3` becomes `17`, whereas a raw `3` arriving after cutover becomes `3`. If a sender continues emitting syslog numerals, configure `[ingest] severity_from` with the syslog dialect and query `_severity` or `sev(level, "syslog")` instead. See [Map a raw syslog severity sent over HTTP](/operate/ingestion/#map-a-raw-syslog-severity-sent-over-http).

### Run the repin

1. Start the rewrite with `--yes`. Without `--yes`, the CLI prompts interactively on a terminal and exits without changes in non-interactive shells:

   ```bash
   trawl -p "$TRAWL_PROFILE" schema repin duration --to varchar --yes
   ```

   `trawld` returns HTTP 202 and prints the job row.

2. If the dry run reported `requires_force: true`, pass `--force`:

   ```bash
   trawl -p "$TRAWL_PROFILE" schema repin duration --to bigint --yes --force
   ```

   Unless you pass explicit `--max-nulled-rows` and `--max-ambiguous-rows` ceilings, the CLI runs a forced dry run first and prints `accepted ceilings: ...` with the limits it binds to the job (each scanned count plus 10 percent, with at least 10 rows of headroom). Pass both flags to supply your own ceilings and skip the automatic preview.

3. Check the verdict line. `refused: needs --force` means the rewrite would drop or null values without `--force`. `refused: over its ceilings` means actual nulled or ambiguous rows exceeded your accepted limits. Inspect the updated counts before raising a ceiling.

`trawld` returns 409 for an immediate rejection and 200 for a dry run. If scanning exceeds `[server] timeout_secs`, `trawld` returns 202 and reports any later rejection via `--wait` or `schema repin-status`. If `trawld` cannot claim the job lock within `timeout_secs`, it returns 503 without starting a job and you can retry.

### Watch the repin

Add `--wait` to block until the job finishes:

```bash
trawl -p "$TRAWL_PROFILE" schema repin duration --to varchar --yes --wait
```

To check progress later, run `trawl -p "$TRAWL_PROFILE" schema repin-status`, which returns the active job, the most recent finished job, or `no repin job has ever run`.

`--wait` tracks its own job ID (so a newer job cannot mask it) and exits `0` only for a completed rewrite or dry run. `cancelled`, `refused_needs_force`, `failed`, and `blocked` exit non-zero with the server's error message. Every repin subcommand supports `-f table`, `-f json`, and `-f csv`. After a rewrite succeeds, verify the field with `schema field <name>` and a bounded query.

### Cancel the repin

```bash
trawl -p "$TRAWL_PROFILE" schema repin-cancel
```

`repin-cancel` runs without prompting and reports the outcome via its exit code:

| Exit | HTTP | Output and effect |
| --- | --- | --- |
| `0` | 202 | `repin cancel: cancel accepted for the running repin job. ...` Stops at the next file boundary of the scan or build loop and ends `cancelled`. Snapshot walks and preflight checks are not checkpointed. |
| Non-zero | 409 | `the repin has passed its point of no return`. The cutover is already underway and completes normally. |
| Non-zero | 404 | `no repin job is running on this node`. |

If `trawld` stops before reaching a checkpoint, boot recovery marks the job `failed` with `cancel_requested_at` and `cancelled_by` populated. Never restart `trawld` to cancel a repin. Boot recovery discards shadow files before cutover and completes the swap after cutover.

## Recover a lost response

If a repin submission times out on the client before returning a job ID:

1. Do not resubmit immediately.
2. Run `trawl -p "$TRAWL_PROFILE" schema repin-status`.
3. Match the returned row by `field`, `to`, `dialect`, and `status` (without a job ID, `repin-status` shows only the running or newest job, so a subsequent job can hide yours).
4. If no row matches, inspect the `trawld` log and the app-state store. Treat an ambiguous state as unknown, including if `--wait` loses track of its job.

## Reclaim unused pins

`schema gc-pins` removes catalog entries for fields that no longer appear in active ingest or stored Parquet files, freeing pin slots. Watch `trawl_catalog_pinned_fields` against `trawl_catalog_pin_capacity` on `/metrics`.

1. Preview candidates with `--dry-run`:

   ```bash
   trawl -p "$TRAWL_PROFILE" schema gc-pins --dry-run
   trawl -p "$TRAWL_PROFILE" schema gc-pins --dry-run --older-than 90d
   ```

   The output prints a summary followed by candidate rows:

   ```text
   pin gc (dry run) at 2026-09-11T03:12:00Z
   requested window: 30d (2592000s)
   retention floor:  90d (7776000s), raised the window: a pin cannot be called dead over a span shorter than the corpus trawl still keeps
   effective window: 90d (7776000s)
   examined 3 pin(s) past the window, read 412 parquet footer(s)
   ```

   `--older-than` accepts `s`, `m`, `h`, `d`, or `w` and defaults to `30d`. `trawld` raises the effective window to match your retention window whenever retention is longer. A field qualifies only when it has no observations within the effective window and no Parquet file declares that column.

2. Run the reclamation (there is no `--yes` flag):

   ```bash
   trawl -p "$TRAWL_PROFILE" schema gc-pins
   ```

   The final line reports `<n> pin(s) reclaimed`. If a reclaimed field arrives again later, `trawld` pins it fresh on the next write. With `-f json` or `-f csv`, summary lines write to stderr while stdout outputs only the candidate rows.

If `trawld` rejects the run, it deletes nothing and exits non-zero:

| Error prefix | Cause |
| --- | --- |
| `a repin owns the data root` | A repin marker is present on disk. |
| `repin job <id> is running` | A repin job is currently active. |
| `a pin gc run is already in progress` | Another pin reclamation run is active. |
| `pin gc cannot read <n> path(s) under the data root` | Unreadable paths under the data root. Repair or move them aside, then retry. |
| `pin gc cannot tell whether a repin owns the data root` | The repin marker could not be read. |
