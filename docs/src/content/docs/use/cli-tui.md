---
title: Use the CLI and TUI
description: Run one-shot queries from scripts and investigate interactively in the terminal UI.
---

Both `trawl` subcommands and the interactive terminal UI read `~/.config/trawl/config.toml`. Configure a server profile in [Connect to a server](/start/connect/) first, and pass `--profile` explicitly whenever you work with more than one server.

## Run a one-shot query

Pass a quoted query string to `trawl query` against a configured profile (replace `nginx` with a service in your environment):

```bash
trawl --profile lab query 'service=nginx last=15m | head 20'
```

The command prints up to 20 rows followed by a footer showing the returned count, such as `3 row(s)`. The `lab` profile must already exist in `~/.config/trawl/config.toml`.

## Choose the output format

When you omit `--format`, `trawl query` prints a human-readable table to a terminal and switches to newline-delimited JSON when stdout is piped. Set `--format` explicitly in scripts so output stays predictable:

```bash
trawl --profile lab query --format json \
  'service=nginx last=15m | stats count() as events by host' | jq .
```

This outputs one JSON object per host. A failed command exits non-zero and writes its error message to stderr, so check the exit status in scripts and keep stderr separate from stdout. Writing Parquet requires `--output` because binary Parquet cannot stream to a terminal. See [output formats](/reference/cli/#output-formats) for CSV and Parquet flags.

## Validate a query and list fields

Check a query's syntax and semantics before scanning data, or inspect the fields recorded for a service:

```bash
trawl --profile lab validate 'service=nginx last=15m | stats count() by host'
trawl --profile lab schema fields --service nginx
```

The first command prints `valid` if the query parses and passes semantic checks. The second prints a table with one row per field, including `type` and `last_seen`. Because `validate` never scans stored events, `trawld` can still reject the actual run for missing permissions or resource limits. Running `schema` requires the `schema_read` permission.

## Investigate in the TUI

Run `trawl` with a profile and no subcommand to open the interactive terminal UI:

```bash
trawl --profile lab
```

These shortcuts cover the core workflow (press `F1` inside the TUI for the full list):

| Key | Action |
| --- | --- |
| `F1` | Toggle help |
| `Shift+Enter`, `Ctrl+Enter`, or `F5` | Run the query |
| `Alt+1` to `Alt+4` | Switch between Query, History, Schema, and Saved tabs |
| `Ctrl+S` | Save the query |
| `F9` | Toggle live tail |
| `Ctrl+Q` | Quit |

Keystrokes go to whichever pane currently has focus, so press `Esc` to close an open overlay or panel before sending shortcuts to the results pane. You can customize mouse support, theme, and timezone display under `[ui]` in [client configuration](/reference/configuration/#ui). By default, both the TUI and `trawl query` render timestamps in the local timezone of the machine running `trawl`, using each instant's own offset, regardless of the timezone configured on the `trawld` host.

## Separate draft edits from loaded results

Changing text in the TUI query editor never alters the rows already on screen. Run the query and wait for it to complete to refresh the table.

In live tail mode, the view updates continuously as events arrive and retains at most `tail.max_events` rows (1000 by default), dropping the oldest entries first. Use a bounded query when you need a repeatable window, [exports](/use/sharing-export/) when you need a portable file, and [saved queries](/use/saved-reports/) for checks you run repeatedly.

## Drive the TUI from a script

For automated checks or reproducible terminal workflows, start the TUI with a Unix domain socket inside a private directory:

```bash
trawl --profile lab --driver /path/to/private/session.sock
```

Passing `--driver` without a path defaults to `~/.config/trawl/driver.sock`. Because startup deletes any existing file at that socket path, always use a private path and never point at another user's socket.

Once running, `trawl driver --socket <path>` accepts `status`, `get-results`, `query`, `set-query`, `key`, `keys`, `capture`, and `quit`. The `capture` subcommand dumps the rendered terminal screen as plain text. If `query` times out, the driver stopped waiting but the query may still be running inside the TUI, so check `status` before retrying. See [driver mode](/reference/cli/#driver-mode) for every flag and subcommand.
