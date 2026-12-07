---
title: Source map
description: Find the workspace crate or module that owns the Trawl behavior you are changing.
---

Start from the behavior you want to change, then inspect the owning module and the tests beside it. All paths below are relative to the repository root.

## Crates in the workspace

| Crate | Owns |
| --- | --- |
| `crates/trawl-core` | DSL parser, AST, comparison rules, guarded casts, and the SQL emitter |
| `crates/trawl-engine` | DuckDB execution, query budgets, and failure policy |
| `crates/trawl-server` | `trawld`: ingest, catalog, storage, recovery, scheduler, and the HTTP API |
| `crates/trawl-api` | Shared request and response wire types for the HTTP API |
| `crates/trawl-search-url` | Search URL codec shared by the web UI and the MCP server |
| `crates/trawl-client` | Typed HTTP client for `trawld` |
| `crates/trawl-mcp` | `trawl mcp`: thin MCP server over `trawl-client` for AI agents |
| `crates/trawl-config` | Shared configuration types and filesystem helpers |
| `crates/trawl-cli` | `trawl` CLI commands, local Parquet mode, and the TUI |
| `crates/trawl-dashboard` | Shared `ratatui` dashboard rendering |
| `crates/trawl-crashdump` | Crash-dump capture helpers |
| `crates/trawl-web` | `trawl-web`: browser session proxy that serves the SPA and adds bearer tokens |
| `crates/trawl-web-ui` | Leptos single-page browser application, routes, and client state |
| `crates/fleet-auth` | Shared Fleet keystore, API keys, sessions, and origin checks |
| `crates/fleet-admin` | `fleet-admin`: keystore CLI for migrations, session keys, and key lifecycle |
| `crates/fleet-ui` | Shared Leptos components, focus behavior, and visual tokens |
| `crates/fleet-dev` | Local development controller behind `bin/dev` |
| `xtask` | Workspace task runner (`build-web`, `e2e`, `ingest-fuzz`, and release tasks) |

## Query semantics and execution

| Concern | Owner | Start verification at |
| --- | --- | --- |
| Grammar, identifiers, comments | `crates/trawl-core/src/parser/` | Parser tests and formatter round-trip tests |
| Declared fields and type vocabulary | `crates/trawl-core/src/schema.rs` | Schema tests and API parity tests |
| Guarded casts and conformance SQL | `crates/trawl-core/src/conform.rs` | `crates/trawl-engine/tests/duckdb_probe.rs` |
| Pin-aware comparison and scope | `crates/trawl-core/src/compare.rs`, `pin_scope.rs` | `crates/trawl-core/tests/filter_parity.rs`, `pin_stage_parity.rs` |
| SQL construction and admission | `crates/trawl-core/src/emitter/` | Emitter snapshot and admission tests |
| Live SSE evaluation and Rust tail | `crates/trawl-core/src/filter.rs`, `stream.rs`, `eval.rs` | SQL and Rust parity tests |
| DuckDB execution and failure policy | `crates/trawl-engine/src/executor.rs` | Engine integration tests |
| Off-reactor preparation allowance | `crates/trawl-server/src/prepare.rs` | Preparation deadline and cancellation tests |
| Executor pool and work lifetime | `crates/trawl-server/src/pool.rs` | Deadline, cancellation, and retained-work tests |
| Captured results and correlation | `crates/trawl-server/src/results/` | Capture bounds, persistence, and quota tests |
| Query phase timing telemetry | `crates/trawl-server/src/query_timing.rs` | Timing accounting and reclaim tests |

## Ingest, storage, and recovery

| Concern | Owner |
| --- | --- |
| Boot order and WAL hydration | `crates/trawl-server/src/boot.rs`, `hot_buffer.rs` |
| Event repair and producer profiles | `crates/trawl-server/src/ingest/envelope.rs`, `producer.rs` |
| WAL writer and publication guard | `crates/trawl-server/src/ingest/`, `publication.rs` |
| Field catalog authority and conflict evidence | `crates/trawl-server/src/catalog/`, `store/catalog.rs` |
| Storage format marker | `crates/trawl-server/src/epoch.rs` |
| Repin lifecycle and shadow cutover | `crates/trawl-server/src/repin/` |
| Retention policy and eviction | `crates/trawl-server/src/retention.rs` |
| Scheduled report windows | `crates/trawl-server/src/scheduler.rs`, `report_window.rs` |
| Investigations | `crates/trawl-server/src/investigations/` |
| Internal telemetry | `crates/trawl-server/src/telemetry.rs` |
| Trawl API permissions | `crates/trawl-server/src/policy.rs` |

A change to file publication affects query selection, exports, field-value sampling, compaction, and daily rollup. A change to conformance affects hot queries, stored Parquet values, boot recovery, and repin. Edit the owning module instead of introducing a duplicate implementation elsewhere.

## Shared Fleet code

The `fleet-*` crates also serve Coastwatch through sibling path dependencies, so check both consumers whenever you modify a shared contract. The [Fleet UI glossary](https://github.com/jakub/trawl/blob/main/crates/fleet-ui/context.md) and the [SPA glossary](https://github.com/jakub/trawl/blob/main/crates/trawl-web-ui/context.md) define UI terms, and [context.md](https://github.com/jakub/trawl/blob/main/context.md) defines shared event, storage, catalog, and query vocabulary.

## Next steps for verification

- Run the interactive stack with [local development](/getting-started/development/).
- Select focused unit, integration, and stubbed browser checks in [test a change](/contribute/testing/).
- Run real daemons, PostgreSQL, ingest, and Chromium together in [run a full-app experiment](/contribute/experiments/).

The [browser test suite](https://github.com/jakub/trawl/blob/main/crates/trawl-web-ui/e2e/README.md) runs against a stub API and does not substitute for a full-app experiment. Neither suite tests Firefox or Safari.
