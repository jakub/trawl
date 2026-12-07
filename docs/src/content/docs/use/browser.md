---
title: Search in the browser
description: Run log searches, narrow results with filters, inspect events and charts, and share links in the Trawl web UI.
---

`trawl-web` serves the Trawl browser interface and forwards your requests to `trawld` using your API key. Your browser session inherits the exact permissions of that key and adds none of its own.

If you have not enabled browser access yet, see [configuration](/reference/configuration/#web) or [connect to a server](/start/connect/).

## Sign in and move around

Open your Trawl browser URL and sign in at `/login` with your API key. A direct sign-in opens **Search**. If your session expires while you are viewing a protected page, signing in again brings you back to that page with its query and filters intact.

Use the sidebar to switch between pages:

- **Search** runs snapshot queries and live streams.
- **History** lists your key's completed queries so you can filter or reopen them.
- **Schema** shows active services, field types, and catalog conflicts.
- **Investigations** tracks open and closed investigations from agents and teammates (visible when your key has `query` and `investigation_read`).
- **Nets** manages saved queries and their schedules. The browser sidebar uses **Nets** as its label for saved queries.
- **Runs** shows recent scheduled and manual report executions.
- **Health** displays server checks, ingestion metrics, storage totals, and active queries.

Press `Ctrl+K` (or `Command+K` on macOS), or select **Go to…** in the top bar, to jump to any page by name or route.

## Run a search

When you open **Search** for the first time, the results pane displays **Quick start** examples alongside common fields and severity bands. Select **Run** on any example to execute it right away, or write your own query in the editor.

1. Enter a query in the editor, such as `service=nginx _severity>=error`. Typing in the editor never runs a query on its own, and an **Edited** indicator appears whenever your draft differs from the results on screen.
2. Select **Format** to tidy up a valid query, then select **Haul** (or press `Ctrl+Enter` or `Command+Enter`) to run it.
3. Read the status strip below the editor for the returned row count, **Execution in** duration, and **Started** timestamp in UTC.

As you type, the browser checks syntax locally and highlights errors in the gutter (press `F8` to jump to the next error). Local draft warnings never block **Haul**. If `trawld` rejects a submitted query for a syntax or validation error, the results area replaces the table with the exact query sent to the server and points at the failing segment.

To learn the query stages and functions step by step, follow [Build a query](/use/query-tutorial/).

## Pick a date range

Open **Date range** next to the editor to set the time window for your search.

- Choose a quick preset (`5m`, `15m`, `1h`, `4h`, `24h`, or `7d`) for a rolling window ending now.
- Switch to **Absolute**, enter UTC timestamps for **From** and **To** (or leave **To** set to `now`), and select **Apply** for a fixed interval.

:::tip
Switch **Date range** to **Absolute** before copying a link for an incident review. A relative preset shifts forward every time someone opens the link, while an absolute interval keeps everyone looking at the same window.
:::

## Narrow results with the Filters panel

After a raw-event search runs, the **Filters** panel on the left counts field values across the current snapshot page (or live buffer). On screens 900px and wider, the panel opens automatically whenever there are field values to count. Select its header or the collapsed 32px strip on the left to toggle it open or closed.

- Select **Include** or **Exclude** on any field value to add a filter without editing your query text by hand.
- Active filters appear as chips above the results tabs. Select any chip to remove that filter, or select **Clear all** to reset them all.

Aggregate queries such as `stats` and `timechart` have no individual field values to count, though the panel still keeps your active filter count and **Clear all** available.

## Inspect events and charts

Snapshot results split across two tabs, **Events** and **Visualization**, with pagination (**← Prev** and **Next →**, 50 rows per page) below the table.

### Raw events and the histogram

For raw event searches, a 48-bin UTC histogram appears above the **Events** table. Unlike the **Filters** panel, the histogram counts every event matching your query across the whole time window, not just the 50 rows on the current page.

Select any row to expand its fields and raw text. From the expanded view you can copy the raw line (**Copy \_raw**), jump to surrounding log lines (**Show context**), search for matching patterns (**Find similar**), or select any field tag to add an include filter.

Open **View** in the results header to adjust how snapshot events render:

- **Inline** expands row details inside the table, while **Inspector** opens them in a side panel.
- **Compact** fits more columns on screen, while **Message first** leads with time, severity, and a wide message column.

### Aggregations and charts

Queries ending in `stats` or `timechart` fetch up to 20,000 rows in one request and page locally in the browser. On **Events**, a single-group, single-metric `stats` query displays a bar chart beside the table.

Open **Visualization** to inspect **Line**, **Column**, or **Bar** charts for `timechart` and `stats ... by` queries. The **Visualization** tab renders the complete result or explains why it cannot, so you never read a chart drawn from a partial page.

## Explore fields and past queries

When you are not sure which fields a service emits, open **Schema** in the sidebar. Select a service to inspect its active fields, types, and sample values, or select the **Search** or **Live tail** action on a service row to jump directly into its logs. If a snapshot search hits a degraded pin (a field with values that did not fit its pinned type), **Search** displays a notice above the table linking to that field's case file in **Schema**.

To pick up where you left off earlier, open **History** in the sidebar. Filter your key's completed queries by substring, reopen any past query in **Search**, or select **Save as Net** to keep it for your team.

## Next steps from Search

Once you have a useful query on screen, you can take it further right from the Search toolbar:

- **Watch events arrive live.** Open **Date range** and select **Live Tail** to stream matching logs over SSE, then select **Stop live** when you want to return to a bounded snapshot. See [Watch live events](/use/live-tail/).
- **Save and schedule the query.** Select **Save as Net** to store the editor text as a saved query (remember that **Save as Net** stores only the editor text, not your **Date range** or **Filters** panel). See [Saved queries and reports](/use/saved-reports/).
- **Share or download results.** Select **Copy search URL** to share your exact query, **Date range**, **Filters** panel, page, and mode, or select **Export** to download CSV, JSON, or Parquet. See [Share searches and export results](/use/sharing-export/).
- **Attach evidence to an investigation.** When your key has `investigation_write`, select **Send to investigation** beside **Export** to capture the snapshot directly into an open investigation. See [Work an investigation in the browser](/use/investigations/).

For full control details, URL limits, error notices, and every browser page, see the [Web UI reference](/reference/web-ui/).
