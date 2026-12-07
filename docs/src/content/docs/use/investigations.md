---
title: Work an investigation in the browser
description: Follow an agent's investigation in the browser, keep rows as evidence, send your own searches, and close or reopen it.
---

When an AI agent such as Claude investigates a question through [`trawl mcp`](/use/agents/), it records its work in a server-side [investigation](/reference/api/investigations/). Each search or correlation read the agent attaches becomes a step, and its captured rows stay stored as evidence.

You can follow that investigation live in the browser (on desktop or mobile) and contribute findings under your own API key. Any rows you keep or searches you send appear in the agent's next attached tool response.

Sign in to the browser UI on the same server with your own key:

- Following and reading an investigation requires `query`, `schema_read`, and `investigation_read`.
- Keeping rows, sending searches, and closing or reopening an investigation also requires `investigation_write`.

See [Create a key for an agent](/operate/access/#create-a-key-for-an-agent) for ready-to-use reader and writer roles. Without `investigation_write`, write controls stay hidden while every read feature works normally.

## Follow an agent's investigation

1. Open the investigation link from the agent's reply, or select **Investigations** in the sidebar and choose the investigation (open ones appear first).
2. Read the board from top to bottom: the question and scope, **Latest finding**, and **Activity**.
3. Leave the tab open to watch progress arrive. The header shows **Live** and updates the **checked** timestamp every few seconds.

New entries appear automatically while the tab is visible, and the board adjusts scroll position so the section you are reading never jumps. When you switch away from the tab, polling pauses and the header shows **Paused** until you return. If a poll fails, the header switches to **Retrying** while keeping the loaded board intact.

Expand any item under **Steps** to see the exact query it ran, or select **View rows** to inspect the rows it captured.

## Inspect captured evidence

1. Under **Findings**, select **Open result** on any cited row to jump straight to that row in the evidence viewer, or select **View rows** on a step under **Steps**.
2. Browse the stored rows in the viewer drawer. When opened from a citation, the viewer jumps to the matching page and highlights the cited row.
3. Select **Open in Search** below the table if you want to re-run that query against current logs.

The evidence viewer displays the exact rows captured when the step ran, even if the underlying logs have aged out of corpus retention. Re-running the query in **Search** reads live corpus data, so its rows can differ. Once the evidence retention window expires, the viewer shows **Pruned** instead of the rows, though findings keep their citations.

## Keep a row as evidence

1. Open a step's rows in the evidence viewer and select **Keep row N** on the row you want to flag.
2. Enter a concise, actionable reason for the agent, such as `this is the first 502 after the deploy` (up to 1024 bytes).
3. Press Enter. A confirmation message reads `Kept row N. The board shows it in the activity.`

Your keep appears in **Activity** attributed to your API key, and the agent sees it on its next attached call. If a network drop leaves the outcome unknown, select **Refresh the board** and check **Activity** before submitting the keep again.

## Send a search to the investigation

Send a search from **Search** whenever you uncover relevant logs the agent has not examined yet.

1. Run your query in **Search** and verify the returned rows.
2. Select **Send to investigation** beside **Export**.
3. Pick the open investigation from the list (nothing is selected by default).
4. Optionally add a short **Purpose**, such as `errors on the other node`.
5. Submit the dialog.

How the dialog handles your **Date range** depends on whether the window is fixed:

- **Fixed absolute range.** The dialog captures and sends the search immediately.
- **Moving preset (such as `15m`) or range ending at `now`.** Select **Pin and re-run** to lock the window to the server's **Started** timestamp, re-run the snapshot over that exact range, and attach those rows once accepted.
- **Moving time clause in the query text (such as `last=1h`).** The dialog cannot pin a clause inside query text. Remove the clause from the editor, pick a window in **Date range**, re-run the search, and send it again.
- **Range exceeding the capture span limit (7 days by default).** Shorten the **Date range** and re-run before sending.

When `trawld` accepts the capture, a toast reports the new step (such as **Step 7 in Disk pressure on node-2**) with an **Open the board** link. The search attaches under your key with its rows stored as evidence. **Send to investigation** is unavailable in live tail mode and on queries reading `from saved`.

## Close or reopen the investigation

When you finish investigating, select **Close** beside the status badge in the board header. The board confirms `You closed the investigation.` and switches the status to **Closed**.

A closed investigation rejects new steps, keeps, findings, and notes. Select **Reopen** if you need to resume work. If a teammate or agent updated the investigation right before you clicked, the board makes no change, reloads the latest state, and lets you confirm the current status before acting again.

See the [Web UI reference](/reference/web-ui/#investigations) for every board control, polling state, and error notice.
