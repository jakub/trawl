---
title: Run a full-app experiment
description: Exercise real Trawl daemons, authentication, ingestion, and Chromium in disposable infrastructure.
---

`bin/app-experiment` builds the current checkout, creates an isolated Trawl deployment, sends seeded synthetic logs, and verifies end-to-end behavior through both Chromium and the HTTP API. It manages its own PostgreSQL container, API keys, TLS certificates, daemons, and browser without touching any existing server or development database.

## Run the default scenario

Run the script from the worktree containing the change you want to verify:

```bash
bin/app-experiment --seed 42 --events 1000 --rate 200
```

The runner prints an artifact directory and browser URL, then verifies sign-in, queries, HTTP ingest, live streaming, compaction, and restart recovery. A passing run exits `0` and writes `status: passed` to its `report.json` with every cleanup flag set to `true`. A printed browser URL alone confirms only that startup succeeded.

See `bin/app-experiment --help` and the [experiment runbook](https://github.com/jakub/trawl/blob/main/scripts/app-experiment/README.md) for prerequisites, flags, and cleanup ownership checks.

Use a disk-backed Cargo build cache. If you set `CARGO_TARGET_DIR`, keep the same path across preparation and subsequent runs, and assign separate target directories to concurrent worktrees. `--skip-build` reuses a prepared build only while its preparation manifest matches and rejects stale artifacts.

## Keep the browser open

To inspect the live application manually after automated checks succeed, add `--hold-seconds`:

```bash
bin/app-experiment --seed 42 --events 1000 --rate 200 --hold-seconds 600
```

The hold begins only after the full scenario passes (including the restart check) and exits automatically when the timer expires. Open the printed URL and sign in using the API key in that run's `private/browser-key` file. Keep the runner supervised until the hold finishes.

Sending Ctrl+C or `SIGTERM` during the hold triggers cleanup, exits `1`, and writes `status: interrupted` even if every automated check passed. Wait for the hold timer to expire when you need a `passed` exit-`0` report. Exclude the run's temporary credentials from screenshots and published evidence.

## Capture visual evidence

Use a supervised hold to inspect modified pages and capture screenshots in both light and dark themes. Record the source commit, viewport dimensions, seed parameters, and UI state alongside every capture. For before-and-after comparisons, run the experiment in separate worktrees for each revision with identical seed and viewport settings. Review visual changes explicitly because the default scenario tests browser interactions without pixel-diffing screenshots.

## Extend the scenario

The default scenario does not cover Vector, native syslog, retention eviction, scheduled reports, repin, or backup and restore. Add a targeted scenario with explicit assertions when modifying those subsystems, and never treat debug-build timings as release performance benchmarks.

After an unclean stop, follow the ownership checks in the experiment runbook before killing processes or removing artifacts because an old PID in a stale report may have been reused. Copy any evidence you cite out of a temporary worktree before deleting that worktree.
