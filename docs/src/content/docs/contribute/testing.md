---
title: Test a change
description: Pick the check that matches your change, run isolated PostgreSQL tests, and write deterministic timing-safe tests.
---

Choose verification that matches the behavior you changed. A parser fix requires parser inputs and assertions, whereas a browser authentication change requires the real session proxy and Fleet keystore. One kind of test does not substitute for another.

## Pick the check

| Change | Command | What it proves |
| --- | --- | --- |
| Rust behavior in one crate | `cargo nextest run -p CRATE FILTER` | Selected tests pass on this checkout |
| Rust formatting | `cargo fmt --check` | Pre-commit formatting gate |
| Any Rust source | `cargo clippy --workspace --all-targets -- -D warnings` | Pre-commit lint gate |
| Browser components | `cargo clippy -p trawl-web-ui --target wasm32-unknown-unknown -- -D warnings` | Component tree compiles for `wasm32` |
| Shared UI components | `cargo clippy -p fleet-ui --target wasm32-unknown-unknown -- -D warnings` | Shared Fleet UI compiles for `wasm32` |
| PostgreSQL behavior | `cargo nextest run --workspace` with `DATABASE_URL` set | Migrations and queries pass against real PostgreSQL |
| Feature-gated code | `cargo nextest run -p trawl-server --no-default-features` | Server builds and passes without default features |
| Browser routing and UI | `cargo xtask e2e --grep 'scenario'` | Browser behavior against a stub API |
| Documentation | `npm run check` in `docs/` | Site build, links, fragments, TOML, and inventory checks |

The pre-commit hook runs formatting and Clippy checks (including `fleet-ui` a second time with `--features atmosphere`). The pre-push hook runs the full workspace suite and the `--no-default-features` suite in parallel against separate PostgreSQL clusters. See [lefthook.yml](https://github.com/jakub/trawl/blob/main/lefthook.yml) for exact commands and file globs.

Native workspace builds do not compile `wasm32`-only components. Always run the `wasm32` Clippy commands after editing `crates/trawl-web-ui/` or `crates/fleet-ui/`.

## Isolate PostgreSQL tests

Keep `bin/dev`'s persistent database separate from automated tests. Use [docker-compose.dev.yml](https://github.com/jakub/trawl/blob/main/docker-compose.dev.yml) for disposable PostgreSQL clusters:

```bash
docker compose -f docker-compose.dev.yml up -d --wait
DATABASE_URL=postgres://fleet:fleet@localhost:5433/fleet_test cargo nextest run --workspace
```

The Compose file starts two PostgreSQL clusters on ports `5433` and `5434`. SQLx creates one database per test, so the role needs database-creation privileges. Never point tests at a database you want to preserve.

Test databases stay behind until a later run sweeps them, so a full pre-push run leaves up to about 16 GB on disk in each cluster. The clusters listen on loopback only. To empty both, run `docker compose -f docker-compose.dev.yml down -v`.

Two concurrent SQLx test suites collide on generated database names even when their `DATABASE_URL` values specify different logical databases, because SQLx derives each test database name from the Rust test path. Point concurrent suites at separate clusters (the pre-push hook separates them with `TRAWL_TEST_DATABASE_URL` and `TRAWL_TEST_ND_DATABASE_URL`).

## Write timing-safe tests

Tests that rely on wall-clock sleeps pass on idle machines and flake under parallel load. Because pre-push hooks run two suites concurrently, treat high CPU contention as the baseline environment.

When testing concurrent tasks, background compaction, or crash windows, use deterministic **seams** instead of sleeps. A seam is a test-only synchronization hook compiled into `trawld` that signals when a background operation reaches a specific code point or pauses that operation until the test releases it. `trawl_server::test_timing` provides the shared helpers (`HANG_GUARD`, `until`, `until_polling`, and `frozen`), and `trawl-web`'s unit tests include the same helpers.

Follow these eight rules in every test that waits on a thread, socket, timer, or background task:

1. **Order steps by events.** Prove that A finished before checking B using an explicit signal such as a seam arrival, test record, task join, channel message, job generation, or committed database row. Never use elapsed time to establish ordering.
2. **Use real time only as a hang guard.** Bound every wait with `HANG_GUARD` (120 seconds) so a deadlocked build fails instead of stalling CI. A real-time bound is valid only when a buggy build can never satisfy the condition before the guard expires. If a buggy build could still satisfy the condition later (for example, a lost wakeup eventually drained by a periodic timer), distinguish the paths by which pass ran rather than when it ran.
3. **Do not assert throughput.** Never assert "at least N operations within T" or "finished in under T". Execute a fixed count of iterations and assert the count.
4. **Sleep for a minimum duration only on pinned state.** Waiting for at least duration T is safe only while an active seam pins system state so oversleeping cannot change the outcome.
5. **Anchor negative assertions.** Assert "X did not happen" only after an event that strictly follows the last opportunity for X to run. If a real-time timer could invalidate the check, run under controlled time or prove the invariant directly.
6. **Release paused seams explicitly.** A seam that pauses a background operation waits on an explicit release signal rather than a wall-clock timeout. Attach a drop guard so the seam releases automatically if the test panics.
7. **Keep paused Tokio time fixed.** Paused time works safely on a `current_thread` runtime as long as the test keeps the runtime runnable. Wait with `until` or `until_polling` (which yield instead of sleeping), and wrap real I/O awaits inside `frozen`. An idle Tokio sleep or timeout in a paused test lets the clock auto-advance. Apply the same rule to custom polling helpers.
8. **Fix flaky waits instead of masking them.** Never add test retries, flaky-test allowlists, or test-group throttles.

Compare an unsafe sleep with `until`:

```rust
// Fails on a busy machine: the worker may need longer than 300 ms.
tokio::time::sleep(Duration::from_millis(300)).await;
assert!(worker.is_finished());

// Waits as long as the worker needs and fails only on a hang.
until("the worker finished", || worker.is_finished()).await;
```

- `until(what, cond)` yields until `cond` returns `true` and panics with `what` after `HANG_GUARD`.
- `until_polling(what, fut, cond)` keeps polling an owned future (such as a connection driver or HTTP request) while waiting, returning `Some(output)` if the future resolves first and `None` once `cond` becomes `true`.
- `frozen(what, op)` drives real I/O (such as a TLS request, PostgreSQL query, or worker thread reply) inside a paused-time test without letting the Tokio clock advance unless `op` explicitly calls `tokio::time::advance`.

Add a brief comment on each wait stating the exact event it awaits.

## Run the browser suite

```bash
env -u NO_COLOR cargo xtask e2e --grep 'scenario'
```

`cargo xtask e2e` builds the SPA with Trunk, installs Playwright dependencies, and runs browser tests against the stub API server in `crates/trawl-web-ui/e2e/harness/`. The suite verifies routing, input handling, overlays, and response rendering. It does not verify real authentication, PostgreSQL behavior, or durable ingestion. Unset `NO_COLOR` because Trunk rejects an inherited `NO_COLOR=1`.

Give parallel checkouts distinct `E2E_PORT` values (default `8123`), and keep the suite's single worker and `reuseExistingServer: false`. Any mutation check requires a passing baseline, the expected failure with the mutation applied, and a passing control run afterward. See the [browser test runbook](https://github.com/jakub/trawl/blob/main/crates/trawl-web-ui/e2e/README.md) for prerequisites and mutation commands.

## Generate adversarial test logs

Run adversarial fuzz payloads against a disposable data root and catalog only, because these inputs intentionally create new field pins and type conflicts. Keep the same `--seed` and `--namespace` across related phases:

```bash
cargo xtask ingest-fuzz --phase mutate --seed 42 --events 1000 > /tmp/trawl-fuzz.ndjson
cargo xtask ingest-fuzz --phase pin --seed 42 --namespace ci > /tmp/pin.ndjson
cargo xtask ingest-fuzz --phase conflicts --seed 42 --namespace ci > /tmp/conflicts.ndjson
```

Ingest `pin.ndjson` over HTTP and wait for compaction to finish before sending `conflicts.ndjson`. Compacting both files in one pass exercises first-observation inference rather than conflict recording.

The generator writes NDJSON to stdout and prints a row-count summary to stderr:

- `mutate` exercises scalar boundaries, nested objects, field derivation, name collisions, and event repair paths.
- `rejects` emits valid JSON with invalid envelope fields to verify per-event rejection.
- `pin` exercises `BIGINT`, `DOUBLE`, `TIMESTAMP`, `BOOLEAN`, and `VARCHAR` inference thresholds and all-null deferral.

Use `--profile syslog` or `--profile trawld` with `--phase mutate` to shape payloads for those producers (no other phase accepts `--profile`). Posting either file over HTTP still records `_producer=http`. The [profile fuzz tests](https://github.com/jakub/trawl/blob/main/crates/trawl-server/tests/profile_fuzz.rs) exercise each payload through its native producer entry point.

A Vector `file` source can forward generated NDJSON to a test HTTP sink:

```toml
[sources.trawl_fuzz]
type = "file"
include = ["/tmp/trawl-fuzz.ndjson"]
read_from = "beginning"
framing.method = "newline_delimited"
decoding.codec = "json"
```

Configure TLS and bearer authentication for the sink using [Vector on Linux](/getting-started/vector-integration/). Verify accepted ingest counts, stored Parquet rows, and catalog conflict records rather than relying on HTTP 200 responses alone.
