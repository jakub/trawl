---
title: Field catalog
description: Understand why every field keeps one canonical type across hot and cold storage and how Trawl records type conflicts.
---

Every field in Trawl keeps one canonical type across the entire installation so queries return consistent results across recent events and historical Parquet files. Without a shared schema authority, `duration > 100` could compare numbers in one file and strings in another. The field catalog in PostgreSQL pins one type per field name, and both compaction and hot-buffer queries enforce that pin.

When a new field appears, compaction pins its type on the first batch containing non-null values. An all-null batch defers the decision. Compaction evaluates non-null text values against a fixed four-step type ladder (`BIGINT`, `DOUBLE`, `TIMESTAMP`, `BOOLEAN`), selecting the first type that succeeds on at least 90 percent of values. If no type reaches 90 percent, the field pins as `VARCHAR`. `SEVERITY` is never inferred. It is either a declared field or explicitly chosen by an operator.

## Type ladder and guarded casts

Every type conversion starts from a column's canonical text form rather than DuckDB's per-batch JSON type inference. A bare `TRY_CAST` is too permissive for log data: casting `1.5` to `BIGINT` silently rounds to `2`, and casting `TRUE` to `BOOLEAN` accepts a form the stored value cannot reproduce. Guarded casts reject values that would lose precision or change their text form.

| Type | Inference order | Guarded cast rule |
| --- | --- | --- |
| `BIGINT` | 1 | Casts text to `BIGINT` only when its `DECIMAL(38,6)` value equals the integer result, rejecting decimals such as `1.5`. |
| `DOUBLE` | 2 | Parses text with `TRY_CAST(... AS DOUBLE)` into an IEEE 754 floating-point number. |
| `TIMESTAMP` | 3 | Parses text through `TIMESTAMPTZ` under `TimeZone='UTC'`, applying explicit offsets and treating zoneless values as UTC. |
| `BOOLEAN` | 4 | Casts text to `BOOLEAN` only when casting back to `VARCHAR` reproduces the exact input (`true` or `false`). |
| `VARCHAR` | Fallback | Keeps the canonical text form unchanged. |
| `SEVERITY` | Explicit only | Maps recognized ASCII severity tokens and dialect numbers (OpenTelemetry 1 through 24 or syslog 0 through 7) to a `BIGINT`. |

Inference scores candidate types with the exact same guarded-cast expressions that compaction writes, so inference and storage always agree.

## Write-time conformance

New pins commit to PostgreSQL and update the in-process pin cache before `trawld` publishes any Parquet file containing them. If the catalog write fails, compaction leaves the WAL files on disk and publishes nothing.

Any non-null value outside a column's guarded domain becomes `NULL` in the typed Parquet column and increments conflict counters. The original event payload stays in `_raw` (subject to the ingest size cap), allowing later recovery through repin. Every DuckDB connection that conforms data sets `TimeZone='UTC'` before running conformance SQL.

Compaction and daily rollup merge conformant Parquet files with `UNION ALL BY NAME` and never downgrade a conflicting column to `VARCHAR`. If an existing file violates its catalog pin, compaction preserves the inputs and reports an error because corrupted files or a mismatched database restore require operator intervention.

## Hot and cold agreement

Each hot-buffer snapshot attaches the current catalog pins for every key it contains, recomputed on every snapshot build so newly published pins take effect immediately without waiting for the next ingest generation.

The SQL emitter applies conformance expressions only to the hot branch, because cold Parquet files already store conformed columns on disk. Because both branches execute the same guarded-cast expressions, compacting a batch into Parquet never changes how a query evaluates it. Filter and comparison typing uses the full catalog snapshot rather than only the keys present in the hot snapshot. See [query execution](/architecture/query-execution/).

## Capacity and bookkeeping

The catalog supports up to 10,000 pinned fields. At capacity, compaction drops unpinned columns from Parquet output while keeping their original values inside `_raw`. A single compaction batch can claim at most half of the remaining free slots. Boot conformance is exempt because its columns already exist on disk.

Ingest never reclaims pins automatically. See [field catalog and repin](/operate/catalog/) to monitor pin capacity alerts and reclaim unused pins.

Catalog observation bookkeeping (recording which services and environments observed each field) runs after Parquet publication inside a two-second retry budget per batch. Exhausting that budget logs `catalog_bookkeeping_timeout` and increments `trawl_catalog_bookkeeping_timeouts_total`. Missed observations can leave schema listings temporarily stale, but never roll back or invalidate a durable Parquet write.

## Conflict evidence and degraded pins

`trawld` records conformance failures in PostgreSQL to help operators spot bad pins or broken senders:

- **`field_conflicts`** retains the newest 100 conflict episodes per field, each storing up to five sanitized sample values that failed the guarded cast.
- **Per-field aggregates** retain lifetime episode counts, first and last conflict timestamps, and total nulled rows even after individual episodes roll off.

The catalog analyzer marks a field as a **degraded pin** when conflicts span at least 24 hours and reach either 100 nulled rows or three separate episodes. This status is advisory and never starts a repin automatically.

Query responses include `degraded_fields` for any degraded pin the query referenced, even if a later stage projected the field away. Live SSE streams do not emit degraded-pin notices. Fixing an upstream sender stops new conflicts without recovering previously nulled values. Acknowledging a degraded pin records an episode high-water mark and hides the warning badge until a newer conflict episode exceeds it.

## Repin

Repin changes one field's pinned type across the entire corpus through a shadow rewrite and can recover previously nulled values from `_raw`. See [repin cutover](/architecture/recovery/#repin-cutover) for the crash-safe replacement protocol and [field catalog and repin](/operate/catalog/) for operational steps.
