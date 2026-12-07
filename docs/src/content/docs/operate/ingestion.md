---
title: Collect logs
description: Connect HTTP senders, syslog appliances, and Vector collectors to trawld, preview event parsing, and verify delivery.
---

`trawld` accepts events over HTTPS at `POST /api/v1/ingest` and, when enabled, on a native syslog listener. Every event passes through the same canonicalizer defined in the [event contract](/reference/events/).

## Choose a collection path

| Source | Collection path | Where to start |
| --- | --- | --- |
| Linux hosts, Docker containers, journald, `/var/log`, and UniFi syslog | Vector agent posting gzip batches to `POST /api/v1/ingest` | [Collect logs with Vector on Linux](/getting-started/vector-integration/) |
| Network appliances and firewalls emitting RFC 3164 or RFC 5424 syslog | Direct UDP or TCP syslog to `trawld` | [Receive syslog](#receive-syslog) |
| Custom services, scripts, or other log shippers | Direct HTTPS requests to `POST /api/v1/ingest` | [Send events over HTTP](#send-events-over-http) |

## Send events over HTTP

To send events directly to `trawld`, you need two things:

- A service key whose role includes `trawl:ingest`, created in [Create roles and keys](/operate/access/#create-roles-and-keys), stored in a `vector.curl` config file as shown in [Keep a key in a curl config file](/operate/access/#keep-a-key-in-a-curl-config-file). That file also pins the CA for `trawld`'s certificate.
- The `trawld` HTTPS address. Always send ingest traffic to `trawld`, not `trawl-web`. `trawl-web` returns `404` on `/api/v1/ingest`.

1. Write a test batch as a JSON array or newline-delimited JSON (NDJSON). Each event requires `service`, and `env` must appear in `[ingest] envs` (`["prod"]` by default):

   ```bash
   printf '[{"service":"ingest-check","host":"app1.example.com","env":"prod","level":"info","timestamp":"%s","message":"connection check"}]\n' \
     "$(date -u +%Y-%m-%dT%H:%M:%SZ)" > events.json
   ```

   Using the current UTC timestamp ensures that the `last=1d` query in step 3 finds the event. `trawld` stores older timestamps as sent, which can fall outside a one-day search window.

2. Post the batch to `trawld`:

   ```bash
   curl --fail-with-body --config "$PWD/vector.curl" \
     -H 'Content-Type: application/json' --data-binary @events.json \
     https://localhost:5514/api/v1/ingest
   ```

   This example uses `localhost` for a local `trawld` host or port-forward with `trawld`'s generated certificate. For a certificate issued to your server's hostname, use that hostname instead, such as `https://trawl.example.com:5514`.

   A fully accepted batch returns `200` with `{"accepted":1}`. When individual events fail validation, `trawld` still stores every valid event in the batch and returns `200` with a `rejected` count and an `errors` array listing each event's `index`, `reason` code from [Rejection reasons](/reference/events/#rejection-reasons), and `message`.

   :::note
   Senders that inspect only the HTTP status code, including Vector, treat a partial `200` response as a successful delivery. Monitor `trawl_ingest_events_rejected_total` to catch per-event rejections.
   :::

3. Query the event back to confirm that it is visible:

   ```bash
   trawl -p prod query 'service=ingest-check host=app1.example.com last=1d | head 10'
   ```

   You should see one row with `_producer` set to `http`, `_severity` derived from `level`, and no `_repairs`.

### Envelope fields and request limits

`trawld` validates and derives envelope fields using these rules:

| Field | Behavior |
| --- | --- |
| `service` | Required. `trawld` rejects the event if `service` is missing, empty, or contains characters outside the allowed charset. |
| `env` | Defaults to `[ingest] default_env` with repair `env.defaulted` when missing. `trawld` rejects values outside `[ingest] envs`. |
| `host` | Defaults to the peer IP with repair `host.from_peer` when missing. `trawld` rejects a missing `host` from peers in `[ingest] trusted_relays`. |
| `_time` | Reads `[ingest] time_from` (`_time`, `timestamp`, `@timestamp` by default) and uses the first present value. Falls back to arrival time if missing (`time.from_ingest`), unparseable (`time.unparseable`), or more than 15 minutes in the future (`time.ahead_of_arrival`). |
| `_severity` | Reads `severity`, `severity_text`, and `level`, using the first mappable value. Leaves `_severity` absent if none maps. |

HTTP requests are subject to three limits:

- **Body size:** `[ingest] max_body_bytes` defaults to 16 MiB. `trawld` accepts `Content-Encoding: gzip`, and the decoded payload must also fit the limit or `trawld` returns `413`.
- **String length:** `trawld` truncates any string value longer than 65,536 characters and records `field.truncated`. See [Names and original values](/reference/events/#names-and-original-values).
- **Rate limit:** Each API key gets `[server.rate_limit] ingest_rpm` requests per minute on `/api/v1/ingest` (1,000 by default).

### Find senders that repair events

Every repair code belongs to one of two classes in the [repair codes table](/reference/events/#repair-codes):

- **Routine repairs** fill missing defaults or normalize names without losing data, such as `env.defaulted` or `time.from_ingest`. They require no action.
- **Actionable repairs** flag input you should inspect, such as `time.unparseable` or `field.truncated`.

`trawld` writes one `ingest_complete` telemetry event for every finalized ingest request, recording `key_id`, `user`, and repair counts by class and code. To total repairs per key over the last hour, run:

```bash
trawl -p prod query 'service=trawld _producer=trawld event_type=ingest_complete repairs>0 last=1h | stats sum(repairs_routine), sum(repairs_actionable) by key_id, user'
```

Any request with at least one actionable repair also emits an `ingest_repairs` warning log. Routine repairs emit no warning. See [Ingest repairs needing inspection](/operate/operational-alerts/#ingest-repairs-needing-inspection) to investigate warnings. The warning is bounded only by the per-key `[server.rate_limit] ingest_rpm` rate limit (one warning per request while rate limiting is active). Setting `ingest_rpm = 0` or adding a role override disables or raises that bound.

### Keep each batch under the admission ceiling

`trawld` reserves hot-buffer capacity for an entire HTTP request before writing any event from it. A single request may consume at most 15/16 of `[ingest] hot_buffer_max_events` (93,750 events by default) and 15/16 of `hot_buffer_max_bytes` (98,304,000 bytes of canonical NDJSON by default, measured after gzip decoding).

- **Keep batches well below both ceilings.** An oversized request returns `413` (`ingest_batch_too_large`) and can never succeed. Vector drops `413` responses without retrying. The shipped Vector configuration caps batches at 1 MB.
- **Scale sender batches with hot-buffer caps.** If you lower `hot_buffer_max_events` or `hot_buffer_max_bytes`, lower your sender batch sizes at the same time.
- **Retry `503 hot_buffer_full` responses.** `trawld` writes nothing from a rejected admission, so retrying does not duplicate events. Wait for the `Retry-After` interval, which matches the compaction interval in seconds.

If `503` responses persist for minutes, compaction is not draining fast enough. See [Ingest admission refusing](/operate/operational-alerts/#ingest-admission-refusing).

## Ingest preview

Before you enable a new HTTP sender, run `trawl preview-ingest` on a sample payload to see how `trawld` canonicalizes or rejects each event without storing anything:

```bash
trawl -p ops preview-ingest capture.ndjson
```

Use a profile whose key has `trawl:server_manage` (the `trawl-operator` role), not a collector's `trawl:ingest` key, because the preview report exposes server ingest settings (`envs`, `trusted_relays`, `time_from`, and `severity_from`). To capture a realistic sample from a Vector host, see [Preview a sample](/getting-started/vector-integration/#preview-a-sample).

For each event in input order, `POST /api/v1/ingest/preview` runs the HTTP parse and canonicalization pipeline and reports one of two outcomes:

- **Accepted:** the canonical event `trawld` would store, its repair codes, and its derivation lineage (which field supplied `_time` and `_severity`, plus any renamed, dropped, truncated, or stringified fields).
- **Rejected:** the exact `reason` and `message` that live ingest returns for that event, including invalid JSON lines or non-object array elements.

If your events omit `host`, pass the IP address that `trawld` sees for the collector (after any NAT) so `trusted_relays` and `host.from_peer` behave as they will in production:

```bash
trawl -p ops preview-ingest capture.ndjson --peer-ip 192.0.2.10
```

Without `--peer-ip`, `trawld` evaluates missing `host` fields against the documentation placeholder `192.0.2.1` and marks those rows as sender-dependent. The shipped Vector configuration always sets `host`, so Vector samples do not require `--peer-ip`.

Two operational bounds apply:

- **Sample limits:** The preview accepts uncompressed NDJSON or JSON arrays up to 500 events and `[server] max_request_body_bytes` (128 KiB by default), counts against `[server.rate_limit] default_rpm`, and covers HTTP ingest only (syslog uses a separate parser).
- **No side effects:** Previewing writes no WAL, reserves no hot-buffer space, changes no ingest metrics, and adds `Cache-Control: no-store` to every response.

:::note
A clean preview verifies canonicalization only. It does not guarantee hot-buffer capacity, validate the collector's API key, catch type conflicts with the [field catalog](/operate/catalog/) during compaction, or prove network delivery. After enabling the sender, verify live arrival with [Prove the first event arrived](/getting-started/vector-integration/#prove-the-first-event-arrived).
:::

For complete request headers, status codes, validation order, and CLI flags, see the [Query, stream, and ingest API reference](/reference/api/query-ingest/) and [Preview ingest mode](/reference/cli/#preview-ingest-mode).

## Receive syslog

Network appliances such as firewalls can send syslog directly to `trawld`'s native listener. `trawld` parses the syslog frame headers and leaves vendor-specific text, such as rule names, in `message`.

This procedure connects one appliance and proves that its first event arrived, using the same verification pattern as [Prove the first event arrived](/getting-started/vector-integration/#prove-the-first-event-arrived).

1. Enable the listener in `/etc/trawl/trawld.toml`. Set `allow_cidrs` to the appliance's address, map that address to a service name in `source_service_map`, and set `default_timezone` to the appliance's clock zone:

   <!-- proof:syslog-config -->
   ```toml
   [syslog]
   enabled = true
   udp_addr = "0.0.0.0:1514"
   tcp_addr = "0.0.0.0:1514"
   allow_cidrs = ["192.0.2.1/32"]
   default_service = "syslog"
   default_timezone = "UTC"

   [syslog.source_service_map]
   "192.0.2.1" = "firewall"
   ```

   Many appliances send RFC 3164 timestamps in local time without a timezone offset. `trawld` interprets offset-free timestamps in `default_timezone` (or UTC when unset), never in the `trawld` host's local zone. Set `default_timezone` to an IANA zone such as `"Europe/Warsaw"`, or use `[syslog.sender_timezones]` for per-peer overrides. An explicit offset on the wire always takes precedence.

   :::caution
   `allow_cidrs` is not authentication. The syslog listener has no TLS and no API keys, and UDP senders can spoof source addresses. Leaving `allow_cidrs` empty accepts every peer. Keep `allow_cidrs` restricted to your appliance addresses and firewall port 1514 to trusted networks.
   :::

   Do not enable both `trawld`'s syslog listener and Vector's `unifi-syslog.toml` drop-in on the same host and port (both default to port 1514).

2. Restart `trawld`. On Kubernetes with Helm, set `config.syslog.enabled: true` and `service.syslog.enabled: true` to expose the listener ports.

3. On the `trawld` host, set the appliance's IP address and record the current UTC timestamp:

   <!-- proof:syslog-vars -->
   ```bash
   DEVICE=192.0.2.1
   T0="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
   ```

4. If UFW is active on the `trawld` host, allow syslog traffic from the appliance:

   <!-- proof:syslog-firewall-allow -->
   ```bash
   sudo ufw allow proto udp from "$DEVICE" to any port 1514
   ```

   If the appliance sends syslog over TCP, add a matching `proto tcp` rule.

5. In the appliance's remote syslog settings, point it at the `trawld` host on port 1514 and trigger a test message (or generate traffic that a firewall rule logs).

6. Query for the appliance's events:

   <!-- proof:syslog-check -->
   ```bash
   trawl -p prod query "service=firewall _producer=syslog syslog_source_ip=$DEVICE last=1d _ingested>=\"$T0\" | head 20 | table _time, _ingested, _producer, env, service, host, syslog_source_ip, syslog_severity, syslog_timestamp, syslog_facility, message"
   ```

   The check passes when at least one row returns. `last=1d` bounds the partition scan, and `_ingested>="$T0"` proves the event arrived after step 3. You should see `_producer` set to `syslog`, `env` set to `[ingest] default_env`, `host` from the syslog frame, and parsed `syslog_severity`, `syslog_timestamp`, and `syslog_facility` columns.

   A sender listed in `source_service_map` always receives that mapped service name regardless of its `APP-NAME`. An unmapped `APP-NAME` that violates the service charset falls back to `default_service` with repair `service.from_profile`. See the [`[syslog]` configuration reference](/reference/configuration/#syslog) for all options.

### Syslog delivery under load

When the hot buffer is full, the syslog batcher retains its pending events in arrival order and stops reading from the listener queue until compaction frees space.

- **TCP slows the sender without dropping:** The listener stops reading the socket so kernel TCP flow control applies backpressure while keeping the connection open. `tcp_idle_timeout_secs` counts only idle time waiting for data from the sender, not time spent waiting for queue space.
- **UDP drops excess datagrams:** Because UDP has no flow control, datagrams that arrive while the queue is full are dropped and counted in `trawl_syslog_events_dropped_total`. The `reason` label is `backpressure` when the batcher is waiting for hot-buffer space, or `queue_full` when the batcher is lagging behind intake.
- **Oversized events are dropped immediately:** A single event larger than the syslog share of the hot buffer cannot be admitted. `trawld` drops it and increments `trawl_hot_buffer_admission_refusals_total{producer="syslog"}` with `kind="oversized"`.
- **Shutdown flushes once:** During shutdown, the batcher attempts one final write. Any pending events that still do not fit are dropped with `reason="backpressure"`. Any TCP frame still queued at shutdown is dropped in `trawl_syslog_events_dropped_total` using the same `backpressure` or `queue_full` rule.

## Map a raw syslog severity sent over HTTP

If a collector forwards numeric syslog PRI severities (`0` to `7`) over HTTP, declare the `syslog` dialect in `trawld.toml`. Otherwise, `trawld` interprets bare integers as OpenTelemetry severity numbers (`1` to `24`). Place the entry before any other severity field the collector sends:

```toml
[ingest]
severity_from = [{ field = "syslog_severity", dialect = "syslog" }, "severity", "severity_text", "level"]
```

Restart `trawld` to apply the change to new events. The first mappable source wins, `syslog_severity` remains stored as sent, and `_producer` remains `http`.

## Confirm delivery over time

Use the [operational alert pack](/operate/operational-alerts/) to distinguish WAL failures, HTTP rejections, and backpressure. When an upload outcome is uncertain, `trawld` may already have durable bytes on disk. Keep sender copies and reconcile accepted counts before resending.

- **Watch `/metrics` counters:** Monitor `trawl_ingest_events_total`, `trawl_ingest_events_rejected_total{reason}`, `trawl_ingest_repairs_total{code,service}`, and `trawl_severity_unmapped_total{service}`. Unmappable severities increment the unmapped counter without recording a repair.
- **Audit active repairs:** Run a quick breakdown by service and repair code:

  ```bash
  trawl -p prod query 'last=1h | stats count() by service, _repairs'
  ```

- **Check collector buffers and retry state:** Remember that a `200` response containing `rejected` events still looks successful to most collectors.
- **Investigate NULL fields:** If a field arrives in raw events but queries return `NULL`, its type conflicts with the catalog. See [Field catalog and repin](/operate/catalog/).
