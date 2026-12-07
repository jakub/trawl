---
title: Saved queries and reports
description: Save a query, run it on a schedule, and inspect stored report runs.
---

A saved query stores a name and query text, while each scheduled run stores the output rows from one execution. Saving a query never freezes today's logs, and editing a saved query's text never alters earlier runs.

In the browser sidebar, saved queries are labeled **Nets** (`/jobs/nets`), and execution history appears under **Runs** (`/jobs/runs`). Managing saved queries and viewing run history requires the `saved_query` permission. Triggering **Run now** or reading a run's stored rows also requires `query`.

## Save a query

1. Build and run your query in **Search**.
2. Select **Save as Net** in the query bar. The dialog previews your editor text under **Query**.
3. Enter a descriptive **Name**, such as `Nginx errors by host`, and select **Save as Net**.
4. Open **Nets** in the sidebar and select the saved query to edit or schedule it.

**Save as Net** stores only the text inside the editor, not your **Filters** panel selections or **Date range**. Move any required filters into the query editor before saving, or [share a search link](/use/sharing-export/) if you want to capture the full browser view. Selecting **Open in search** opens the saved query with a fresh **Date range**. Actions such as **Rename** and **Delete** update the saved query for everyone on the server.

## Add a schedule

Open the saved query's **Query + Schedule** tab. A newly saved query shows `No schedule attached.`, so select **+ Add Schedule** first.

1. Set **Run every** to the execution interval.
2. Enter a maximum run count in **Keep schedule running for**, or leave it blank to run indefinitely.
3. Turn on **Schedule enabled** and select **Save schedule**.

The schedule interval controls how often the query runs, not how much history each run scans. For example, an hourly error summary written in query text looks like this:

```text
service=nginx _severity>=error last=1h | stats count() as errors by host
```

**Each run covers** controls how `trawld` bounds each run. Under **Query text**, `trawld` runs the saved text verbatim, so `last=1h` scans the trailing hour on each tick. The two windowed modes assign absolute bounds automatically and reject queries that already include a time clause. Remove `last=1h` from the query text before enabling a windowed mode, or `trawld` rejects the save and reports both conflicting bounds.

## Choose the reporting window

Select one of three modes in **Each run covers**:

- **Query text** leaves time bounds entirely to the query text. If the query contains no time clause, the schedule applies no time limit.
- **Since last run** scans contiguous windows with no gaps, starting each run right where the previous successful run ended.
- **Fixed span** scans the **Trailing span** duration measured backward from each execution time. A two-hour span on an hourly schedule overlaps between consecutive runs.

Both windowed modes accept a **Late-arrival lag**, which shifts the start and end bounds earlier by that duration so late-arriving events land before the window closes. Leave it blank for no lag. If the scheduler misses multiple boundaries while offline, it executes one bounded catch-up window instead of replaying an unbounded backlog.

Switching a windowed schedule back to **Query text** clears the window and lag settings. The form warns you before saving and displays the timestamp where coverage stops when available. Changing a schedule's window or interval can make the next run due immediately.

## Run a scheduled query now

To execute a scheduled query without waiting for its next boundary, select **Run now** on its row or in its drawer header. **Run now** is available on any saved query with a schedule, including a paused schedule, as long as your session has both `saved_query` and `query`. Saved queries without a schedule do not show **Run now**.

**Run now** triggers the schedule's next window early, and the confirmation toast displays the UTC window it covers:

- **Since last run** scans from where the last successful run stopped up to now minus any lag, subject to the same catch-up cap. On success, the next scheduled run resumes from that new end point.
- **Fixed span** scans the trailing span ending at now minus any lag, which can overlap prior runs.
- **Query text** executes the saved query text as written.

A successful manual run satisfies any scheduled boundary that is already due, preventing the scheduler from running an older window right after it. A failed manual run changes no cursor state, so a due scheduled run still fires. Manual runs count toward **Keep schedule running for**.

`trawld` rejects **Run now** and displays the reason in a toast when any of these conditions apply:

- A scheduled run for that query is already running.
- The **Keep schedule running for** count is exhausted.
- A **Since last run** schedule has no new time range to cover.
- Your API key already has a manual run in flight, or the installation has reached its concurrent manual-run limit.

A timed-out manual run keeps occupying its slot until execution finishes. Rejected manual runs do not count against your run limit or move the coverage cursor.

## Inspect a run

Open the saved query's **Runs** tab or navigate to **Runs** in the sidebar. Check the status, execution duration, and row count before acting on a report. A failed run and a successful run returning zero rows mean very different things.

Every run records the exact query text it executed. Runs under a windowed schedule also record the absolute bounds they covered, so you can verify exactly which events were eligible. Runs under **Query text** store the text verbatim, so a relative clause like `last=1h` stays relative if you copy and re-run it later. Runs triggered with **Run now** display a **Manual** badge. Select **Run now** only when you intentionally want to execute a new run on the server.

When your key has `query`, expanding a run displays its stored output at 20 rows per page, paging locally in the browser without sending extra requests. If a run stored more rows than the response returned, a line below the pager shows both counts so you know the preview is capped. Without `query`, run history still displays statuses and timings without showing result rows.

## Reuse a report in a query

Use the `from saved` stage to query a stored run's output inside another search. Remember that a stored run exposes its own output columns rather than the original raw event fields. See the [DSL reference](/reference/dsl/) for run selection syntax, the [reports API reference](/reference/api/reports/) for programmatic access, or [share and export](/use/sharing-export/) to download results outside Trawl.
