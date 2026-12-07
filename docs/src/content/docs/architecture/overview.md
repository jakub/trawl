---
title: System overview
description: Understand which process owns each part of Trawl and where the trust boundaries are.
---

Trawl runs on a single node by design. Homelab and small-installation log volumes fit comfortably on one machine, so giving one daemon exclusive ownership of ingest, compaction, and query execution eliminates distributed write coordination, sharding, and multi-tenancy. The trade-off is a single-node ceiling: you scale Trawl by adding disk space and CPU cores rather than nodes.

## Components

```text
Vector or HTTP sender ───bearer token───┐
Syslog device ───TCP or UDP─────────────┤
CLI, TUI, and MCP server (trawl mcp) ───┤
Browser ───session cookie──> trawl-web ─┤
                                        ▼
                                      trawld
                                        │
                                        ├─ Fleet keystore (PostgreSQL)
                                        ├─ Trawl app-state store (PostgreSQL)
                                        ├─ WAL and hot buffer
                                        └─ hourly and daily Parquet
```

`trawld` accepts events, writes a durable write-ahead log (WAL), and executes queries over both recent in-memory events and compacted Parquet files. HTTP ingest senders, syslog devices, the `trawl` CLI and TUI, and `trawl mcp` connect to `trawld` directly.

`trawl-web` serves the browser application and exchanges an encrypted session cookie for a bearer token on each forwarded request. It rejects `/api/v1/ingest`, so browsers can never send log events. Syslog listeners are optional, and `trawld` routes its own operational telemetry through the same canonicalizer under the `trawld` producer profile.

Running the server requires PostgreSQL. Embedded CLI queries over local Parquet files (`trawl query --data`) need neither `trawld` nor PostgreSQL.

Two logical databases back `trawld`, and both can share one PostgreSQL instance:

- **Fleet keystore** stores API keys, roles, and permission bindings. `fleet-admin` runs its schema migrations.
- **Trawl app-state store** stores query history, saved queries, schedules, report-run metadata, investigations, repin jobs, and the field catalog. `trawld` acquires an advisory lock on this database for its lifetime and runs its own migrations at boot.

A Rust crate is not a separate process. The shared Fleet crates are libraries and tools consumed by Trawl and Coastwatch. See the [source map](/contribute/source-map/) for crate boundaries.

## Design principles

- **Durability before visibility.** `trawld` fsyncs every accepted batch to the WAL before inserting it into the hot buffer or publishing it to live subscribers. Recent events become visible immediately without waiting for compaction.
- **Stable field types.** Fields can appear in log payloads at any time, and the field catalog pins one type per field name. Hot in-memory events and cold Parquet files apply the same type conversions.
- **Owned Parquet storage.** Parquet is an open format that embedded tools can read directly, but dropping an unmanaged file into Trawl's data directory breaks catalog conformance and ownership checks.
- **Unified query semantics.** The query DSL compiles to parameterized DuckDB SQL. Live SSE streams run a separate Rust evaluator that shares the same comparison rules, verified by side-by-side parity tests.
- **Explicit DSL contract.** Pipeline stage names such as `head`, `eval`, `rex`, and `fields` borrow familiar idioms without promising Splunk compatibility. The [DSL reference](/reference/dsl/) defines exact behavior.

## Authentication

Roles are data and permissions are code. An API key can have several roles, and its effective permissions are the union of all permissions bound to those roles. HTTP handlers gate on recognized permission strings rather than role names such as `admin`. A role with no recognized Trawl permission grants no access. See the [HTTP API reference](/reference/api/) for the permission model.

## Server middleware stack

Every authenticated API request passes through four middleware layers in order:

1. **Bearer authentication** resolves the API key identity before downstream layers inspect the request.
2. **Trawl grant check** rejects any key that has no Trawl permission.
3. **Per-key rate limiting** enforces request quotas for the resolved key.
4. **Handler authorization** checks the specific permission required by the route.

The router also enforces body-size limits, connection limits, security headers, and CORS when you configure allowed origins. `/api/v1/health` and `/metrics` bypass authentication. The ingest endpoint uses the same authentication stack with dedicated body limits and rate-limit buckets.

`trawl-web` enforces a second trust boundary for browsers. For every state-changing request, it verifies any present `Origin` header against the configured public origins. Shared cookie material alone never makes an origin trusted.

## TLS

`trawld` serves HTTPS with `rustls` and polls its certificate files on disk to reload renewals without a restart. A browser deployment can place an HTTPS reverse proxy in front of `trawl-web`. Configure the proxy's public origins to match the exact scheme, host, and port that browsers use. See [web configuration](/reference/configuration/#web).

## Internal telemetry

When internal telemetry is enabled, `trawld` writes its own operational events to the WAL before making them visible in search. Internal telemetry covers only `trawld` and does not act as a transactional audit ledger for the deployment. See [internal telemetry](/architecture/reports-telemetry/#internal-telemetry).

## Follow the data

Start with [ingest and storage](/architecture/data-flow/) to trace an event from arrival to retention. Then read [field catalog](/architecture/catalog/), [query execution](/architecture/query-execution/), [crash recovery](/architecture/recovery/), or [scheduled reports and telemetry](/architecture/reports-telemetry/).
