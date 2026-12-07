---
title: Quick start
description: Launch a disposable Trawl trial in Docker with one command, run your first query in the browser, CLI, and TUI, then clean everything up.
---

In this tutorial, you launch a disposable Trawl trial on a Linux machine with one command, sign in to the browser UI, run a query with an exact result across the browser, CLI, and TUI, export a small Parquet file, and delete the trial. Plan about five minutes once the `trawl` CLI is installed, plus container image download time.

## Prerequisites

- **Linux with Docker Engine and Docker Compose v2 (2.20 or later)** accessible over the local Unix socket. Your user needs permission to reach that socket, such as membership in the `docker` group.
- **The `trawl` CLI.** Install `trawl-cli` from APT or a release tarball as shown in [Install Trawl](/getting-started/). You do not need the server binaries because the trial runs `trawld`, `trawl-web`, and PostgreSQL in containers.
- **Free loopback ports 15514 and 18090**, plus a local web browser. Pass `--api-port` and `--web-port` to the first `trawl trial up` if either port is in use.

The trial runs on Linux only. Before creating any container, `trawl trial up` verifies that `docker`, Docker Compose v2, the local engine, and a `unix://` `DOCKER_HOST` or context are available, and tells you what is missing if a check fails.

:::note[Local evaluation only]
The trial binds its API and browser UI to `127.0.0.1`, so remote machines cannot connect to it. Any local process on your machine can reach both ports, and root or any user with access to the Docker socket can read the trial's API keys, database passwords, and TLS private key. Do not forward the trial ports to another host or ingest sensitive logs, and open the browser UI only while the trial is running so another local program cannot claim the stopped port.
:::

## Start the trial

Run one command to bring up the entire trial stack:

```bash
trawl trial up
```

`trawl trial up` pulls `ghcr.io/jakub/trawl` matching your CLI version and `postgres:18`, starts PostgreSQL, creates the `fleet` and `trawl` databases with owner roles, applies the Fleet schema, generates a self-signed certificate, mints operator and ingest API keys, starts `trawld` and `trawl-web`, verifies an authenticated query against the pinned certificate, and ingests 2000 sample events. Progress prints to stderr, followed by this summary:

```text
The trial is up.

  Browser   http://127.0.0.1:18090
  API       https://127.0.0.1:15514

Sign in to the browser with the operator key; `trawl trial key` prints it.
The key files are readable by your user only:

  operator  ~/.local/state/trawl/trial/operator.token
  ingest    ~/.local/state/trawl/trial/ingest.token

Sample data: 2000 events from 2026-09-24T12:01:36.453Z to 2026-09-25T12:00:00.000Z.

Run the documented query:

  trawl -p trial query 'service=checkout _severity>=error | stats count() as errors by service'

It returns one row: service checkout, errors 20.

Next:

  trawl trial key     print the operator token for the browser sign-in
  trawl -p trial      open the terminal UI on the trial
  trawl trial status  show the trial's state
  trawl trial stop    stop the containers; `trawl trial up` resumes
  trawl trial down    delete the trial and everything it made
```

Your sample timestamps and file paths reflect your machine, and the summary never prints a secret token. All trial files are stored under `$XDG_STATE_HOME/trawl/trial` (`~/.local/state/trawl/trial` by default). Nothing starts automatically at boot, and nothing modifies `~/.config/trawl/config.toml`.

The 2000 sample events span the 24 hours immediately preceding the first `up`, and a later `up` does not move them. `trawl trial status` prints their exact timestamp bounds. The newest events fall within the final 10 minutes of that window, including the three `service=tutorial` events used in [Build a query](/use/query-tutorial/). Normal retention removes them over time, so every exact count on this page stays accurate while the samples are retained (90 days by default).

## Sign in to the browser

1. Open `http://127.0.0.1:18090` in your browser. Use `127.0.0.1` instead of `localhost` because browsers often try IPv6 (`::1`) first, where the trial does not listen and another local service might.
2. Print the operator key and copy it to your clipboard:

   ```bash
   trawl trial key
   ```

   This prints the token followed by a newline. Paste the token into **API key** and select **Sign in**. Because the operator key grants every permission except `ingest`, the **Health** view is available in the navigation bar.

3. Search opens with a **Quick start** card listing four example queries. Each example's **Run** button uses the active **Date range**. Right after your first `up`, the default 15-minute window already includes the newest sample events.

   Select `7d` in **Date range** to include all 2000 events. Because `7d` is the widest relative preset and ends at the current time, it covers the full sample set for about six days after the first `up`. After that, open **Date range** and select **Absolute**. In the `Samples` section that `trawl trial status` prints, copy the timestamp after `from` into **From**, not the `created` timestamp above it, because most samples are older than `created`. In this example output, the value to copy is `2026-09-24T12:01:36.453Z`:

   ```text
   Samples
     2000 events from 2026-09-24T12:01:36.453Z to 2026-09-25T12:00:00.000Z
   ```

   **From** accepts the timestamp with its milliseconds and truncates the fractional second, shifting the lower bound slightly earlier. Leave **To** set to `now`, then select **Apply**.

4. Enter `service=checkout _severity>=error | stats count() as errors by service` in the search bar and select **Haul**. The result table shows one row with service `checkout` and errors `20`. If you see a smaller number, widen **Date range** so it includes all 2000 samples.

See [Search in the browser](/use/browser/) for a tour of browser filters, live tail, and saved queries.

## Run the same query in the CLI

The reserved `-p trial` profile loads the trial URL, operator token, and pinned TLS certificate straight from the trial state directory without touching `~/.config/trawl/config.toml`. Run the same query as JSON:

```bash
trawl -p trial query --format json \
  'service=checkout _severity>=error | stats count() as errors by service'
```

The command outputs one JSON object (key order can vary):

```json
{"errors":20,"service":"checkout"}
```

Because `trawl query` adds no default time window when a query omits one, this command returns the same row while the samples are retained (90 days by default). You can run all four browser quick-start queries the same way:

```bash
trawl -p trial query '* | head 20'
trawl -p trial query '* | stats count() by service'
trawl -p trial query '_severity>=error | stats count() as errors by service | sort -errors | head 10'
trawl -p trial query 'service=web _severity>=warn | timechart span=5m count()'
```

Those four commands return the first 20 events, event counts per service, the top services by error count, and five-minute warning buckets for `service=web`.

As a safety guard, `-p trial` rejects execution if `TRAWL_URL` or `TRAWL_TOKEN` is set, if `--url` or `--token` is passed, or if `~/.config/trawl/config.toml` defines `[profiles.trial]`. It also rejects `--insecure` because the trial always verifies against its pinned certificate.

### Open the terminal UI

Launch the interactive TUI against the trial:

```bash
trawl -p trial
```

Press `F1` to view keyboard shortcuts. Type the checkout error query and press `Shift+Enter` or `F5` to see the same row (`checkout`, `20`), then press `Ctrl+Q` to exit. See [CLI and TUI](/use/cli-tui/) for more TUI workflows.

### Query the export without a server

Export the three `service=tutorial` events to a local Parquet file, then query that file directly with no server involved:

```bash
trawl -p trial query 'service=tutorial' --format parquet --output ~/tutorial.parquet
trawl query --data ~/tutorial.parquet --format json '* | stats count() by service'
```

The second command prints `{"count":3,"service":"tutorial"}` (key order can vary). Remove `~/tutorial.parquet` when you finish, or read [Query local Parquet](/start/local-parquet/) to learn more about embedded queries.

## Stop and resume

Inspect, pause, or resume the trial at any time:

```bash
trawl trial status
trawl trial stop
trawl trial up
```

- `trawl trial status` prints the trial ID, browser and API URLs, container image IDs and digests, certificate fingerprint, sample timestamp bounds, setup phases, and container states. It also warns if any `TRAWL_*` connection environment variable is set.
- `trawl trial stop` stops the containers while preserving the databases, API keys, sample events, and state files.
- `trawl trial up` resumes the existing trial without regenerating keys or reloading sample data. Each `up` creates a fresh `trawl-web` session key, so sign in to the browser again after resuming.

## Delete the trial

Remove all trial containers, volumes, networks, and local state files:

```bash
trawl trial down
```

`trawl trial down` lists the Docker resources it will remove and prompts `Delete all of it? [y/N]`. In non-interactive shells, it exits non-zero and deletes nothing unless you pass `--yes`. It removes only resources tagged with this trial's ID, deletes the trial state directory, and exits `0`. Running `trawl trial down` a second time reports nothing to delete and exits `0`.

## From trial to installation

The trial is strictly disposable and does not convert into a persistent server. When you are ready to run Trawl permanently, install from APT, a tarball, or the Helm chart and follow [Deployment overview](/operate/deployment/). This table maps each shortcut `trawl trial up` automated onto the real deployment step:

| What the trial did | What you do for a server |
| --- | --- |
| Ran `trawld`, `trawl-web`, and PostgreSQL in Docker | Install `trawl-server` from [APT or a tarball](/getting-started/), or deploy on [Kubernetes with Helm](/operate/deploy-kubernetes/) |
| Created `fleet` and `trawl` databases and ran `fleet-admin migrate` | [Provision the databases](/operate/deployment/#provision-the-databases) |
| Generated a loopback certificate pinned by `-p trial` and `trawl-web` | [Configure TLS](/operate/access/#configure-tls) with a trusted certificate, setting `ca_cert` in client profiles for private CAs |
| Minted `trial-operator` and `trial-ingest` keys | [Create roles and keys](/operate/access/#create-roles-and-keys) for operators and log senders |
| Served HTTP on `http://127.0.0.1:18090` with insecure cookies | Place `trawl-web` behind an HTTPS reverse proxy and configure `public_origins` in [Access and authentication](/operate/access/) |
| Resolved `-p trial` from the state directory | Add a [named profile](/start/connect/#keep-more-than-one-server-in-profiles) in `~/.config/trawl/config.toml` |
| Loaded 2000 sample events | [Configure log ingestion](/operate/ingestion/) and [prove the first event arrived](/getting-started/vector-integration/#prove-the-first-event-arrived) |
| Left services disabled at boot | Run `sudo systemctl enable --now trawld trawl-web` after configuring database DSNs |

Nothing transfers from the trial to a real installation. Your new server starts with empty databases, an empty data directory, fresh keys, and your own TLS and network configuration. Delete the trial with `trawl trial down` once your server is running, or keep it around for local testing.

## What's next

- [Build a query](/use/query-tutorial/) walks through filters, expressions, and aggregations on the trial sample data.
- [Search in the browser](/use/browser/) covers browser filters, time ranges, live tail, and saved queries.
- [Vector on Linux](/getting-started/vector-integration/) ships continuous logs from Linux hosts into Trawl.
- [Verify the installation](/operate/deployment/#verify-the-installation) runs initial checks against a newly deployed server.
