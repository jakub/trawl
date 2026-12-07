---
title: Watch live events
description: Stream events as they arrive in the browser or the TUI, then return to a bounded query.
---

Live tail streams events over a server-sent events (SSE) connection as `trawld` accepts them. Use it while reproducing an issue or verifying that a new log sender is delivering events. Your API key needs the `stream` permission. A silent stream means no matching event has arrived since you opened it, not that storage is empty.

## Start live tail in the browser

1. Open **Search** and enter a focused filter such as `service=nginx`.
2. Open **Date range** and select **Live Tail**.
3. Trigger a known event, such as a single request to the service.
4. Watch **Events**. The matching row should appear within seconds with **Live** shown in the status bar.

A live stream does not apply the **Date range** window. The **Date range** control only remembers which preset or interval **Stop live** will return to. However, an explicit time clause such as `last=1h` in the query editor still applies.

Once you confirm events are flowing, narrow the stream with additional filters:

```text
service=nginx _severity>=error
```

To watch a live counter instead of raw rows, use a streamable aggregation and switch to the **Visualization** tab:

```text
service=nginx | timechart span=1m count()
```

## Start live tail in the TUI

Launch `trawl` with your profile, type your filter in the query editor, and press `F9` to start streaming. Press `F9` again to return to snapshot mode. One-shot commands run with `trawl query` always execute a bounded query and never stream.

## Keep the query streamable

Live streaming supports a subset of Trawl's batch pipe stages. Any stage that requires a final global sort or the complete dataset before emitting rows cannot run in a stream. If Trawl reports an unsupported stage, remove that stage or switch back to a bounded snapshot query. Reconnecting with the same query produces the same error.

Field filters and `table` are safe starting points for live streams. Check the [DSL reference](/reference/dsl/) to see which stages support streaming.

## Recognize gaps and lag

Both clients cap their in-memory stream buffer. The TUI keeps `tail.max_events` rows (1000 by default) and evicts the oldest rows first. If a client reads more slowly than `trawld` emits matching events, it falls behind the server's event bus and displays **Lagged** with a dropped count in the status bar.

Treat any lag warning or dropped stream as a gap in your view, even after events start flowing again:

- In the browser, the status bar switches to **Search failed** on stream errors.
- In the TUI, a stream that fails to start displays **Error** in the results pane, while errors after startup go to the log.
- Live tail never displays a degraded-pin warning. Open **Schema** and run a bounded snapshot query whenever you investigate field conflicts or missing values.

The browser status bar tracks stream progress separately from the rows currently visible:

- **Received** counts events accepted into the browser buffer since the stream opened (not raw server messages). Once the buffer starts evicting old rows, **Received** grows larger than the row count shown on the **Events** tab.
- **Updates** replaces **Received** on streaming aggregations and counts received snapshots.
- Both counters reset when you retry the stream or change the query, and both persist across automatic reconnects.

## Return to a bounded query

Select **Stop live** above the results tabs to close the stream and run the same query once as a snapshot, keeping your active filters and **Date range** intact. Explicit time clauses in the query text still override quick presets, just like any snapshot search. Select your browser's Back button if you want to jump back into the live stream.

To exit live mode onto a different time window, open **Date range**, pick a preset such as **Last 15m** or set an **Absolute** interval with **From** and **To**, and select **Apply**. Any **Date range** selection exits live mode, even if you re-select the range that was already highlighted. Use absolute UTC timestamps whenever you compare findings with a teammate.

Selecting **Haul** or changing filters keeps your current mode. In live mode, **Haul** restarts the stream with your edited query (or does nothing if the query has not changed).

:::note
A bounded snapshot reads both the hot buffer and stored Parquet files for your chosen interval, subject to retention and query limits. Never rely on a live buffer as complete evidence during an incident. Run a bounded query and [export the result](/use/sharing-export/) to preserve the rows.
:::
