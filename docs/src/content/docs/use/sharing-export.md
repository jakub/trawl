---
title: Share searches and export results
description: Choose between a search link, a saved query, and a downloaded file when sharing log findings.
---

When you need to pass findings to a teammate, choose the format that matches what they need:

- Share a **search link** when they need your exact interactive browser view, including filters and time range.
- Create a **saved query** when your team wants to reuse or schedule the query text inside Trawl.
- Download an **export file** when someone needs the concrete rows outside Trawl, or when results must outlive corpus retention.

## Share a browser search

Run your search in **Search**, then select **Copy search URL**. A confirmation message reads `Search URL copied to clipboard.` The link encodes your query, **Date range**, **Filters** panel state, page number, and mode, but never includes your API key. Recipients must sign in with their own key and permissions on the same server.

Switch **Date range** to **Absolute** before copying a link for an incident review. A relative range such as `1h` resolves relative to when the recipient opens the link. Even with an absolute interval, retention expiration, late-arriving events, or a catalog repin can change what a later run returns.

In the search URL, `q` stores the query text, `r` stores a quick range label or two UTC instants joined by `..` (with `now` allowed on the right), and `f` stores the opaque **Filters** panel payload. Copy `f` verbatim rather than editing it by hand. See the [search-link reference](/reference/web-ui/#sharing-search-links) for payload size and parameter limits.

If you open a link with a malformed parameter, the browser blocks execution instead of running an unintended broader query. Use the offered recovery action, such as **Drop filters** or **Start over**, and save the original URL for whoever sent it.

## Open a captured result in Search

Two workflows generate Search links automatically from captured results: the search URL appended to an AI agent's answer from the [MCP server](/use/agents/), and the **Open in Search** button inside an investigation's [evidence viewer](/reference/web-ui/#evidence-and-the-viewer). Both use the same URL format as **Copy search URL**.

Because the server resolved the capture's time bounds when it ran, these links stay anchored regardless of when you open them. The `q` parameter contains the executed query with exact microsecond `earliest=` and `latest=` clauses, while `r` widens those bounds to whole seconds so the **Date range** picker can display them without widening what `q` matches. These links omit `f` and `mode` and open on the first page.

Opening the link re-runs the query against the current corpus, so retention, late events, or catalog changes can still alter its rows. Use the investigation evidence viewer when you want to inspect the exact rows the capture stored.

## Export from the browser

1. Run a bounded search in **Search**.
2. Select **Export** and review the query shown in the dialog.
3. Pick **CSV**, **JSON**, or **Parquet** to start the download.

Export runs your query again as a bounded snapshot using your active filters and snapshot **Date range**, even if you trigger it while in live tail mode. Any explicit time clause in the query text still overrides a quick preset. Because export runs a fresh snapshot, the downloaded rows can differ from what was on screen if new events arrived in between.

Set an absolute **Date range** and add a `head` limit whenever the output size must stay bounded. The server's export row limit can differ from the interactive query limit, and an interrupted or failed download never represents a complete dataset.

## Export from the CLI

Specify the server profile explicitly when exporting from a script or terminal. These commands assume a `lab` profile and an `nginx` service:

```bash
trawl --profile lab query 'service=nginx last=1h | head 1000' \
  --format json --output nginx.ndjson
trawl --profile lab query 'service=nginx last=1h | head 1000' \
  --format csv --output nginx.csv
trawl --profile lab query 'service=nginx last=1h | head 1000' \
  --format parquet --output nginx.parquet
```

Running these writes the three files and leaves stdout empty. Parquet output always requires `--output`. JSON writes one object per line (NDJSON), which streams cleanly into tools like `jq`.

CSV export prefixes any string value beginning with `=`, `+`, `-`, `@`, a tab, or `|` with an apostrophe so spreadsheets do not execute cells as formulas. Choose JSON or Parquet whenever you need exact, unaltered text values.

## Preserve context and handle sensitive data

Record the query text, absolute UTC interval, target server, and execution time alongside any incident export. The CLI prints degraded-pin warnings only in table output, and downloaded JSON, CSV, and Parquet files contain no warning metadata. Check the table view or inspect `degraded_fields` in the [query API response](/reference/api/query-ingest/) before relying on exported aggregations.

:::caution
Exported files can contain raw log payloads, user identifiers, and secrets, and Trawl's access controls no longer protect them once downloaded. Narrow your query to the specific rows and columns your recipient needs before exporting.
:::

Use [Query local Parquet](/start/local-parquet/) to inspect a downloaded Parquet file offline without a Trawl server, or [Saved queries and reports](/use/saved-reports/) to keep recurring results stored inside Trawl.
