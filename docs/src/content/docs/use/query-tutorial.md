---
title: Build a query
description: Filter events, pick columns, sort rows, and summarize counts with the query language.
---

In this tutorial, you will take a single service filter and build it step by step into a filtered table, a sorted latency report, an aggregate summary, and a time-series chart.

Every Trawl query starts with a search expression that selects events, followed by zero or more pipe stages that reshape or summarize them. You can run each example below in browser **Search** or pass it, single-quoted, to `trawl -p trial query`.

The examples use the three `service=tutorial` events that `trawl trial up` loads with its sample dataset ([Quick start](/getting-started/first-query/)). Those events keep the timestamp from when your first `trawl trial up` loaded the samples, and a later `up` does not move them, so the examples include no time bound. `trawl query` adds none on its own, and the results below match while the samples are retained (90 days by default).

:::note[Picking the right date range in the browser]
In the browser, select `7d` in **Date range**, because the default 15-minute preset stops covering the sample events shortly after you run `up`. Because `7d` ends at the current time, it covers the events for about seven days.

After seven days, open **Date range** and select **Absolute**. In the `Samples` section that `trawl trial status` prints, copy the timestamp after `from` into **From**, not the `created` timestamp above it. That section looks like this, where the value to copy is `2026-09-24T12:01:36.453Z`:

```text
Samples
  2000 events from 2026-09-24T12:01:36.453Z to 2026-09-25T12:00:00.000Z
```

**From** accepts the timestamp with its milliseconds and drops them, which moves the start a fraction of a second earlier. Leave **To** at `now`, and select **Apply**.
:::

When you adapt these patterns to your own logs, swap `service=tutorial` for one of your services and inspect a small sample first.

## Find your events

Start with a single field equality filter:

```text
service=tutorial
```

This returns three rows where `service` equals `tutorial`. When querying live production logs, add a time bound such as `last=1h` so `trawld` scans only the last hour, and widen the window only when you need more history. In the browser, **Date range** and the **Filters** panel combine with your editor text automatically, and a [shared link](/use/sharing-export/) preserves all three.

## Pick the columns to show

Pipe the search into `table` to display only the fields you want to compare:

```text
service=tutorial | table _time, level, _severity, message, duration
```

The result shows those same three rows with five columns. `_time` is the event timestamp and `_severity` is the normalized severity Trawl derived during ingest, while `level` and `duration` come directly from the sender. The sample durations (`12`, `1500`, and `700`) have no built-in unit, so check what unit a real log source emits before setting alert thresholds.

Open **Schema** in the browser (or run `trawl schema fields`) to discover available fields for a service. If a field name contains spaces or punctuation, wrap it in backticks, such as `` `http.status` ``, instead of renaming it at ingest.

## Select errors

Combine a severity comparison with your service filter before the first pipe:

```text
service=tutorial _severity>=error | table message, duration
```

Only one row comes back: the `connection refused` error. Comparing `_severity` matches across Trawl's normalized severity bands, whereas `level=error` matches only the sender's raw `level` string, which varies across logging libraries.

## Search raw text

Put a phrase in double quotes to search across the raw event text:

```text
service=tutorial "connection refused"
```

You get the same error row. A quoted search term scans the full raw event text, including field names, so filter on a specific field whenever you know which column contains the value. See [text search](/reference/dsl/#text-search) for wildcards and regular expressions.

## Filter and sort rows

Use `where` to filter on numeric expressions and `sort` to order the surviving rows:

```text
service=tutorial | where duration > 500 | sort -duration | table message, duration
```

The table lists the `1500` row first, followed by the `700` row. `where` keeps only rows where its expression evaluates to true, and a leading minus sign on `sort` orders descending. Add `| head 10` after `sort` when you want only the ten highest values.

:::tip
A missing field is not an empty string. Expressions on a missing field evaluate to unknown, and `where` drops unknown rows. Read [missing fields and nulls](/reference/dsl/#missing-fields-and-nulls) if a negated filter returns fewer rows than you expected.
:::

## Count and summarize

Replace raw events with grouped summary rows using `stats`:

```text
service=tutorial | stats count() by service
```

This collapses the three events into a single row with `tutorial` and `3`. Because `stats` builds summary rows, any field you do not group by or aggregate disappears from the output.

Name calculated columns with `as` so you can read or filter them cleanly in later stages:

```text
service=tutorial | stats avg(duration) as mean_duration, count() as events by service
```

You should see `mean_duration` near `737.33` and `events` equal to `3`. Once a column has an output name, you can filter the summarized table with another `where` stage:

```text
service=tutorial | stats count() as events by service | where events >= 3
```

The same summary row passes through because its `events` count meets the threshold.

## Chart counts over time

Bucket events into fixed intervals with `timechart`:

```text
service=tutorial | timechart span=5m count()
```

Open the **Visualization** tab in the browser to see a line with a single point at count `3`, since all three tutorial events land inside one five-minute bucket.

From here, you can stream incoming events with [live tail](/use/live-tail/), save a query to run on a schedule with [saved queries and reports](/use/saved-reports/), or look up every stage, function, and streaming rule in the [DSL reference](/reference/dsl/).
