---
title: Query local Parquet
description: Run Trawl pipeline queries directly against Parquet files on disk using the CLI with no server.
---

`trawl query --data` executes the Trawl pipeline query language directly against local Parquet files through embedded DuckDB. It requires no running `trawld` server, API key, PostgreSQL database, or hot buffer. Use it to inspect an exported incident dataset, debug a log dump on your laptop, or query cold data offline.

## Inspect the first rows

Pass a file path or glob to `--data`, quoted so `trawl` expands the glob itself rather than your shell:

```bash
trawl query --data '/path/to/logs/*.parquet' '* | head 5'
```

`trawl` prints up to five rows and a footer showing the row count, such as `5 row(s)`. Inspecting a sample first reveals the exact column names you can filter on. Parquet files written by other tools include `_time` or `_severity` only if their producer added those columns.

## Aggregate across directories

If your files contain a `service` column, count rows per service and sort the highest counts first:

```bash
trawl query --data '/path/to/logs/*.parquet' \
  '* | stats count() by service | sort -count'
```

The output displays one row per service in descending order of count. Use a `**` glob to scan nested directories recursively:

```bash
trawl query --data '/path/to/exports/**/*.parquet' \
  '* | head 20' --format json
```

Local queries do not enforce a server row limit. Before scanning a large directory, narrow the glob pattern, add `head`, or aggregate with `stats`.

## Query an exported Trawl dataset

A Parquet file exported from Trawl, such as the one created in [Query the export without a server](/getting-started/first-query/#query-the-export-without-a-server), stores its event timestamp in `_time`. For historical exports, specify an absolute time range instead of a relative window like `last=1h`:

```text
earliest="2026-09-01T00:00:00Z" latest="2026-09-02T00:00:00Z" | stats count() by service
```

`earliest` is inclusive and `latest` is exclusive. Because local mode runs without a server field catalog, named severity comparisons such as `_severity>=error` may not behave identically to a server query. Compare the numeric OpenTelemetry severity value directly instead, such as `_severity>=17` for ERROR and above.

## Write results to JSON or CSV

Save filtered rows or aggregations to disk with `--format` and `--output`:

```bash
trawl query --data '/path/to/logs/*.parquet' \
  '* | head 100' --format json --output selected.ndjson
trawl query --data '/path/to/logs/*.parquet' \
  '* | stats count() by service' --format csv --output services.csv
```

Both commands exit silently on success and write the result file. `--format json` writes newline-delimited JSON (one object per line) with no HTTP response wrapper. See [Share and export](/use/sharing-export/) for a comparison of export formats.

## Differences from server queries

Local Parquet mode reads only the files you pass to `--data`. It does not include the server's hot buffer, field catalog, saved queries, scheduled reports, permissions, or `from saved` pipelines.

If multiple Parquet files store conflicting column types for the same field, DuckDB may fail to combine them. `trawl` never modifies input files, so keep clean backups of damaged datasets before experimenting. To query live hot-buffer events, rely on catalog type resolution, or run live tail, [connect to a Trawl server](/start/connect/). For complete CLI options, see the [CLI reference](/reference/cli/).
