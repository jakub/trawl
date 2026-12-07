---
title: Event contract
description: Declared envelope fields, derivation rules, repair codes, and rejection reasons for ingested events.
---

Every accepted event passes through a single canonicalizer in `trawld`. HTTP ingest, the syslog listener, and internal telemetry each select a producer profile and share the rules on this page.

## Declared fields

The event envelope defines ten declared fields. A declared field is not required on every event. When a query combines records with different fields, any missing column reads as `NULL`.

| Field | Stored type | Set by | Description |
|-------|-------------|--------|-------------|
| `_time` | `TIMESTAMP` | Derivation | Event instant, derived from configured sources or arrival time. |
| `_ingested` | `TIMESTAMP` | `trawld` | Arrival instant. A sender cannot set this field. |
| `_raw` | `VARCHAR` | `trawld` or sender proposal | Raw event text, up to the 65,536-character value cap. |
| `_repairs` | `VARCHAR` | `trawld` | Comma-separated repair codes. Omitted on clean events. |
| `_severity` | `SEVERITY` over `BIGINT` | Derivation | OpenTelemetry severity number from 1 to 24. Omitted when no source maps. |
| `_producer` | `VARCHAR` | `trawld` | Ingest path: `http`, `syslog`, or `trawld`. |
| `env` | `VARCHAR` | Sender or profile | Environment name, validated against the configured allowlist. |
| `service` | `VARCHAR` | Sender or profile | Service name. `trawld` rejects HTTP events without a valid service name. |
| `host` | `VARCHAR` | Sender or profile | Origin host. |
| `message` | `VARCHAR` | Sender or profile | Sender message, when provided. |

`env`, `service`, `host`, and `message` are sender-asserted fields. A producer profile that proves its own identity overrides a conflicting payload value. HTTP ingest fills `host` from a non-relay peer IP when the payload omits it. The syslog and telemetry profiles omit `host` when no direct sender address exists. The canonicalizer never generates a `message`.

The underscore namespace belongs to Trawl. Sender fields such as `timestamp`, `severity`, and `level` remain ordinary fields after derivation and do not act as query aliases.

## Names and original values

`trawld` normalizes every incoming field name and value according to these rules:

| Rule | Behavior |
|------|----------|
| Case | `trawld` folds field names to ASCII lowercase (`field.name_case_folded`). |
| Case collision | The exact lowercase name wins, otherwise the ASCII-lexicographically first variant wins. `trawld` drops the loser (`field.name_case_collision`). |
| Name length | `trawld` drops any field whose name exceeds 255 bytes (`field.name_too_long`). |
| Nested values | `trawld` serializes JSON objects and arrays as JSON text. |
| Reserved prefix | `trawld` strips leading underscores so `_HOSTNAME` becomes `hostname` and `__name__` becomes `name__` (`field.reserved_prefix`). |
| All-underscore name | Names such as `_` or `___` have no remainder, so `trawld` drops the field (`field.name_empty`). |
| Stamp name | `_ingested`, `_repairs`, `_producer`, and `_trawl_wal_file` (after case folding) record `field.stamp_claimed` instead of `field.reserved_prefix`. |
| Stripped name collision | If the stripped name already exists on the event, `trawld` drops the stripped field (`field.reserved_prefix_collision`). |
| Value cap | `trawld` truncates every stored string value, including `_raw`, to 65,536 Unicode characters (`field.truncated`). |

For nested values, `trawld` enforces the 65,536-character cap on the serialized JSON text, which can leave invalid JSON if truncated. Time and severity derivation always inspect the full value before truncation. Each truncated event records `field.truncated`, and its ingest preview lineage lists every truncated field.

A dropped field remains searchable in the `_raw` JSON that `trawld` captures, up to the value cap. Past that cap, dropped values are not recoverable. If a sender supplies its own string `_raw`, that string replaces the capture that `trawld` generates and may not include dropped fields.

The reserved-prefix rule has two exceptions:

- `_time` is a timestamp proposal that time derivation reads and consumes.
- `_raw` is a raw-text proposal accepted from HTTP and syslog producers. `trawld` stores a proposed string `_raw` verbatim up to the cap. Otherwise, `trawld` serializes the original event before repair and case folding, which internal telemetry always receives.

A sender cannot forge any other underscore-prefixed field. An incoming `_severity` strips to `severity` with `field.reserved_prefix`, and severity derivation reads it when `severity` is in `[ingest] severity_from` (the default). An incoming stamp name such as `_producer` strips to `producer` with `field.stamp_claimed` while `trawld` writes the real stamp. If the event already contains the bare name, `trawld` drops the stripped field and records `field.reserved_prefix_collision`.

`env` and `service` must satisfy these character and length bounds:

| Field | Charset | Bounds |
|-------|---------|--------|
| `env` | `[a-z0-9_-]` | 1 to 32 characters. `wal` and `scheduled` are reserved. |
| `service` | ASCII letters, digits, `.`, `_`, `-` | 1 to 128 bytes. Cannot start with `.`. |

`trawld` writes validated `env` and `service` values verbatim into storage paths, so `api.v2` and `api_v2` stay distinct.

## Producer profiles

| Producer | Identity asserted by profile | Fixed derivation sources |
|----------|------------------------------|--------------------------|
| `http` | None. The sender supplies `env`, `service`, and `host`, and `trawld` uses a non-relay peer IP to fill a missing `host`. | None |
| `syslog` | Configured `env`. `service` from source-IP mapping, a valid `APP-NAME`, or `default_service`. `host` from the frame or peer IP. | `syslog_severity` (syslog dialect), then `syslog_timestamp` |
| `trawld` | Configured `env`, service `trawld`, and the resolved hostname when available. | None |

A profile-asserted value overrides a conflicting payload value. `trawld` keeps the displaced value in `_raw` and records `field.producer_asserted`. An identical value or a JSON `null` does not count as a conflict.

When an HTTP event arrives without `host` behind a configured trusted relay, `trawld` rejects the event instead of attributing it to the relay. Because syslog and internal telemetry cannot ask a sender to resend, those profiles keep the event without `host` and record `host.omitted`. `trawld` counts unexpected profile rejections in `trawl_ingest_profile_reject_total`.

## Time derivation

The default source order is `_time`, `timestamp`, and `@timestamp`. Fixed profile sources run before configured sources, and a duplicate entry in configuration cannot replace a fixed source.

| Rule | Behavior |
|------|----------|
| Selection | The first present source wins, even if it does not parse. |
| No source present | `trawld` uses arrival time and records `time.from_ingest`. |
| Unparseable first value | `trawld` uses arrival time and records `time.unparseable`. An explicit `null` counts as present and does not fall through to later sources. |
| Consumption | `trawld` consumes only `_time`. All bare source fields remain on the event. |
| Normalization | `trawld` stores `_time` as RFC 3339 UTC with microsecond precision. |
| Plausibility | `trawld` keeps a parseable timestamp more than 10 years before arrival and records `time.out_of_range`. |
| Ahead of arrival | `trawld` replaces a timestamp more than 15 minutes after arrival with arrival time and records `time.ahead_of_arrival`. Timestamps up to 15 minutes ahead are kept. |

When an unparseable or future timestamp comes from a bare field such as `timestamp`, `trawld` leaves the sender's value in that field. When it comes from `_time`, `trawld` consumes the proposal and keeps no separate copy outside `_raw`. If the sender also supplied `_raw`, that string may not contain the original `_time` value.

`trawld` accepts these string timestamp formats:

| Format | Example |
|--------|---------|
| RFC 3339 | `2026-02-15T06:30:00.123456Z` |
| ISO basic offset | `2026-02-15T06:30:00+0530`, `2026-02-15T06:30:00+02` |
| Offset-less date-time (read as UTC) | `2026-02-15 06:30:00`, `2026/02/15 06:30` |
| Date only (read as midnight UTC) | `2026-02-15`, `2026/02/15` |

A `T` or space separates date and time, and seconds and fractional seconds are optional. Numbers and nested JSON values are not accepted as event timestamps.

### Syslog timestamps

An RFC 3164 timestamp without an offset, such as `Oct  2 14:00:05` or `Oct  2 2026 14:00:05`, represents wall-clock time. The syslog listener resolves it using the first configured timezone: the peer's entry in `[syslog] sender_timezones`, otherwise `[syslog] default_timezone`, otherwise UTC. It never uses the host timezone of `trawld`. See [`[syslog]`](/reference/configuration/#syslog).

For a timestamp without a year, the listener evaluates the previous, current, and next calendar years and selects the wall-clock date closest to arrival time in the peer's timezone. Invalid calendar dates, such as Feb 29 in a non-leap year, are skipped. Exact ties resolve to the past. If no valid date exists, standard time derivation handles the missing timestamp.

Daylight-saving transitions resolve the local wall-clock instant as follows:

- A wall time that occurs once maps to that instant.
- A wall time that occurs twice during a fall-back overlap maps to the instant closer to arrival. Exact ties resolve to the earlier instant.
- A wall time that does not exist during a spring-forward gap produces no `syslog_timestamp`. Standard derivation then applies, falling back to arrival time with `time.from_ingest` if no other source exists. The frame's PRI, host, and app fields are kept.

An explicit wire offset always takes precedence over configured timezones. RFC 5424 timestamps and RFC 3339 timestamps inside RFC 3164 frames keep their own offset. The listener ignores timezone abbreviations in the frame such as `UTC` or `CET`. An RFC 5424 timestamp without an offset fails to parse, and the listener discards the entire frame header.

`syslog_timestamp_zone` records the timezone used for a zone-less timestamp. See [Syslog listener fields](#syslog-listener-fields).

## Severity derivation

The default source order is `severity`, `severity_text`, and `level`.

| Rule | Behavior |
|------|----------|
| Selection | The first source that maps to a severity wins. |
| Unmappable source | Derivation falls through to the next source in order. |
| No source maps | `_severity` is omitted. Omitting `_severity` is not a repair. |
| Numerals | Read on the OpenTelemetry 1 to 24 ladder unless the source sets `dialect = "syslog"`, which reads 0 to 7 inverted. |
| Words | Read through the standard token vocabulary regardless of dialect. |
| Sources | Every source field stays on the event under its original name. |

Because a numeric range alone cannot identify a sender's dialect, configure `dialect = "syslog"` on HTTP sources that send raw syslog PRI numbers. The syslog profile automatically sets `dialect = "syslog"` for `syslog_severity`, keeping the raw number in `syslog_severity` while mapping `_severity`. See the [DSL reference](/reference/dsl/) for the full severity vocabulary.

Changes to `[ingest] severity_from` or `[ingest] time_from` apply only to newly ingested events and do not rewrite stored records. Use `sev()` at query time or a field repin to reinterpret stored values.

## Conformance outcomes

Trawl uses four distinct terms to describe how ingest and storage handle data issues:

| Outcome | Scope | What survives |
|---------|-------|---------------|
| Reject | Whole event, at ingest | Nothing is stored. The response returns a typed rejection reason. |
| Repair | Whole event, at ingest | The event is stored with one or more codes in `_repairs`. |
| Drop | Single field, at ingest | The rest of the event is stored. The dropped field stays in `_raw`. |
| Shelve | Single value, at conform time | The typed column stores `NULL`, `_raw` keeps the original text, `trawld` records a catalog conflict, and a repin can restore the value. |

Shelving is a catalog event rather than an ingest repair and does not add a code to `_repairs`. See [catalog conformance](/architecture/catalog/).

## Repair codes

`_repairs` lists each applied code once, separated by commas. Normal derivation is not a repair. Repair metrics use the same code names.

A `routine` repair fills a missing value or normalizes a field name without data loss and requires no action. An `actionable` repair signals a sender issue worth inspecting.

| Code | Class | What happened |
|------|-------|---------------|
| `host.from_peer` | routine | `trawld` filled a missing `host` from the non-relay peer IP. |
| `host.omitted` | routine | The producer profile stored the event without `host` because no direct sender address was available. |
| `env.defaulted` | routine | `trawld` filled a missing `env` from `[ingest] default_env`. |
| `service.from_profile` | actionable | The producer profile fell back to its default `service` because the frame service was invalid. |
| `time.from_ingest` | routine | No configured time source was present, so `trawld` used arrival time. |
| `time.unparseable` | actionable | The first present time source failed to parse, so `trawld` used arrival time. |
| `time.out_of_range` | actionable | `trawld` kept a parseable event time that was more than 10 years before arrival. |
| `time.ahead_of_arrival` | actionable | `trawld` replaced an event time more than 15 minutes after arrival with arrival time. |
| `field.truncated` | actionable | `trawld` truncated a stored string value (including `_raw`) at 65,536 characters. |
| `field.reserved_prefix` | routine | `trawld` stripped a leading underscore run from an incoming field name. |
| `field.name_empty` | actionable | `trawld` dropped a field whose name contained only underscores. |
| `field.stamp_claimed` | actionable | A sender supplied a reserved stamp name. `trawld` stripped it to the bare name, or dropped it if that bare name already existed. |
| `field.reserved_prefix_collision` | actionable | `trawld` dropped a stripped field name because the bare name already existed on the event. |
| `field.name_too_long` | actionable | `trawld` dropped a field whose name exceeded 255 bytes. |
| `field.name_case_folded` | routine | `trawld` folded a field name to ASCII lowercase. |
| `field.name_case_collision` | actionable | Two field names differed only by ASCII case, so `trawld` dropped the losing variant. |
| `field.producer_asserted` | actionable | The producer profile overrode a conflicting payload value for `env`, `service`, or `host`. |

## Rejection reasons

`trawld` rejects an event rather than guessing `env` or `service`. Each reason code is also used as its Prometheus metric label value.

| Reason | Cause |
|--------|-------|
| `missing_service` | Event omits `service`. |
| `service_not_string` | `service` is present but is not a JSON string. |
| `empty_service` | `service` is an empty string. |
| `service_too_long` | `service` exceeds 128 bytes. |
| `invalid_chars` | `service` fails the service charset or starts with `.`. |
| `invalid_env` | `env` is not a string or fails the `env` charset. |
| `env_not_allowed` | `env` is syntactically valid but is not in the effective allowlist. |
| `host_missing_from_relay` | `host` is missing and the peer IP is a configured trusted relay. |
| `not_object` | Event payload is not a JSON object. |
| `invalid_json` | Request body is not valid JSON. |
| `wal_failure` | Write-ahead log write failed. |
| `hot_buffer_full` | Hot buffer lacked capacity for the request (`503`). See [hot-buffer admission](/architecture/data-flow/#hot-buffer-admission). |
| `ingest_batch_too_large` | Request exceeded the hot-buffer limit for external producers (`413`). |

`hot_buffer_full` and `ingest_batch_too_large` reject the entire request rather than a single event and count every valid event in that request. Per-event rejections within the same batch keep their individual reasons.

A single batch can contain both accepted and rejected events. The [ingest response](/reference/api/query-ingest/#ingest-events) returns both counts and per-event errors.

## Syslog listener fields

The syslog listener adds parsed header metadata as ordinary fields. The syslog profile's fixed derivation sources read `syslog_severity` and `syslog_timestamp`.

| Column | Value | Present when |
|--------|-------|--------------|
| `syslog_severity` | Raw PRI severity number, 0 to 7. | Frame includes a PRI. |
| `syslog_timestamp` | Frame timestamp as RFC 3339 UTC with microsecond precision. | Frame includes a timestamp that resolves to an instant. Wall times in a daylight-saving gap are omitted. |
| `syslog_timestamp_zone` | Timezone used for a zone-less RFC 3164 timestamp (`UTC`, fixed offset such as `+05:30`, or configured IANA name). | Frame includes a zone-less timestamp, including one in a daylight-saving gap. |
| `syslog_facility` | Facility name, such as `local0`. | Facility is known. |
| `syslog_pid` | Frame `PROCID`. | Frame includes a `PROCID`. |
| `syslog_msgid` | Frame `MSGID`. | Frame includes a `MSGID`. |
| `syslog_source_ip` | Peer IP address. | Always. |
| `sd_<id>_<param>` | RFC 5424 structured-data parameter. | Frame includes structured data. |

`syslog_timestamp_zone` is an annotation rather than a repair. Because `trawld` does not alter the sender's timestamp text, this field does not add a code to `_repairs`. Timezone configuration changes apply only to new events, and this column records the timezone applied to each stored event.

Structured data is capped at 32 elements and 128 total parameters. Parameter keys keep their incoming form before passing through standard field-name normalization. `_raw` stores the pre-parse wire line, and `env` comes from `[ingest] default_env`. If `APP-NAME` fails the service charset, `trawld` stores `[syslog] default_service` and records `service.from_profile`.
