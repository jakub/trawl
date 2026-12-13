---
title: Query with AI agents
description: Connect Claude Code or Claude Desktop to Trawl through the MCP server and open search links in the browser.
---

AI agents such as Claude can query Trawl in plain language through the local [MCP server](/reference/mcp/). Your agent runs `trawl mcp` on your machine, and `trawl mcp` talks to `trawld` using a dedicated API key. If your installation enables the MCP listener in `trawl-web`, an agent can instead connect over HTTP with no local install ([Connect over HTTP](#connect-over-http)).

Before starting, make sure `trawl` is installed on the machine running your agent ([Install Trawl](/getting-started/)) and can reach your Trawl API endpoint.

## Create a dedicated API key

Give the agent its own API key so its activity stands out in audit logs and you can revoke it independently. A read-only agent key needs three permissions:

- `query` runs searches and reads captured results.
- `schema_read` inspects services and their fields.
- `validate` checks query syntax and semantics without scanning data.

Omit `export`, `stream`, and `query_cancel` because the MCP server has no tools that use them. Add `server_manage` only if you want `orient` to report how far back each environment's data extends, keeping in mind that `server_manage` also grants access to the server dashboard and lets the key cancel any user's query.

To let the agent maintain a shared investigation, also grant `investigation_read` and `investigation_write`. An [investigation](/reference/mcp/#investigation) records the question, every attached search and correlation read, the rows kept as evidence with reasons, and the agent's findings. You can follow and add to the same investigation in the browser under your own key ([Work an investigation in the browser](/use/investigations/)), and kept evidence stays readable past corpus retention until evidence retention expires.

1. Ask an administrator for a key with those permissions, or follow [Create a key for an agent](/operate/access/#create-a-key-for-an-agent), which includes ready-made agent and human roles.
2. Verify the key's permissions using the `whoami` check in [Keep a key in a curl config file](/operate/access/#keep-a-key-in-a-curl-config-file).

## Save a profile for the agent

`trawl mcp` reads its server address and API key from a named CLI profile and ignores Trawl environment variables. Add an `agent` profile to `~/.config/trawl/config.toml` (see [Keep more than one server in profiles](/start/connect/#keep-more-than-one-server-in-profiles)):

```toml
[profiles.agent]
url = "https://logs.example.com:5514"
token = "PASTE_THE_AGENT_KEY_HERE"
```

```bash
chmod 0600 ~/.config/trawl/config.toml
```

Use the `trawld` API URL here, not the `trawl-web` browser URL. If you prefer storing the key in a separate file, omit `token` from the profile and pass `--token-file PATH` to `trawl mcp`. Supply only one token source, because `trawl mcp` rejects configurations that provide both.

Verify the profile before connecting an agent:

```bash
trawl doctor -p agent
```

## Connect Claude Code

1. Register the MCP server with Claude Code:

   ```bash
   claude mcp add trawl -- trawl mcp --profile agent
   ```

   To enable the server across every project, pass `--scope user` before the server name (`claude mcp add --scope user trawl -- trawl mcp --profile agent`).
2. Start `claude` and run `/mcp`. Confirm that `trawl` appears as connected.
3. Ask a test question:

   ```text
   Which services logged errors in the last hour?
   ```

On its first turn, Claude calls `orient` to discover your environments, services, hosts, current server time, key permissions, and DSL syntax. It then calls `search`, summarizes the results and facets, and calls `read` when it needs more rows without re-running the query.

:::caution
`trawl mcp` exits with an error on startup if `TRAWL_URL`, `TRAWL_TOKEN`, `TRAWL_PROFILE`, or `TRAWL_INSECURE` is exported in the shell that launches `claude`. Unset those variables and reconnect with `/mcp`.
:::

## Connect Claude Desktop

1. Open the Claude Desktop configuration file from **Settings** > **Developer** > **Edit Config**. The file is at `~/Library/Application Support/Claude/claude_desktop_config.json` on macOS and `%APPDATA%\Claude\claude_desktop_config.json` on Windows.
2. Add the `trawl` entry under `mcpServers`:

   ```json
   {
     "mcpServers": {
       "trawl": {
         "command": "trawl",
         "args": ["mcp", "--profile", "agent"]
       }
     }
   }
   ```

   If Claude Desktop cannot locate `trawl` on `PATH`, set `command` to the full binary path such as `/usr/local/bin/trawl`.
3. Quit and reopen Claude Desktop, then start a new conversation and verify that the `trawl` tools appear in the tools menu.

Claude Desktop launches the exact same command as Claude Code, so the same profile and environment-variable rules apply.

## Connect over HTTP

When an operator enables the [MCP listener](/reference/mcp/#http-transport) in `trawl-web` ([`[web.mcp]`](/reference/configuration/#webmcp), or `web.mcp` in the [Helm chart](/operate/deploy-kubernetes/#serve-mcp-over-http)), an agent connects to `/mcp` on that listener's address with its key in a header. No `trawl` binary or profile is needed on the agent's machine.

1. Get a key with the five permissions in [Create a dedicated API key](#create-a-dedicated-api-key). See [A key for an HTTP MCP client or portal](/operate/access/#a-key-for-an-http-mcp-client-or-portal) for naming it.
2. Register the server with Claude Code using the URL and host name the operator published. The header takes the form `--header "Authorization: Bearer YOUR_KEY"`. A literal key would appear in shell history and process listings. In Bash, read it from the private token file and let [Claude Code expand the header](https://code.claude.com/docs/en/mcp#environment-variable-expansion-in-mcp-json) when it connects. Keep the single quotes as shown.

   ```bash
   printf -v TRAWL_MCP_AUTH 'Bearer %s' "$(<homelab-mcp.token)"
   export TRAWL_MCP_AUTH
   claude mcp add --transport http trawl https://trawl-mcp.example.com/mcp \
     --header 'Authorization: ${TRAWL_MCP_AUTH}'
   ```

3. Start `claude` in that shell and run `/mcp`. Confirm that `trawl` appears as connected. Set `TRAWL_MCP_AUTH` in each new shell before starting Claude Code.

The host name in the URL must be one the operator listed in `allowed_hosts`. A request with any other `Host` header gets `403`.

Over HTTP the server keeps no session. The tools and replies are the same as with `trawl mcp`. Each investigation reply carries the next `seen_seq`, and the agent passes it back on its next call for that board.

Several clients can share one key, such as every chat behind an MCP portal. Their board entries then carry the same name, they do not see each other's writes as activity, and they share the key's rate and capture limits. See [A key for an HTTP MCP client or portal](/operate/access/#a-key-for-an-http-mcp-client-or-portal).

## Interpret agent results

Every search response opens with a concise outcome summary followed by the metadata you need to verify the data:

- **Rows produced and captured.** Shows how many rows matched the query versus how many `trawld` captured, noting clearly if results were truncated.
- **Query-side limits.** Reports whether the query sampled, capped, or deduplicated rows.
- **Reply omissions.** Counts abbreviated cells, omitted columns, and remaining captured rows not shown in the current page.

Ask the agent to fetch more rows or expand an abbreviated cell and it will call `read` on the captured result without re-executing the query. A captured result expires after a server-configured window, and each reply states when it expires. After expiration, the agent runs the query again.

Responses can also include automated hints, such as one service dominating the result set, a sender delivering late events, or a field with no catalog pin or observations. Each hint states exactly which rows it inspected.

## Correlate across rows, services, and time

After an initial search, ask follow-up questions to pivot across related logs:

- **Surrounding events (`context`).** Ask "What happened around row 3?" to fetch rows immediately before and after that event on the same environment and host.
- **Cross-service sightings (`sightings`).** Ask "Where else does 10.0.4.17 appear this week?" to count matches across services and environments with first-seen and last-seen timestamps and matching field names.
- **Period comparisons (`compare`).** Ask "Did auth failures rise this hour against the last?" to compare both windows in one pass and rank the groups that changed most.

Each correlation call produces its own captured result that the agent can page with `read` using only the `query` permission. Inside an investigation, the agent can attach correlation reads just like searches so their rows become kept evidence (requiring `investigation_read` and `investigation_write`). See [correlation tools](/reference/mcp/#correlation-tools) for full details.

## Open search links in the browser

When `trawld` has a configured browser origin, every search response ends with a direct search link. Opening that link in any desktop or mobile browser where you are signed in to Trawl loads the same query over the exact same time bounds in **Search**.

Configure `link_origin` once in your `trawld` server config using the URL users open in their browser:

```toml
[server]
link_origin = "https://trawl.example.com"
```

See [`link_origin`](/reference/configuration/#server) for configuration details. Without `link_origin`, the agent's reply notes that no search URL was generated because the server has no configured origin.

## Troubleshoot connection issues

- **The agent reports that the MCP server failed to start.** Run `trawl mcp --profile agent < /dev/null` in a terminal. Exit code `2` prints a single-line cause such as a blocked environment variable or a missing profile. Exit code `1` with `trawl: the MCP session did not start: the client closed the connection before initializing` confirms your profile is healthy and points to an issue in the agent's MCP configuration. See [MCP exit codes](/reference/mcp/#exit-codes).
- **The first tool call fails.** Check the error code and request ID in the response. A `forbidden` error means the key is missing a required permission from the list above, while a rate-limit error states how long to wait before retrying.
- **The server cannot be reached.** Because `trawl mcp` does not contact `trawld` at startup, connectivity errors appear on the first tool call. Run `trawl doctor -p agent` to see which check fails.
- **An HTTP connection fails.** `401` means the header is missing, is not `Bearer`, or carries a key `trawld` refuses. `403` means the URL's host is not in `allowed_hosts`, or the request came from a browser. `503` means eight MCP requests are already running or `trawld` is unreachable; retry shortly. See [HTTP status codes](/reference/mcp/#http-status-codes).
