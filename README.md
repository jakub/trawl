<p align="center">
  <a href="https://trawl.sh"><img src="docs/public/trawl.png" alt="trawl" height="120"></a>
</p>

# trawl

Self-hosted log collection and search on one Linux node. Trawl writes incoming
logs to Parquet, runs queries in-process with DuckDB, and exposes a pipeline
query language across a browser UI, a CLI, and a terminal UI. Built for
homelabs and small teams, with no clustering, sharding, or multi-tenancy.

## Features

- **Single-node Parquet and DuckDB.** `trawld` writes events to a write-ahead
  log and compacted Parquet files, then queries the hot buffer and cold data
  together in DuckDB.
- **Pipeline DSL and live tail.** Filter, parse, aggregate, and chart events
  with pipe stages (`where`, `stats`, `timechart`, `rex`, `eval`, `top`,
  `rare`), or stream matching events as they arrive.
- **Automatic typed field catalog.** `trawld` pins field types at ingest,
  shelves conflicting values without dropping events while keeping the original
  text in `_raw`, and rewrites field types online with background repin jobs.
- **Browser UI, CLI, and terminal UI.** Search in the Leptos browser app
  (`trawl-web`), automate queries from the `trawl` CLI, or work interactively
  in the Ratatui terminal UI.
- **Scheduled saved queries.** Save queries, run them on a schedule over
  contiguous or trailing time windows, and inspect or reuse stored results
  without rescanning raw events.
- **MCP server and collaborative investigations.** Query logs from AI agents
  over Model Context Protocol (`trawl mcp`) and collect query captures,
  findings, and notes in shared investigations.
- **Serverless local Parquet mode.** Run the full pipeline DSL against Parquet
  files on disk with `trawl query --data`, with no server or database.

## Quick start

Try Trawl locally in about five minutes on a Linux machine with Docker Engine
and Docker Compose v2 (2.20 or later). [Install the `trawl` CLI](https://trawl.sh/getting-started/),
then start a disposable trial loaded with 2000 sample events:

```bash
trawl trial up
trawl -p trial query 'service=checkout _severity>=error | stats count() as errors by service'
```

The query returns one row (`service checkout, errors 20`). Run `trawl -p trial`
to open the terminal UI, or run `trawl trial down` when you want to delete the
trial containers, volumes, and state directory. Follow the
[Quick start](https://trawl.sh/getting-started/first-query/) for browser
sign-in and Parquet export, or
[connect to an existing server](https://trawl.sh/start/connect/).

## Query examples

```bash
# Count errors by service over the last hour
trawl query '_severity>=error last=1h | stats count() as errors by service | sort -errors'

# Run the same count over local Parquet files with no server
trawl query --data 'data/**/*.parquet' '* | stats count() by service'
```

See [Build a query](https://trawl.sh/use/query-tutorial/) for a hands-on
walkthrough and the [DSL reference](https://trawl.sh/reference/dsl/) for the
complete grammar.

## Deploy

Run Trawl on a single Linux host or a Kubernetes cluster:

- [Deployment overview](https://trawl.sh/operate/deployment/) for database
  provisioning, TLS setup, and verification.
- [Debian and systemd](https://trawl.sh/operate/deploy-debian/) for APT
  packages and reverse-proxy setup.
- [Kubernetes and Helm](https://trawl.sh/operate/deploy-kubernetes/) for the
  official Helm chart and persistent storage.
- [Linux tarball](https://trawl.sh/operate/deploy-tarball/) for manual service
  installation.

## Components

| Component | Responsibility |
| --- | --- |
| `trawl` | CLI queries, local Parquet queries, MCP server, and the terminal UI |
| `trawld` | Ingest, WAL and Parquet storage, DuckDB query engine, and the HTTPS API |
| `trawl-web` | Browser UI and encrypted session proxy |
| `fleet-admin` | Fleet migrations, API keys, roles, and session keys |
| PostgreSQL | Fleet keystore and Trawl app-state database |

`trawld` generates a self-signed TLS certificate on its first start. To use
your own certificate and key, set `[server] tls_cert_path` and `tls_key_path`.

The documentation at [trawl.sh](https://trawl.sh) covers
[requirements](https://trawl.sh/start/overview/),
[configuration](https://trawl.sh/reference/configuration/), the
[HTTP API](https://trawl.sh/reference/api/), and
[system architecture](https://trawl.sh/architecture/overview/).

## Develop

See [Local development](https://trawl.sh/getting-started/development/) for
prerequisites and the `bin/dev` stack, [Testing](https://trawl.sh/contribute/testing/)
for verification commands, and [AGENTS.md](AGENTS.md) for repository task
skills.

## License

[MPL-2.0](LICENSE)
