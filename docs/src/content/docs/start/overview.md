---
title: Introduction to Trawl
description: Learn what Trawl does, what runs on a single node, and how to pick your starting path.
---

Trawl is a self-hosted log collection and search system built for homelabs and small installations. It runs on one Linux node, stores logs as Parquet files, and executes queries in-process with DuckDB. By leaving out clustering, sharding, and multi-tenancy, Trawl keeps deployment, backups, and incident debugging manageable for one person or a small team.

## Key capabilities

- **Unified hot and cold queries.** `trawld` appends incoming events to a write-ahead log and compacts them into Parquet files. Queries read recent hot-buffer events and cold data together through DuckDB.
- **Pipeline query language.** Search events, filter fields, parse unstructured text with `rex`, and aggregate counts, percentiles, or timecharts in one syntax. See the [Query language (DSL) reference](/reference/dsl/).
- **Live event tail.** Stream matching events from the browser UI or CLI as `trawld` ingests them.
- **Automatic typed field catalog.** `trawld` pins each field's type at ingest, shelves conflicting values without dropping events while keeping the original text in `_raw`, and rewrites field types online through background repin jobs.
- **Browser UI, CLI, and terminal UI.** Search in the browser via `trawl-web`, script queries with `trawl query`, or work interactively in the Ratatui TUI.
- **Scheduled reports and investigations.** Save queries to run on recurring time windows and store their results, and collect query captures, findings, and notes in shared investigations.
- **AI agent integration and local Parquet mode.** Connect MCP-compatible agents with `trawl mcp`, or run the full query language against local Parquet files on disk without a server.

## What runs on a node

A server installation runs two Trawl daemons alongside PostgreSQL, paired with two command-line tools for day-to-day queries and administration.

- `trawld` accepts events over HTTPS, writes them to the write-ahead log and Parquet files, executes queries with DuckDB in its own process, and serves the HTTPS API.
- PostgreSQL stores two databases: the Fleet keystore for API keys, roles, and permissions, and the Trawl app-state database for query history, saved queries, report runs, and the field catalog.
- `trawl-web` serves the browser UI and stores each signed-in session in an encrypted cookie in front of `trawld`. It requires an upstream API connection, a configured public origin, and a session key.

| Component | Responsibility |
| --- | --- |
| `trawl` | CLI queries, local Parquet queries, MCP server, and the terminal UI |
| `trawld` | Ingest, WAL and Parquet storage, DuckDB query engine, and the HTTPS API |
| `trawl-web` | Browser UI and encrypted session proxy |
| `fleet-admin` | Fleet migrations, API keys, roles, and session keys |
| PostgreSQL | Fleet keystore and Trawl app-state database |

## Hardware and operating requirements

Trawl runs on one Linux node with no clustering, sharding, or multi-tenancy. Because disk and memory usage depend on your ingest rate, retention window, and query patterns, Trawl does not publish a fixed hardware minimum. Start with a representative sample of your logs and measure resource usage with [Health and troubleshooting](/operate/health/).

Continuous operation requires three things:

- Persistent volumes for the `trawld` data directory and PostgreSQL.
- A [backup and restore](/operate/backup-restore/) plan covering both databases and cold data.
- A TLS certificate that your clients trust.

`trawld` generates a self-signed TLS certificate on its first start. To use your own certificate and key, set `[server] tls_cert_path` and `tls_key_path`. For deployment topologies and internals, see [Deployment overview](/operate/deployment/) and [System overview](/architecture/overview/).

## Choose your starting point

Pick the guide that matches what you have right now:

| What you have | Start with | What you need |
| --- | --- | --- |
| A running Trawl server | [Connect to a server](/start/connect/) | The server URL, an API key, and trust in its TLS certificate |
| Parquet files on disk | [Query local Parquet](/start/local-parquet/) | The `trawl` CLI and read access to the files |
| A Linux machine with Docker and five minutes | [Quick start](/getting-started/first-query/) | Docker Engine with Compose v2 (2.20 or later) and the `trawl` CLI |
| Logs ready to collect in production | [Install Trawl](/getting-started/), then [Deployment overview](/operate/deployment/) | Linux, persistent storage, PostgreSQL, and the server packages |
| A code change to build and test | [Local development](/getting-started/development/) | Rust, build tools, and disposable test infrastructure |
