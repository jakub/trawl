---
title: Web UI reference
description: Reference for the Trawl browser UI pages, controls, URL parameters, states, and permission requirements.
---

`trawl-web` serves the Trawl web UI and proxies browser sessions to the `trawld` HTTP API. Every action runs under your API key's permissions, and browser sessions grant no extra permissions of their own. By default, `trawl-web` listens on `127.0.0.1:8090` on the server host.

See [search in the browser](/use/browser/) for a walkthrough, [web configuration](/reference/configuration/#web) to configure access, and [build a query](/use/query-tutorial/) for the query language.

## Navigation and sign-in

The sidebar groups application pages into three sections plus a bottom documentation link. The browser UI labels saved queries **Nets**.

| Group | Page | Route | Purpose |
|-------|------|-------|---------|
| *(top)* | **Search** | `/search` | Run snapshot queries or stream live events |
| *(top)* | **History** | `/search/history` | Reopen earlier queries |
| *(top)* | **Schema** | `/search/schema` | Browse services, fields, and type conflicts |
| *(top)* | **Investigations** | `/investigations` | View and update shared investigation boards |
| Scheduled work | **Nets** | `/jobs/nets` | Manage saved queries and their schedules |
| Scheduled work | **Runs** | `/jobs/runs` | Inspect scheduled and manual run outcomes |
| Operations | **Health** | `/settings/health` | View server health, capacity, ingestion, storage, and queries |
| Operations | **Agent skills** | `/settings/agent-skills` | Publish guidance for bundled skills and manage custom procedures |
| Utility | **Help** | [Documentation](https://trawl.sh/) | Open the documentation site in a new tab |

**Investigations** appears only for API keys with both `query` and `investigation_read`. **Agent skills** appears only for keys with `skill_write`.

### Command bar and palette

The command bar displays the current page, **Go to...**, and the account menu. **Collapse sidebar** reduces the sidebar to icons, **Expand sidebar** restores labels, and **Open navigation** opens the sidebar overlay on narrow viewports.

Press **Go to...**, `Ctrl+K`, or `Command+K` (macOS) to open the command palette, which filters pages by both label and route.

### Sign-in and return URLs

`/login` accepts an API key and displays `Invalid API key` when rejected. If an expired session is detected during startup or Jobs polling, the browser redirects to `/login` with an encoded `return_to` parameter. After sign-in, the browser returns to that page with its query string and fragment preserved, replacing history entries so the Back button does not loop back to `/login`.

- Signing in without a `return_to` destination (or after signing out) opens `/search`.
- Only URL state survives a sign-in redirect. Unsaved editor changes and interrupted actions are lost, and relative time ranges stay relative.
- Return URLs are capped at 64 KiB (and the outer sign-in query at `3 * 64 KiB + 64` bytes). Because encoding expands URLs, reverse proxies may still reject long URLs. Sign-in URLs can appear in proxy logs or copied links, though they never include the API key.

## Search

`/search` provides the query editor, live streaming, visual charts, filtering, export, and investigation capture controls.

| Control | Effect |
|---------|--------|
| Editor | Stores the draft query without executing on keystrokes |
| **Date range** | Selects `5m`, `15m`, `1h`, `4h`, `24h`, `7d`, or an absolute time interval |
| **Live Tail** | Inside the **Date range** popover. Streams matching events over SSE |
| **Stop live** | Shown beside the tabs in live mode. Closes the stream and runs the same query once as a snapshot |
| **Haul** | Runs the editor query (`Ctrl+Enter` or `Command+Enter`) |
| **Save as Net** | Opens a dialog to save the editor text as a saved query (omits **Date range** and active filters) |
| **Copy search URL** | Copies the current Search URL to the clipboard |
| **Format** | Reformats the editor query. Leaves queries with syntax errors unchanged |
| **Filters** panel | Displays top field values from the current snapshot page or live buffer with **Include**, **Exclude**, and **Clear all** |
| Filter chips | Shown above the tabs. Click a chip to remove that filter |
| **Events** tab | Displays the result table and row count (plus a side chart for compatible aggregates) |
| **Visualization** tab | Renders a full-result Line, Column, or Bar chart for `timechart` or `stats ... by` queries |
| **View** | Selects detail and row layout modes for snapshot events |
| **Export** | Downloads results as CSV, JSON, or Parquet |
| **Send to investigation** | Shown beside **Export** in snapshot mode for keys with `investigation_write`. Captures the search into an open investigation |
| **← Prev** and **Next →** | Pages through results at 50 rows per page |

### Filters panel behavior

- At viewport widths of 900 px and wider, the **Filters** panel opens automatically whenever a page has field values to count. Otherwise it collapses to a 32 px strip on the left displaying the active filter count.
- Clicking the collapsed strip or panel header toggles the panel and remembers your choice until page reload or sign-out.
- Aggregate results have no event field values to count. If left open, the panel states that there is nothing to count while keeping the active filter count and **Clear all**.
- Below 900 px, the **Filters** panel renders as a manual disclosure above the results.

### Execution, paging, and live mode

- **Edited indicator.** **Edited** appears whenever the editor text differs from the executed query. The metadata strip below the console keeps the accepted snapshot's row count, **Execution in** duration, and **Started** UTC timestamp until a new query runs.
- **Row actions.** Expanding a snapshot row shows its fields and `_raw` text, with **Copy \_raw**, **Show context**, and **Find similar** actions. Clicking a field tag adds an include filter.
- **Paging.** Raw event queries request each page separately from `trawld`. Aggregate queries fetch the entire result at once (up to 20,000 rows) and page locally without extra requests. If the server produced more rows than the fetch returned, a note below the pager states both counts.
- **Live mode.** Live mode is encoded in the URL as `mode=live`. Clicking **Stop live** or picking any **Date range** (even re-selecting the active preset) exits live mode, while **Haul** and filter controls keep the current mode. **Stop live** pushes a browser history entry so Back returns to the live stream.
- **Status bar counts.** Snapshot mode displays **Last** with the returned page row count. Live mode displays **Received** with events accepted into the browser buffer (not raw server messages) or **Updates** with snapshot counts for live aggregations. The **Events** tab always displays the rows currently on screen.

Live streams have no total page count and no incomplete-results notice. See [watch live events](/use/live-tail/) for live limits and [share and export](/use/sharing-export/) to choose between links, saved queries, and exports.

### Visualization tab

The **Visualization** tab renders charts only when the browser has the entire result set. Partial or truncated pages are rejected with the server's row counts, alongside a link to open **Events** instead.

- **Chart type selector.** Choose **Line**, **Column**, or **Bar**. The default is **Line** for `timechart` and **Column** for `stats ... by`. Incompatible types are disabled.
- **Line charts.** Plot `_time` buckets on the x-axis in UTC, drawing one line per metric column (or per group value when grouped with one metric). Missing buckets render as gaps rather than zeros. When more than 6 series exist, the chart plots the 6 largest by total and notes how many were omitted.
- **Column and Bar charts.** Plot one bar per group. When more than 20 groups exist, the chart plots the 20 largest by value and notes how many were omitted.

### Query errors

The Search page reports query errors from two independent sources: the in-browser parser and `trawld`.

- **Draft diagnostic (client-side).** As you type, the browser parser underlines errors in the editor gutter (accessible label `Query syntax error`) and prints the first error below the editor (for example, `Line 1:35 — found 'h', expected …`). Additional errors appear behind a **+N more** disclosure that resets when you edit the text. Press `F8` to jump to the next error. Draft diagnostics never disable **Haul**.
- **Query error notice (server-side).** When `trawld` rejects a query for parse or validation errors, a notice replaces the **Events** table and **Visualization** chart. It opens with `Couldn't run the query:` and the server message (with any hint after an em dash), followed by **Query sent to server** showing the exact query sent (including folded **Date range** and filters) with a caret under the span. Multi-line queries display only the numbered error line, and validation errors without a span omit the excerpt. No **Retry** button appears because resending the same text produces the same error.
- **Corpus recovering (`corpus_recovering`).** Both result tabs display **Search is recovering**, the server's explanation, and a **Retry** button. The status bar displays **Recovering** (and **Hauling** during retry) rather than **Search failed**. Live mode is unaffected. See [reads while the corpus is unsettled](/architecture/data-flow/#reads-while-the-corpus-is-unsettled).
- **Resource exhaustion (503 `query_resource_exhausted`).** Displays the server message without a syntax underline or **Retry** button. Narrow the time range or simplify the query to recover. The export dialog displays the same notice without closing. See [query resource exhausted](/reference/api/#query-resource-exhausted).
- **Other snapshot failures.** **Events** displays `Couldn't load results:` with the error and **Retry**. **Visualization** displays **Snapshot query failed. Open Events for the error.** with **Retry snapshot**.
- **Live stream failures.** Because EventSource does not expose HTTP error bodies, a stream that closes before opening while the browser parser detects a syntax error displays `Couldn't start the live stream. The query has a syntax error:` with the local diagnostic and no **Retry**. All other live failures display **Live stream unavailable. Retry or switch to Snapshot.** with **Retry live stream**.

### Result presentations

- **Quick start.** Shown in both tabs before a snapshot runs, with four sample queries, field references, and severity bands. Clicking **Run** executes the sample with the active **Date range** and filters and switches to **Events**.
- **View modes (snapshot events only).** The **View** menu controls detail layout (**Inline** expands rows in the table, and **Inspector** opens a side panel) and row layout (**Compact** uses standard columns, while **Message first** leads with time, severity, and a wide message column with service, host, and latency underneath). Defaults are **Inline** and **Compact**. Results without a `message` or `msg` column remain compact.
- **Event histogram (snapshot events only).** Displays event counts across the full result (not just the current page) in 48 equal UTC bins spanning the first to last event, computed by `trawld` in the same query. The caption lists total events and bin width, including events without a valid `_time` (which are not plotted). After `head`, `tail`, or `dedup`, the histogram counts only kept events and notes that below the key. Sampled results, `from saved` queries, and results without valid `_time` display a reason instead of a histogram. The histogram does not measure ingest volume and is hidden for live and aggregate results.
- **Snapshot aggregates.** **Events** renders an exact table of group and metric columns without row expansion, and only grouped fields offer filter actions. A `stats` result with one group column and one numeric metric also shows a bar chart beside the table.

### Sharing search links

`/search` reads five URL parameters and ignores unknown ones:

| Parameter | Value |
|-----------|-------|
| `q` | Query text |
| `r` | Preset label (such as `1h`) or two UTC instants joined by `..` (right bound may be `now`) |
| `f` | Opaque filter payload (copy as-is rather than hand-editing) |
| `page` | Zero-based page index |
| `mode` | `live` for SSE streaming. Any other value runs a snapshot |

Copy the URL after running a search. A malformed `f`, `r`, or `page` keeps the broken URL intact and blocks **Haul**, **Live Tail**, **Save as Net**, **Export**, paging, **Date range**, and filter controls until you apply the offered repair.

URLs larger than 32 KiB or containing more than 64 parameters are rejected completely with a **Start over** action. The same limits apply when writing search state back to the URL. Oversized searches keep the editor and current results intact and display a toast notification.

### Send a search to an investigation

**Send to investigation** re-executes the accepted snapshot search on `trawld` as an attached capture under your API key and stores the rows as investigation evidence.

The button appears only when all four conditions are met:

- Your key has `query`, `investigation_read`, and `investigation_write`.
- Search is in snapshot mode (not live mode).
- A snapshot succeeded and its execution facts are visible below the console.
- The query does not read `from saved`.

When opened, the dialog freezes the accepted query, filters, and **Date range** (ignoring later editor edits), lists open investigations by title and short ID with no preselected default, and accepts an optional **Purpose** up to 1024 bytes. If no investigation is open, the dialog states that an agent opens one via `trawl mcp`.

How the dialog handles the time range:

| Time range | Behavior |
|------------|----------|
| Absolute range (both ends fixed) | Sends the query, filters, and window `[from, to + 1 µs)` immediately so events at `to` are included |
| Explicit absolute `earliest="…"` and `latest="…"` in query text | Sends the merged query text without an external window |
| Any other time clause in query text (`last=1h`, open `earliest=`) | Disables **Send** and instructs you to remove the clause and use **Date range** |
| Quick preset (`15m`) or absolute range ending at `now` | Displays **Pin and re-run** to freeze the window before sending |
| Range exceeding `[capture] max_span_secs` (7 days default, including pinned `7d`) | Rejects sending and asks for a shorter range without truncating it automatically |

When pinning a moving range, the dialog uses the snapshot's **Started** timestamp from `trawld`'s clock (never the client clock's), turning a preset of duration `d` into `[Started - d, Started]` and an open end into `Started`, widened to whole seconds. Search runs the pinned absolute query first and then submits the capture so the rows on screen match the capture bounds (events ingested into that window afterward are also captured).

The dialog loads server capabilities before offering actions. If capabilities fail to load, it defers span validation to `trawld`.

- **Accepted capture.** Shows a toast (for example, **Step 7 in Disk pressure on node-2**) with an **Open the board** link.
- **Closed concurrently.** Keeps your inputs, informs you, and refreshes the open investigation list.
- **Lost response.** Reports an unknown outcome, replaces **Send** with **Open the board**, and never retries automatically.

### The incomplete-results notice

When a query references a field with a degraded pin, a banner appears above the results warning that non-conforming values read as `NULL` and can affect filters, grouping, and sorting.

- Field names link to their field case files if your key has `schema_read`, and otherwise render as plain text.
- Dismissing the banner persists across pages of the same query and field set, and reappears for a new query or changed field set.
- The banner reflects the snapshot execution and does not update retroactively after a later catalog change.
- Live tail does not show this banner, so its absence does not imply all fields are healthy.

## History

`/search/history` lists completed queries for your API key with **Executed query**, **When**, **Rows**, and **Action** columns (not sortable). **Save as Net** saves any row as a saved query.

- **Filtering.** The filter box performs a literal case-insensitive substring search (using database lowercase rules, where whitespace, `%`, and `_` are literal) across all retained history for your key before paging. Press **Filter** or Enter to apply (starting at page 1 and pushing a history entry). Submitting unchanged text refreshes the current page, and **Clear filter** resets to page 1. Paging preserves the active filter and discards unsubmitted drafts.
- **URL state.** Encodes the applied filter in `hq` and the zero-based page in `hpage` (omitting empty filters and page 0). Enforces the same 32 KiB and 64-parameter bounds as Search, with strict percent and UTF-8 decoding. Reloading, bookmarks, Back, and Forward re-query current history rather than snapshots.
- **Loading and export.** New filters or pages clear visible rows while loading, whereas same-view refreshes keep rows visible while disabling paging and export. **Export this page** downloads only the currently loaded page as CSV or JSON.
- **Clear history.** Prompts for confirmation and deletes all history rows for your key across all pages while preserving saved queries. While pending, filter, paging, export, and duplicate clear controls are disabled. On success, it resets the URL to `/search/history`. On failure or an unknown outcome, it preserves the view and reports the error.

## Schema

`/search/schema` lists services with **Service**, **Activity**, **Events**, **Storage**, and **Fields** columns plus icon actions (**Actions** for screen readers: magnifying glass for **Search** and lightning bolt for **Live tail**). **Service**, **Events**, **Storage**, and **Fields** are sortable, and the filter box matches both service names and field names.

Selecting a service opens its drawer with three tabs:

- **Overview.** Ingest rate and field type summary.
- **Fields.** Per-field table of type, non-null share, cardinality, storage, and sample value.
- **Live Tail.** Bounded stream of events for that service.

A service's warning badge counts fields with degraded pins and conflict evidence for that service. Having a column alone does not trigger the badge, and badge counts can lag a completed repin by the schema cache TTL.

### The field case file

Selecting any field (or opening `/search/schema?field=<name>`) opens its case file showing the pinned type, who pinned it and when, health verdict, conflict samples, suggested type, and services observing the field.

- A conflict episode counts a write that shelved at least one value, not individual values.
- The shelved total covers the full lifetime, while the windowed count covers a shorter interval.
- The services list is paged and may include historical observations.
- Shelved values remain intact in `_raw`.
- Unpinned fields open an untyped case file, and healthy fields show no remediation action.

### Repinning from the browser

**Repin this field** requires `schema_write`. Keys without it see the equivalent `trawl schema repin` CLI command instead. Repinning updates the field across the entire corpus (all services, environments, and dates).

The browser requests a dry-run plan first, reporting affected files, rows, values incompatible with the new type, values recoverable from `_raw`, and bytes to rewrite. If the plan projects data loss, **Get plan** and **Run repin** change to **Get forced plan** and **Run forced repin**, requiring confirmation of the loss bounds.

Because a dry-run plan is a point-in-time scan rather than a lock, a repin job can still reject projected loss after a clean dry run. Only one repin runs at a time, and closing the drawer stops UI polling without stopping the server job. See [field catalog and repin](/operate/catalog/).

## Investigations

An investigation is a shared case file stored on `trawld` containing the question, attached searches and correlation steps, kept evidence rows, and findings. See the [investigations API](/reference/api/investigations/) for the wire format and [investigations](/use/investigations/) for workflow guidance.

Viewing investigations requires `query` and `investigation_read`. Without them, the page displays `You do not have permission to read investigations.` and sends no requests. Write actions also require `investigation_write`. `server_manage` does not grant investigation permissions. Controls you lack permission for are hidden rather than disabled.

| Controls | Required permissions |
|----------|----------------------|
| Sidebar link, list, board, evidence viewer, **Open in Search** | `query`, `investigation_read` |
| **Keep**, **Close**, **Reopen** | `query`, `investigation_read`, `investigation_write` |
| **Send to investigation** on Search | `query`, `investigation_read`, `investigation_write` |

### The list

`/investigations` lists every investigation in the installation with **Title**, **Status**, **Updated**, and **By**, ordered with open investigations first and then closed ones (most recently updated first in each group). Select a row to open its board. Click **Refresh** to reload, since the list does not auto-poll.

### The board

`/investigations/{id}` renders six sections top to bottom:

1. **Header.** Title, status, **Close** or **Reopen**, creator, last updated timestamp and actor, connection state, and last check time.
2. **Question** and **Scope**.
3. **Latest finding**.
4. **Activity.** Chronological one-line log of steps, keeps, findings, finding status updates, notes, and metadata changes.
5. **Findings.** Each finding's status, author, statement, **Still open** question, and cited **Evidence** and **Counterevidence** rows.
6. **Steps.** Collapsible disclosures showing executed query text, **Bounds**, outcome, and **View rows** for steps with captures.

Updated steps and findings refresh in place so expanded disclosures stay open. The board pages through entries automatically up to 20 consecutive reads. While catching up, **Latest finding** and **Findings** indicate loading, and if more entries remain, **Load more entries** continues paging. An unknown ID displays **Investigation not found**.

### Live updates

- **Visibility-aware polling.** While the tab is visible, the board polls for new entries every 5 seconds. While hidden, all polling and evidence fetches pause (including post-write refreshes and expired `429` backoffs). Opening a board in a hidden tab displays **Paused** until you view it, then polls immediately.
- **Rate-limit coalescing.** All board reads respect `429` `Retry-After` delays even in visible tabs, collapsing overlapping requests into one read when the delay ends and displaying a waiting status. A `403` or `404` cancels queued reads.
- **Scroll and accessibility.** Incoming updates preserve your reading position by adjusting scroll offset. A polite live region announces errors, stops, recoveries, and incoming entry counts without announcing empty polls.
- **Last checked timestamp.** **checked** updates on every accepted read (even with zero new entries) and stays unchanged on failed reads so the board never blanks. A `401` redirects to sign-in.

| Connection badge | Meaning |
|------------------|---------|
| **Checking** | Initial read in progress |
| **Live** | Last read succeeded |
| **Paused** | Tab is hidden and polling is paused |
| **Retrying** | Last read failed. Backs off at 5s, 10s, 20s, 40s, up to 60s (or `Retry-After` on `429`) |
| **Stopped** | Server returned `403` or the investigation no longer exists. Read and write controls stay disabled until page reload |

### Evidence and the viewer

Cited rows under **Findings** load in place once per visit, paced to stay within your key's rate limit. When rate-limited repeatedly, **Findings** counts waiting rows and offers **Resume reading**. Individual failed rows offer **Retry**, and **Refresh** retries all failed rows.

Clicking **View rows** on a step or **Open result** on a citation opens the evidence viewer as a drawer over the board (jumping directly to and highlighting a cited row without scrolling the board).

- The viewer reads stored capture rows only and never re-runs the query, so evidence remains readable after source events age out of retention.
- Page size comes from `trawld`, and cells format identically to Search.
- Unpipelined event captures store rows newest first (`| sort -_time, -_ingested`), which can differ from Search's default stored order.

| Result state | Viewer display |
|--------------|----------------|
| Readable | Table with **Row** numbers and pager |
| Truncated at capture cap | Banner `This result kept the N most recent of M rows.` above the pager |
| Zero rows captured | `This result captured no rows.` |
| Pruned (`410` `result_gone`) | **Pruned** with the server's reason (citations remain visible) |
| File missing (`409`) | `These rows are unavailable.` with **Check again** |
| Rate-limited (`429`) | Keeps current page visible with a retry notice |
| Any other failure | Error message with **Retry** |

The viewer displays each of these error and truncation states explicitly rather than showing an empty table.

**Open in Search** below the table opens `/search` with the captured query and bounds using the same URL format as [the MCP search URL](/reference/mcp/#the-search-url). Search re-runs the query against the live corpus, so returned rows may differ. Results without bounds omit **Open in Search**.

### Keep a row

Keys with `investigation_write` see a **Keep** column in the evidence viewer while the investigation is open and the result is readable. Clicking **Keep row N** prompts **Why keep row N?** (required, up to 1024 trimmed UTF-8 bytes, no NUL bytes), validates inline, and submits once on Enter or **Keep row N**. **Cancel** closes the form.

| Outcome | Viewer message |
|---------|----------------|
| Kept | `Kept row N. The board shows it in the activity.` and triggers a board read |
| Closed concurrently | Reports that nothing was kept because the investigation is closed |
| Lost response | Reports unknown outcome, keeps your text, offers **Refresh the board**, and disables **Keep** until a subsequent read completes |
| Rejected | `Could not keep row N.` with the server's message |

The browser never retries a keep automatically. Attached MCP agents see new keeps in their next response. See [activity](/reference/mcp/#activity).

### Close and reopen

Keys with `investigation_write` see **Close** or **Reopen** beside the status badge (any writer may toggle any investigation without confirmation). Clicking sends an update with the board's current sequence number.

- **Conflict (`409` `sequence_conflict` or `investigation_closed`).** Notifies you that nothing changed, reloads the board immediately (or when the tab becomes visible), preserves your scroll position, and updates the button to match the current status.
- **Lost response.** Reports that the change may or may not have succeeded, offers **Refresh the board**, and disables the toggle until a subsequent read finishes. The browser never retries automatically.

## Nets

`/jobs/nets` lists saved queries (labeled **Nets** in the UI) with **Name**, **Schedule**, **Last run**, and **Actions** columns (**Name** and **Last run** are sortable). Opening a row's drawer provides **Rename**, **Edit**, **Open query in search**, **Run now**, **Runs**, and **Delete** (with confirmation).

### Schedules and manual runs

The schedule form configures **Run every**, **Each run covers**, **Keep schedule running for** (a run count, or blank for unlimited), and **Schedule enabled** (**Active** or **Paused**). Click **Save schedule** to apply, or remove the schedule entirely. Server rejections appear under **Save schedule** while keeping your form entries.

**Each run covers** supports three modes:

- **Query text.** Runs the saved query exactly as written.
- **Since last run.** Covers from the previous run's end watermark to the current run time.
- **Fixed span.** Covers the configured **Trailing span** ending at the run time.

Both windowed modes accept an optional **Late-arrival lag** that shifts window bounds backward so late events arrive first.

**Run now** appears on any scheduled saved query (including paused schedules) when your key has both `saved_query` and `query`.

- While running, the button disables. On start, a toast displays the claimed UTC window (or **Run started** for **Query text** mode) with a **View run** link.
- Rejections display a **Run not started** toast with the server message (for example, an overlapping run, no new window, or `429` `manual_run_busy`).
- Manual runs appear tagged **Manual** in the drawer's **Runs** tab and on the **Runs** page.
- Inspecting run result rows also requires `query`. Without `query`, history remains visible, but rows are non-expandable and display `Reading a run's rows needs the query and saved_query permissions.`. With `query`, runs page locally at 20 rows per page (noting if more rows were stored than returned). See [saved queries and reports](/use/saved-reports/).

## Runs

`/jobs/runs` displays summary cards for **Recorded runs**, **Success rate**, and **Average duration**, followed by a sortable table of **Net**, **Status**, **When**, **Duration**, and **Rows** with a saved-query filter box.

## Agent skills

With [publishing access](/operate/access/#grant-publishing-access-for-agent-skills), open **Agent skills** under **Operations** (`/settings/agent-skills`). Select a skill to see its shipped definition and last change. Enter local Markdown in **Local guidance**, then select **Preview**. Review the exact combined file before choosing **Publish**. Editing the text invalidates the preview. Drafts live only on this page. If your session expires, the page discards your draft and takes you to sign-in, even if a background health check detects the expiry. Signing back in returns you to the editor. If you lose publishing access while still signed in, you can copy your draft.

Pasted text can contain characters that disappear or change the reading order on screen. If the preview flags hidden characters, check the numbered lines below the file. For example, `\u{200b}` marks a zero-width space. In this second view, `\\` means a literal backslash. Remove anything unexpected and preview again. **Publish with hidden characters** keeps the original bytes.

Every key with `query` can read the result. Clients may keep it, send it to a model provider, or follow it using other tools. Keep secrets out. For example, add a reminder to compare nightly backup traffic with the same window yesterday.

If someone else publishes first, compare your draft with **Current published guidance** and preview again. If the reply is lost, the page checks the recorded change before you retry. **Preview reset** shows what clients will read without the addition. **Reset** removes it for future reads. Neither reset nor revocation can recall copies. An upgrade keeps the local addition and supplies the new bundled text.

### Custom skills

In **Custom skills**, choose **New custom skill**. Enter a permanent **Name** such as `investigate-failed-backups`. Use 1–64 lowercase ASCII letters and digits with single hyphens between groups. Names starting with `trawl-` belong to the bundled guides.

1. Write a **Description** that tells the client when to load the procedure. For example, “Use when the nightly backup job reports a failure.” You have up to 1,024 characters.
2. Write the Markdown in **Instructions**. Select **Preview new skill** and read the complete file, including its generated frontmatter. The whole file must fit in 32 KiB. The preview displays text without loading remote images or running markup.
3. Choose **Create** to publish for every query key. To edit the skill, select it by name, change either field, then choose **Preview changes** and **Publish changes**.

Choose **Preview retirement** and **Retire** to stop discovery and direct reads. This frees one of the 95 custom slots. Publishers can still find the procedure under **Retired custom skills**. Open it there and choose **Preview restore**, then **Restore**, to publish the same file at the same URI. Retirement reserves the name permanently. Neither retirement nor revocation can remove copies clients already hold.

For unattended publishing, use the [custom skills API](/reference/api/operations/#publish-custom-skills) with a dedicated service key.

## Health

`/settings/health` displays server health, capacity, live operations, ingestion, storage, and queries. **Refresh** reloads Server health and Capacity, and **Refresh queries** reloads Queries. The live diagnostic cards subscribe to the shell's shared dashboard SSE stream, so clicking refresh does not trigger a storage scan or open a second stream.

| Section | Required permission | Contents |
|---------|---------------------|----------|
| Server health | Any signed-in key | Overall status, version, and named checks (`duckdb` `slow` renders as a warning, not a failure) |
| Capacity | `server_manage` | Uptime, total queries since startup, active queries, available executors, and retained work |
| Live operations | `server_manage` | Host, HTTP ingest rate, query rate, hot-buffer events and memory, and occupied executors |
| Ingestion | `server_manage` | HTTP rejected events, syslog state, receive counts, syslog rate, parse errors, backpressure drops, and active TCP connections |
| Storage | `server_manage` | WAL and ingested Parquet totals with scan status and age, successful compaction cycles, error tally, and last cycle age |
| Queries | `query` | Running and recent queries with user, state, elapsed time, and cancel controls |

Server health, Capacity, and Live operations appear above Ingestion and Storage (two columns on wide viewports, stacked on narrow viewports), followed by full-width Queries.

### Ingestion and compaction metrics

- HTTP rates and counts exclude syslog. Cumulative counters reset on `trawld` restart.
- **Syslog configuration** indicates whether syslog is configured, not listener health. **Disabled** hides syslog fields, while enabled idle syslog displays zero. Receive counts do not prove persistence.
- WAL totals include active files, not only compaction-eligible files. Ingested Parquet totals exclude saved report files.
- **Successful compaction cycles** includes cycles with no eligible files. **Compaction error tally** combines failed cycles with loss and error tallies, so it can accompany or exceed successful cycles without indicating an active incident.
- **Last successful cycle** shows `0s ago` for zero age, or **No successful cycle reported since startup** if none has run.
- Retained work continues occupying executor permits until it finishes. A cancel returning no cancelled work indicates the query already completed.

### Measurement status and stream freshness

Storage reports scan state independently of live stream freshness (see [dashboard snapshot](/reference/api/operations/#dashboard-snapshot) for the wire contract):

- **Not configured.** Optional source is disabled.
- **Awaiting measurement.** First scan has not finished yet.
- **Complete scan.** Displays measured totals, including `0`.
- **Failed scan.** Displays the last complete totals and sample age if available, or `Measurement unavailable; collection failed` otherwise. Sample age is relative to the snapshot and does not tick on a client timer.

Non-live stream states appear beside Ingestion and Storage: `Waiting for first snapshot` (no fabricated readings), `Snapshot; waiting for live updates` (bootstrap data), `Stale; reconnecting` and `Live updates failed` (retains last readings), and `Forbidden` (no readings). Changing API keys clears prior dashboard state and cancels pending callbacks.

Cards link directly to [collect logs](/operate/ingestion/), [crash recovery](/architecture/recovery/), and [storage and retention](/operate/retention/).
