---
title: Connect to a server
description: Sign in to an existing Trawl server from the browser or configure the trawl CLI and profiles.
---

To connect to an existing Trawl server, get two details from the server operator: the server URL and an API key. Browser URLs point to `trawl-web`, while CLI and API URLs point to `trawld`. Your key's granted permissions (such as `query` and `schema_read`) determine what you can do, rather than its role name.

## Sign in from the browser

1. Open the `trawl-web` browser URL.
2. Paste your API key into **API key** and select **Sign in**.
3. On **Search**, enter `last=15m | head 20` and select **Haul** (or press `Ctrl+Enter`).

Up to 20 recent events appear in **Events**, and the status bar shows **Connected**. `trawl-web` stores your API key in an encrypted session cookie, and a shared Fleet session may sign you in automatically if you already signed in to another Fleet application. If a control or page is missing, check your key's permissions with the operator. For day-to-day workflows, see [Search in the browser](/use/browser/) and the [Web UI reference](/reference/web-ui/).

## Configure the CLI

[Install the `trawl` CLI](/getting-started/), then create a user-private configuration file at `~/.config/trawl/config.toml`:

```bash
install -d -m 0700 ~/.config/trawl
```

Write the `trawld` API URL (not the `trawl-web` browser URL) and your API key to `~/.config/trawl/config.toml`:

```toml
[server]
url = "https://logs.example.com:5514"
token = "PASTE_YOUR_API_KEY_HERE"
```

Lock down file permissions and run a quick test query:

```bash
chmod 0600 ~/.config/trawl/config.toml
trawl query 'last=15m | head 20'
```

The command prints up to 20 events followed by a footer showing the row count (such as `3 row(s)`), or `no results` if nothing matched the time range. Avoid passing `--token` directly on the command line so shell history does not record your key. Setting `TRAWL_TOKEN` in your environment overrides the file's token for the same server URL.

## Keep more than one server in profiles

Define named profiles under `[profiles.<name>]` in `~/.config/trawl/config.toml` to switch between environments without editing `[server]`:

```toml
[server]
url = "https://logs.example.com:5514"
token = "MAIN_READER_KEY"

[profiles.lab]
url = "https://lab-logs.example.com:5514"
token = "LAB_READER_KEY"
```

Pass `--profile` (or `-p`) to target a specific server:

```bash
trawl --profile lab query 'last=15m | head 20'
trawl --profile lab
```

The first command queries `lab`, and the second opens the interactive TUI against it. You can also select a profile with `TRAWL_PROFILE`, or load a separate file with `--config /path/to/client.toml`. Specify the target profile explicitly whenever you run administrative or mutating commands.

### Token scoping across URLs

`trawl` sends an API key only to the URL it was configured for. If a profile specifies a different `url`, it must define its own `token` because `trawl` never sends the default `[server]` token to a different server. The same protection applies to `--url` and `TRAWL_URL`. For example, with your primary key in `[server]` or `TRAWL_TOKEN`, this command stops before making any network request:

```bash
trawl --url https://lab-logs.example.com:5514 query 'last=15m | head 20'
```

To authenticate to an ad-hoc URL safely, save the key in a mode `0600` file and pass `--token-file`:

```bash
trawl --url https://lab-logs.example.com:5514 \
  --token-file ~/.config/trawl/lab.key query 'last=15m | head 20'
```

See the [CLI reference](/reference/cli/) for the complete token resolution rules.

## Trust a self-signed or private CA certificate

When connecting to a server with a self-signed certificate or a private CA, copy the CA certificate onto your machine and set `ca_cert` under `[server]` or inside the profile:

```toml
[profiles.lab]
url = "https://lab-logs.example.com:5514"
token = "LAB_READER_KEY"
ca_cert = "~/.config/trawl/lab-ca.pem"
```

With `ca_cert` set, `trawl` trusts only that CA for the connection while still verifying the server's hostname. Setting `insecure = true` disables TLS verification completely and prints a warning on every command. Use it only for short local tests.

## Diagnose a connection problem

Start with `trawl doctor`. It verifies each layer of the connection from your machine and pinpoints the first failing check. Pass the profile you normally use:

```bash
trawl doctor -p lab
```

If you only configure `[server]` without named profiles, pass the API URL instead. Because `--url` skips reading the config file, `trawl doctor` verifies transport, TLS, and server health without testing your API key:

```bash
trawl doctor --url https://logs.example.com:5514
```

Unset `TRAWL_URL`, `TRAWL_PROFILE`, `TRAWL_TOKEN`, and `TRAWL_INSECURE` before running `trawl doctor`, because it exits with an error when any of those environment variables is set. Add `--web-url` with the browser origin to test `trawl-web` in the same run.

Each failed line includes a suggested next step. This table maps every check ID to its typical fix:

| Check | How to fix a failure |
| --- | --- |
| `connection.config` | Fix the config file, profile name, `url`, `ca_cert` path, or token file reported in the error |
| `api.transport` | Verify the API host, port, firewall or network route, and that `trawld` is running |
| `api.tls` | Set `ca_cert` to the server's CA certificate, confirm the URL uses `https` with a matching hostname, and turn `insecure` off |
| `api.health` | Confirm the URL points to the `trawld` HTTPS API rather than `trawl-web` or an unrelated proxy |
| `api.health.<key>` | Contact the server operator because `trawld` reports that internal subsystem as unhealthy |
| `api.identity` | Use a valid, unexpired, unrevoked API key that belongs to a role with permissions |
| `web.transport` | Verify the browser origin host and port, and confirm its TLS certificate chains to a system-trusted CA |
| `web.origin` | Ask the operator to add the browser origin to `trawl-web`'s `public_origins` list |

A check reported as `not_sampled` with reason `blocked` depends on an earlier step. Fix the first failing check and rerun `trawl doctor`. See [Doctor mode](/reference/cli/#doctor-mode) for the full list of checks and exit codes.

Two common issues fall outside `trawl doctor`:

- **Permission denied on an action.** Your key is valid, but its role lacks the specific permission required (such as `query` or `schema_read`).
- **Empty query results.** Confirm the time range, check the exact service name, and verify that log senders are delivering events.

Once connected, continue with [Build a query](/use/query-tutorial/) or [CLI and TUI](/use/cli-tui/).
