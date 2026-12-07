---
title: Collect logs with Vector on Linux
description: Install Vector on Debian, load Trawl's collector configuration, preview parsed events, and prove end-to-end delivery.
---

Vector collects logs from journald, `/var/log`, Docker, and UniFi devices, maps them to the [event contract](/reference/events/), buffers to disk, and posts gzip batches to `POST /api/v1/ingest`. This guide sets up Vector on a Debian host using the configuration shipped with `trawl-server` and verifies that events from each source arrive.

Before you start, confirm you have:

- `trawld` reachable from the collector over HTTPS (for example, `https://trawl.example.com:5514`). Vector sends directly to `trawld`, not `trawl-web`.
- A service key with `trawl:ingest` saved in a local `vector.token` file on the collector host, created in [Create roles and keys](/operate/access/#create-roles-and-keys) and copied over a trusted channel such as `scp`.
- A `trawld` TLS certificate the host can verify. See [Configure TLS](/operate/access/#configure-tls).
- The `trawl` CLI installed on the collector host with a `prod` profile (`trawl:query` permission) that passes `trawl doctor -p prod`. Run the verification queries in the same shell as the commands that generate test events.
- An `ops` CLI profile with `trawl:server_manage` permission if you run the [sample preview](#preview-a-sample). This profile can run on another machine.

:::note
`trawl doctor -p prod` verifies profile configuration, TLS, health, and the query key's identity. It never reads Vector's ingest key or sends events, so it does not prove log delivery. See [Doctor mode](/reference/cli/#doctor-mode).
:::

## Install Vector

1. Add the Vector apt repository, install Vector 0.57.0, and hold the package at that version:

   ```bash
   bash -c "$(curl -L https://setup.vector.dev)"
   sudo apt-get install vector=0.57.0-1 && sudo apt-mark hold vector
   ```

   :::note
   Pin `vector=0.57.0-1` because the [sample capture](#preview-a-sample) relies on `vector config`, which Vector 0.58 removed. Holding the package prevents `apt upgrade` from moving past the supported release.
   :::

2. Grant the `vector` user read access to journald and `/var/log`:

   ```bash
   sudo usermod -aG systemd-journal,adm vector
   ```

   Add `docker` if you collect container logs with `docker.toml`, plus the owning group of any custom application log directory.

## Load the Trawl configuration

The `trawl-server` package installs `base.toml` and per-service drop-ins (`apache.toml`, `docker.toml`, `fail2ban.toml`, `mysql.toml`, `nginx.toml`, `postgresql.toml`, `redis.toml`, and `unifi-syslog.toml`) in `/usr/share/doc/trawl-server/examples/vector/`.

1. Copy `base.toml` and only the drop-ins for services running on this host.

   On the `trawld` host:

   ```bash
   sudo mkdir -p /etc/vector/vector.d
   sudo install -m 0644 -t /etc/vector/vector.d \
     /usr/share/doc/trawl-server/examples/vector/base.toml \
     /usr/share/doc/trawl-server/examples/vector/nginx.toml
   ```

   On a dedicated collector host without `trawl-server`, copy the files from your `trawld` host so they match the server release:

   ```bash
   scp trawl.example.com:/usr/share/doc/trawl-server/examples/vector/base.toml \
     trawl.example.com:/usr/share/doc/trawl-server/examples/vector/nginx.toml .
   sudo mkdir -p /etc/vector/vector.d
   sudo install -m 0644 -t /etc/vector/vector.d base.toml nginx.toml
   ```

   If your host image omits `/usr/share/doc` (common in Debian slim images), download the files for this release from [`config/vector/debian/`](https://github.com/jakub/trawl/tree/{{release.tag}}/config/vector/debian).

   How the shipped configuration behaves:

   - **Default sources:** `base.toml` collects the current boot from journald and all `*.log` files under `/var/log`, excluding `/var/log/private` (root-only), `/var/log/trawl` (`trawld` writes its own internal telemetry), and log paths owned by nginx, Apache, PostgreSQL, MySQL, Redis, and fail2ban. Install the matching service drop-in to collect those logs.
   - **Sink routing:** The `trawld` sink consumes every final transform prefixed with `trawl_*`, so adding a drop-in requires no edit to `base.toml`. Name intermediate transforms with another prefix (such as `journal_enriched`) to avoid duplicate delivery or filter bypasses.
   - **File checkpoints:** All shipped file sources use `read_from = "end"`. Newly discovered files skip existing history and collect appended lines, while restarts resume from saved checkpoints.
   - **Optional homelab noise filter:** Every normalized journal event passes through by default. Set `TRAWL_SUPPRESS_HOMELAB_NOISE=true` in `/etc/vector/trawl.env` and restart Vector to drop `serial-getty@ttyS0.service`, `init` messages containing `serial-getty`, and container-network churn from `networkd-dispatcher`, `NetworkManager`, and `systemd-networkd`. Other serial gettys (such as `ttyS1`) still arrive. Review `transforms.trawl_journal` before enabling this filter.

   Package upgrades update only `/usr/share/doc/trawl-server/examples/vector/`. After upgrading `trawl-server`, follow [Upgrade the configuration](#upgrade-the-configuration).

2. Write the ingest key to `/etc/vector/trawl.env` from the directory containing `vector.token`:

   <!-- proof:key-write -->
   ```bash
   sudo install -m 0600 -o root -g root /dev/null /etc/vector/trawl.env &&
     printf 'TRAWL_INGEST_TOKEN=%s\n' "$(cat vector.token)" | sudo tee -a /etc/vector/trawl.env > /dev/null &&
     rm vector.token
   ```

   This chained command creates the root-owned `0600` file before writing the secret, passes the key over stdin so it never appears on a process command line, and deletes `vector.token` only if the write succeeds.

3. Add the collector settings to `/etc/vector/trawl.env` with `sudoedit /etc/vector/trawl.env`:

   ```ini
   VECTOR_CONFIG_DIR=/etc/vector/vector.d
   VECTOR_DANGEROUSLY_ALLOW_ENV_VAR_INTERPOLATION=true
   TRAWL_URL=https://trawl.example.com:5514
   TRAWL_ENV=prod
   ```

   `VECTOR_CONFIG_DIR` replaces `/etc/vector/vector.yaml`. `VECTOR_DANGEROUSLY_ALLOW_ENV_VAR_INTERPOLATION=true` is required for Vector 0.57 to expand `${TRAWL_URL}` inside TOML files. `TRAWL_ENV` must appear in `trawld`'s `[ingest] envs` (when unset, the shipped transforms send `prod`). To rotate the key later, edit this file with `sudoedit` and restart Vector.

   :::note
   systemd reads `/etc/vector/trawl.env` as root and passes the variables into Vector's environment. Only `root` and the `vector` user can read `/proc/<pid>/environ`, and the key grants `trawl:ingest` only. To limit blast radius, issue one key per collector fleet and [revoke it](/operate/access/#rotate-or-revoke-an-api-key) when a host is retired.
   :::

4. Load `/etc/vector/trawl.env` through a systemd drop-in:

   <!-- proof:vector-dropin -->
   ```bash
   sudo install -d -m 0755 /etc/systemd/system/vector.service.d &&
     printf '[Service]\nEnvironmentFile=/etc/vector/trawl.env\n' | sudo tee /etc/systemd/system/vector.service.d/trawl.conf > /dev/null &&
     sudo systemctl daemon-reload
   ```

   This applies `/etc/vector/trawl.env` to both `vector validate` and the running daemon. Do not edit `/etc/default/vector`, which the Vector package manages as a dpkg conffile and prompts on during unattended upgrades.

5. Configure TLS certificate trust before starting Vector. The shipped sink verifies both the certificate chain and the hostname in `TRAWL_URL` against the system CA store. If `trawld` uses a publicly trusted certificate, keep the shipped TLS settings unchanged.

   For a private CA, copy its PEM certificate over a trusted channel to the collector:

   ```bash
   sudo install -m 0644 trawl-ca.pem /etc/vector/trawl-ca.pem
   ```

   Then add `ca_file` to `[sinks.trawld.tls]` in `/etc/vector/vector.d/base.toml`:

   ```toml
   [sinks.trawld.tls]
   verify_certificate = true
   verify_hostname = true
   ca_file = "/etc/vector/trawl-ca.pem"
   ```

   Give `trawld` a server certificate whose Subject Alternative Name matches the DNS hostname in `TRAWL_URL` (see [Configure TLS](/operate/access/#configure-tls)). Keep `verify_certificate` and `verify_hostname` enabled on deployed collectors.

   On the `trawld` host itself, Vector can trust `trawld`'s generated localhost certificate. Set `TRAWL_URL=https://localhost:5514` in `/etc/vector/trawl.env`, copy the certificate to a path the `vector` user can read, and add the same `ca_file` line:

   ```bash
   sudo install -m 0644 /var/lib/trawl/tls/cert.pem /etc/vector/trawl-ca.pem
   ```

   Vector needs a copy because `/var/lib/trawl` is restricted to the `trawl` user and group. If `trawld` regenerates its key pair because the key file is missing or has broad permissions, copy the new certificate with the same command and run `sudo systemctl restart vector`.

## Preview a sample

Because Vector parses and reshapes events before posting them, raw log files do not show what `trawld` will receive. Before starting the service, capture a bounded sample of Vector's transformed output and test it with [Ingest preview](/operate/ingestion/#ingest-preview). The preview stores nothing.

1. Capture up to 500 events and 128 KiB from this host's configuration:

   <!-- proof:capture-sample -->
   ```bash
   CAPTURE="$(mktemp -d)" &&
   mkdir "$CAPTURE/config" "$CAPTURE/data" &&
   (
     for file in /etc/vector/vector.d/*.toml; do
       case "$(basename "$file")" in
         base.toml | unifi-syslog.toml) ;;
         *) cp "$file" "$CAPTURE/config/" || exit ;;
       esac
     done
   ) &&
   awk -v data_dir="$CAPTURE/data" -v since="${CAPTURE_SINCE-}" '
     BEGIN { print "data_dir = \"" data_dir "\"" }
     /^\[/ { skip = /^\[sinks\.trawld[].]/ }
     /^data_dir *=/ { next }
     !skip
     /^\[sources\.journald\]/ && since != "" { print "extra_args = [\"--since=" since "\"]" }
   ' /etc/vector/vector.d/base.toml > "$CAPTURE/config/base.toml" &&
   cat >> "$CAPTURE/config/base.toml" <<'EOF' &&

   [sinks.capture]
   type = "console"
   inputs = ["trawl_*"]
   target = "stdout"
   encoding.codec = "json"
   EOF
   cat > "$CAPTURE/check.vrl" <<'EOF' &&
   sinks = object!(.sinks)
   keys(sinks) == ["capture"] && sinks.capture.type == "console" &&
     .data_dir == get_env_var!("CAPTURE") + "/data"
   EOF
   sudo sh -c '
     if ! vector config --help > /dev/null 2>&1 || ! vector vrl --help > /dev/null 2>&1; then
       echo "capture: this Vector has no vector config or vector vrl command (Vector 0.58 removed vector config); install vector=0.57.0-1 as in Install Vector. Vector did not start" >&2
       exit 1
     fi
     set -a && . /etc/vector/trawl.env && set +a
     checked="$(vector config --config-dir "$1/config" |
       CAPTURE="$1" vector vrl --input /dev/stdin --program "$1/check.vrl")"
     if [ "$checked" != true ]; then
       echo "capture: the copy has a sink other than capture, or another data_dir; Vector did not start" >&2
       exit 1
     fi
     { timeout 60 vector --config-dir "$1/config"; echo "$?" > "$1/vector.status"; } |
       LC_ALL=C awk -v max=131072 "{ size += length + 1; if (size > max) exit; print }" |
       head -n 500
     written=$?
     if [ "$written" -ne 0 ]; then
       echo "capture: writing the capture stopped with status $written; the capture is incomplete, do not preview it" >&2
       exit 1
     fi
     status="$(cat "$1/vector.status")"
     case "$status" in
       0 | 124) ;;
       *)
         echo "capture: Vector stopped with status $status; the capture is incomplete, do not preview it" >&2
         exit 1
         ;;
     esac
   ' sh "$CAPTURE" > "$CAPTURE/capture.ndjson" &&
   if [ ! -s "$CAPTURE/capture.ndjson" ]; then
     echo "capture: the capture is empty: no event arrived, or the first event alone is larger than 131072 bytes" >&2
     false
   fi
   ```

   How the capture stays isolated and safe:

   - **No network delivery or state changes:** The script swaps `[sinks.trawld]` for a local `console` JSON sink, points `data_dir` at `$CAPTURE/data` so `/var/lib/vector` checkpoints and disk buffers remain untouched, and excludes `unifi-syslog.toml` to avoid port 1514 conflicts.
   - **Pre-flight validation:** Before starting Vector, the script checks that `vector config` and `vector vrl` exist, copies all drop-ins (aborting if any file is unreadable), and verifies with `check.vrl` that `capture` is the only sink and `data_dir` matches `$CAPTURE/data`. If you reformatted `[sinks.trawld]` or added a custom sink in another drop-in, remove that sink from `$CAPTURE/config` and rerun the `sudo` block.
   - **Private, bounded output:** Vector runs with `/etc/vector/trawl.env` so `TRAWL_ENV` and the noise filter match production. Output stops cleanly between events at 500 events, 131,072 bytes (128 KiB), or 60 seconds. `mktemp -d` keeps `$CAPTURE/capture.ndjson` readable only by your account and root.

   :::note
   When the event or byte limit closes the pipe, Vector logs `ERROR` lines as its sinks shut down (for example, `Broken pipe (os error 32)`, `receiver disconnected.`, or `FinalizerSet task ended prematurely.`). These lines are expected. Treat the capture as invalid only when the command exits `1` with a `capture:` message (empty capture, unexpected Vector exit status, or disk write failure). Fix the underlying issue and rerun before previewing.
   :::

   Because `$CAPTURE/data` has no journal checkpoint, journald reads from the start of the current boot. On a long-running host, set `CAPTURE_SINCE` before running step 1 (after deleting any previous `$CAPTURE`) to sample recent journal lines instead:

   <!-- proof:capture-recent -->
   ```bash
   CAPTURE_SINCE=-15min
   ```

   Any value accepted by `journalctl --since` works. Run `unset CAPTURE_SINCE` to return to full-boot sampling. File sources capture only lines appended while the capture runs. Trigger a log line (such as the request in the [nginx recipe](#nginx)) during the 60-second window to sample them.

2. Run the preview against the captured NDJSON:

   ```bash
   trawl -p ops preview-ingest "$CAPTURE/capture.ndjson"
   ```

   If the `ops` profile (`trawl:server_manage`) is configured on another workstation, copy `$CAPTURE/capture.ndjson` there first. `trawl preview-ingest` exits `0` when every event is accepted, `1` when any event is rejected, and `2` when no report is returned (for example, `403` from a query-only key).

   Inspect any rejected reasons, repair codes, and `_time` or `_severity` sources. Fix your Vector transforms and recapture until the output matches what you expect. The shipped configuration sets `host` on every event, so `--peer-ip` is unnecessary.

   :::tip
   If `trawld` runs with `[server] max_request_body_bytes` set below 128 KiB, the preview fails with `413 request_too_large` or `network error: the server closed the connection before the upload finished`. Lower `max=` in the capture block's second `awk` to match your server limit and recapture.
   :::

3. Delete the temporary capture directory (which contains real log lines and root-owned checkpoints):

   ```bash
   sudo rm -rf "$CAPTURE"
   ```

## Start Vector

Before starting Vector, save a baseline of `trawld`'s rejection counter so you can [check for rejected events](#check-for-rejected-events) afterward. Use the host from `TRAWL_URL` (`/metrics` requires no API key, and private or self-signed certificates require `--cacert /etc/vector/trawl-ca.pem`):

```bash
body="$(curl -fsS https://trawl.example.com:5514/metrics)" && printf '%s\n' "$body" | grep '^trawl_ingest_events_rejected_total' > rejected-before.txt || { rm -f rejected-before.txt; echo "no baseline saved: fix the address or add --cacert, then rerun" >&2; false; }
```

If the command prints `no baseline saved`, fix the URL or add `--cacert` and rerun before starting Vector.

Record the start timestamp in UTC, then enable and start the service:

<!-- proof:vector-start -->
```bash
VECTOR_START="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
sudo systemctl enable --now vector
sudo systemctl status vector --no-pager
```

The systemd unit runs `vector validate` on startup, so configuration errors surface immediately. Keep this shell open if you plan to run the [first-start history query](#what-arrives-from-before), which uses `VECTOR_START`. Sink delivery errors appear in `journalctl -u vector`.

The shipped `trawld` sink uses these defaults:

| Setting | Behavior |
| --- | --- |
| Batching | 1 MB or 5 seconds, gzip-compressed |
| Buffering | 1 GB disk buffer under `/var/lib/vector`. Sources block when full. |
| Retries | Retries `5xx`, `408`, and `429` with 1 to 30 second backoff. Drops other `4xx` batches. |
| Concurrency | Adaptive |
| Acknowledgements | Enabled for journald and file sources. Vector 0.57 `docker_logs` does not support acknowledgements, so Docker lines in a rejected batch are lost. |

### Check for rejected events

As explained in [Send events over HTTP](/operate/ingestion/#send-events-over-http), `trawld` returns `200` on partial batches that contain invalid events. Vector treats `200` as success and logs nothing, while `trawld` increments `trawl_ingest_events_rejected_total{reason}`.

Wait at least five minutes after starting Vector (or until any [first-start backfill](#what-arrives-from-before) completes), then diff against your saved baseline:

```bash
if [ -s rejected-before.txt ] && now="$(curl -fsS https://trawl.example.com:5514/metrics)"; then printf '%s\n' "$now" | grep '^trawl_ingest_events_rejected_total' | diff rejected-before.txt - && echo "no new rejections"; else echo "cannot compare: no saved baseline, or the scrape failed; fix the address or add --cacert, then rerun" >&2; false; fi
```

Only `no new rejections` is a pass. Once it passes, remove the baseline file with `rm rejected-before.txt`.

- **A changed line** identifies the `reason` label that increased. Because `/metrics` aggregates all senders, run [Preview a sample](#preview-a-sample) on this host to isolate whether this collector caused it, and check [Troubleshoot delivery](#troubleshoot-delivery).
- **`cannot compare`** means the baseline is missing or empty, or the scrape failed. Fix the URL or `--cacert` and rerun. If you have no baseline, save one now, wait, and also preview a sample so earlier rejections do not go unnoticed.

For ongoing monitoring, enable the [Ingest events rejected](/operate/operational-alerts/#ingest-events-rejected) alert.

## Prove the first event arrived

A running Vector daemon and a healthy `trawld` do not guarantee end-to-end delivery. Emit one uniquely marked event from each active source and query for it using this pattern:

```text
env=<env> service=<service> host=<host> "<marker>" last=1d _ingested>="<T0>" | head 20 | table _time, _ingested, _producer, env, service, host, message
```

Each clause verifies a distinct part of the pipeline:

- **`_ingested>="<T0>"`** matches only events `trawld` received after you captured `T0`. Unlike `_time` (which reflects the sender's clock or original log line timestamp), `_ingested` records server arrival time.
- **`last=1d`** prunes cold date partitions so the query does not scan every retained day. If a collector's clock is skewed by more than a day or a line is backfilled from earlier history, widen `last=`.
- **`"<marker>"`** matches a case-insensitive substring of `message` and `_raw`. Because `%` and `_` act as wildcards inside quoted phrases, keep markers UUID-shaped (letters, digits, and hyphens only) and never put secrets in them.
- **`env`, `service`, and `host`** confirm that Vector and `trawld` assigned the expected event identity.

:::tip
Avoid checking arrival with a bare short `last=` window alone: it misses events whose `_time` is skewed or backfilled, and it can falsely match events from earlier runs. Use the CLI rather than the browser's **Date range** filter so your `_ingested` bound is not hidden by a `_time` snapshot. A check passes on one or more rows (retries can deliver a duplicate).
:::

### Set the variables

Run this block in your collector shell before each recipe. Set `SENDER_ENV` to match `TRAWL_ENV` in `/etc/vector/trawl.env`:

<!-- proof:vars -->
```bash
SENDER_ENV=prod
HOST="$(hostname)"
MARKER="trawl-check-$(cat /proc/sys/kernel/random/uuid)"
T0="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
```

`T0` must be UTC with a `Z` suffix because `trawld` strips numeric UTC offsets (such as `+02:00`) when comparing timestamp literals. Keep collector and server clocks synced with NTP. If the collector clock runs ahead of `trawld` by more than the delivery delay, `_ingested>="$T0"` misses the event.

Because Vector flushes batches every 5 seconds, wait a few seconds and rerun a query if it returns zero rows on the first try. If nothing appears after a minute, see [Troubleshoot delivery](#troubleshoot-delivery).

### journald

1. Run a transient systemd unit that logs the marker:

   <!-- proof:journald-send -->
   ```bash
   sudo systemd-run --collect --quiet --unit "$MARKER" /bin/echo "$MARKER"
   ```

   The unit name becomes `service`. Avoid running `logger` from an SSH session for this test because journald attaches the SSH session scope (`session-N`) as the unit.

2. Query for the marker:

   <!-- proof:journald-check -->
   ```bash
   trawl -p prod query "env=$SENDER_ENV service=$MARKER host=$HOST \"$MARKER\" last=1d _ingested>=\"$T0\" | head 20 | table _time, _ingested, _producer, env, service, host, message"
   ```

   You should see a row with `service` and `message` equal to `$MARKER`, `host` equal to `$HOST`, and `_producer` set to `http`.

### nginx

Requires `nginx.toml` in `/etc/vector/vector.d/`, which tails `/var/log/nginx/*.log` and parses `combined` access logs.

1. Request a nonexistent path containing the marker:

   <!-- proof:nginx-send -->
   ```bash
   curl -sS -o /dev/null -w '%{http_code}\n' "http://localhost/$MARKER"
   ```

   nginx returns `404` and writes an access log line. Replace `localhost` with your virtual host's hostname to test a specific vhost.

2. Confirm that nginx wrote the line to disk:

   <!-- proof:nginx-confirm -->
   ```bash
   sudo sh -c 'grep -F -- "$1" /var/log/nginx/*.log' sh "$MARKER"
   ```

   If `grep` finds nothing, the event cannot reach `trawld`. Check whether the vhost sets `access_log off`, buffers writes with `buffer=` or `flush=`, writes outside `/var/log/nginx/`, or missed the expected server block. A custom `log_format` still delivers the raw `message`, though `uri` and `status` remain unset when the `combined` parser does not match.

3. Query for the marker:

   <!-- proof:nginx-check -->
   ```bash
   trawl -p prod query "env=$SENDER_ENV service=nginx host=$HOST \"$MARKER\" last=1d _ingested>=\"$T0\" | head 20 | table _time, _ingested, _producer, env, service, host, uri, status, message"
   ```

   You should see a row with `service` set to `nginx`, `uri` equal to `/$MARKER`, `status` set to `404`, and `_time` parsed from the access log line.

### Docker

Requires `docker.toml` in `/etc/vector/vector.d/` and the `vector` user in the `docker` group.

1. Start a detached container that pauses briefly so Vector can attach before printing the marker:

   <!-- proof:docker-send -->
   ```bash
   sudo docker run -d --name "$MARKER" alpine sh -c "sleep 15; echo $MARKER"
   ```

   Do not pass `--rm`, which deletes the container log before Vector may read it. Avoid `docker exec ... echo`, whose output goes to your terminal rather than the container log stream.

2. Wait about 30 seconds, then query for the marker:

   <!-- proof:docker-check -->
   ```bash
   trawl -p prod query "env=$SENDER_ENV service=$MARKER host=$MARKER \"$MARKER\" last=1d _ingested>=\"$T0\" | head 20 | table _time, _ingested, _producer, env, service, host, container_name, image, message"
   ```

   `docker.toml` derives `service` and `host` from the container's identity instead of the machine hostname:

   | Container type | `service` | `host` |
   | --- | --- | --- |
   | Docker Compose | Compose service name | Compose project name |
   | Docker Swarm task | Swarm service name (`_` replaced with `-`) | Stack name |
   | Standalone container | Container name | Container name |

   Because the test container has no Compose or Swarm labels, both `service` and `host` equal `$MARKER`.

3. Remove the test container once the check passes:

   <!-- proof:docker-cleanup -->
   ```bash
   sudo docker rm "$MARKER"
   ```

### Host firewall (UFW)

`base.toml` parses UFW kernel log lines from journald into `service=ufw` with `src_ip`, `dst_ip`, `src_port`, `dst_port`, and `protocol`. Because UFW does not log loopback traffic or custom free text, this recipe sends a real blocked TCP packet from a second machine and matches on source IP and destination port.

Make sure UFW is active with logging enabled (`sudo ufw status verbose`), you have a second machine that can reach this host, and your chosen port is not bound by a local service or published by Docker (Docker bypasses UFW input rules for published ports).

1. Run [Set the variables](#set-the-variables), then set the peer IP, collector IP, and a random high port:

   <!-- proof:ufw-vars -->
   ```bash
   PEER=192.0.2.20
   COLLECTOR=192.0.2.10
   PORT="$(shuf -i 40000-59999 -n 1)"
   echo "COLLECTOR=$COLLECTOR PORT=$PORT"
   ```

2. Prepend a logging deny rule for that peer and port:

   <!-- proof:ufw-rule -->
   ```bash
   sudo ufw prepend deny log from "$PEER" to any port "$PORT" proto tcp
   ```

3. On the second machine, export the `COLLECTOR` and `PORT` values printed in step 1, then attempt a TCP connection:

   <!-- proof:ufw-send -->
   ```bash
   timeout 5 bash -c "echo > /dev/tcp/$COLLECTOR/$PORT" || echo "blocked, as expected"
   ```

4. On the collector host, query for the blocked packet:

   <!-- proof:ufw-check -->
   ```bash
   trawl -p prod query "env=$SENDER_ENV service=ufw host=$HOST src_ip=$PEER dst_port=$PORT last=1d _ingested>=\"$T0\" | head 20 | table _time, _ingested, _producer, env, service, host, src_ip, dst_port, protocol, message"
   ```

   You should see one or more rows (TCP retransmissions may log multiple entries) with `src_ip` equal to `$PEER` and `dst_port` equal to `$PORT`.

5. Delete the temporary rule once the check passes:

   ```bash
   sudo ufw delete deny log from "$PEER" to any port "$PORT" proto tcp
   ```

### Network firewall appliance

Appliances send syslog directly to `trawld`, not through Vector. Follow [Receive syslog](/operate/ingestion/#receive-syslog).

## What arrives from before

On initial startup, each source handles pre-existing log history differently:

| Source | First start | Later restarts |
| --- | --- | --- |
| journald (`base.toml`) | All entries from the current boot (`current_boot_only = true`) | Resumes from saved checkpoint |
| File drop-ins (nginx, `/var/log` catch-all) | Existing files collect only newly appended lines (`read_from = "end"`). Files created later are read from the start. | Resumes from saved checkpoint |
| Docker (`docker.toml`) | Lines written after Vector starts (Vector 0.57 `docker_logs` stores no cursor) | Same. Lines written while Vector was stopped are missed. |
| Direct syslog to `trawld` | Only frames sent after configuring the appliance | Only frames sent while `trawld` listens |

A host with months of uptime can accumulate millions of journal entries in the current boot. Vector ships that backfill in 1 MB batches as fast as `trawld` admits them, which can take several minutes. Live proof events queue behind the backfill, and backfilled events retain their original `_time`.

To inspect which services delivered historical events after startup, run [Set the variables](#set-the-variables) in the shell that recorded `VECTOR_START`, then query:

<!-- proof:history-finder -->
```bash
BOOT_DAYS=$(( ( $(date +%s) - $(date -d "$(uptime -s)" +%s) ) / 86400 + 1 ))
trawl -p prod query "env=$SENDER_ENV host=$HOST last=${BOOT_DAYS}d _ingested>=\"$VECTOR_START\" | stats count(), min(_time), max(_time) by service"
```

`BOOT_DAYS` widens `last=` past `uptime -s` to cover the entire boot while still pruning older partitions. Any service with `min(_time)` earlier than `VECTOR_START` delivered backfilled events. Docker containers do not appear in this query because their `host` is the container identity rather than `$HOST`.

## Service names

`trawld` requires `service` to be 1 to 128 ASCII letters, digits, `.`, `_`, or `-`, and it cannot begin with `.`. Every shipped Vector transform validates derived service names against this rule without silently rewriting or truncating invalid values. If no candidate passes, the transform emits a marked fallback and preserves the original source fields on the event:

| Source | Derived `service` | Original fields preserved | Fallback |
| --- | --- | --- | --- |
| journald (`base.toml`) | First valid value from unit, `SYSLOG_IDENTIFIER`, then `_COMM` | `systemd_unit`, `systemd_user_unit`, `syslog_identifier`, `comm` | `journal-unidentified` |
| `/var/log` files (`base.toml`) | First directory under `/var/log`, or filename without `.log` | `file` | `varlog-unidentified` |
| Docker (`docker.toml`) | First set value: Compose service, Swarm service (`_` to `-`), container name, or image name | `container_name`, `image`, `docker_compose_service`, `docker_swarm_service` | `docker-unidentified` |
| UniFi syslog (`unifi-syslog.toml`) | `unifi-` plus lowercase device model, or `APP-NAME` for other devices | `syslog_appname` | `syslog-unidentified` |

To inspect events that hit a fallback, group by the preserved source field (for example, `service=varlog-unidentified | stats count() by file`). Docker and UniFi transforms do not fall through to secondary candidates if the primary candidate is invalid (for example, a Compose service named `my web` falls back directly to `docker-unidentified`). Docker image names strip registries, tags, and digests (`registry.example:5000/org/redis:7` becomes `redis`).

For journald, the unit candidate uses `_SYSTEMD_USER_UNIT` when present and not `init.scope`, otherwise `_SYSTEMD_UNIT`. The transform strips one trailing `.service`, `.scope`, `.slice`, `.socket`, or `.target` suffix, then drops everything from the first `@`. For `SYSLOG_IDENTIFIER` and `_COMM`, it strips one surrounding pair of parentheses.

| Journal fields | Derived `service` |
| --- | --- |
| `_SYSTEMD_UNIT=postgresql@17-main.service` | `postgresql` |
| `_SYSTEMD_UNIT=serial-getty@ttyS0.service` | `serial-getty` |
| `_SYSTEMD_UNIT=user@1000.service`, `_SYSTEMD_USER_UNIT=pipewire.service` | `pipewire` |
| `_SYSTEMD_UNIT=user@1000.service`, no user unit or `_SYSTEMD_USER_UNIT=init.scope` | `user` |
| `_SYSTEMD_UNIT=init.scope`, PID 1 | `init` |
| No unit, `SYSLOG_IDENTIFIER=(sd-pam)` | `sd-pam` |
| `_SYSTEMD_UNIT=systemd-fsck@dev-disk-by\x2duuid-0f1e.service` | `systemd-fsck` |
| `_SYSTEMD_UNIT=mnt-my\x2ddisk.mount`, `SYSLOG_IDENTIFIER=mount` | `mount` |
| Unit name over 128 bytes, `SYSLOG_IDENTIFIER=long-unit` | `long-unit` |
| No unit, `SYSLOG_IDENTIFIER=/usr/bin/x y`, `_COMM=(a b)` | `journal-unidentified` |

Preserved journal fields keep their raw values whenever non-empty. Group by `systemd_unit` to distinguish template instances (such as `service=postgresql | stats count() by systemd_unit`). Journald's `UNIT` field (used by systemd manager messages) arrives as `unit`, separate from `systemd_unit`.

:::note
Local users choose their own systemd user-unit names, so a user unit named `sshd.service` arrives as `service=sshd` with `systemd_unit=user@1000.service`. Filter on `service=sshd systemd_unit=sshd.service` to match only the system daemon.
:::

## Upgrade the configuration

Because `trawl-server` updates only `/usr/share/doc/trawl-server/examples/vector/`, copy updated files into `/etc/vector/vector.d/` after upgrading `trawl-server`:

1. Point `NEW` at the updated examples directory. On a dedicated collector host, copy the updated files from your `trawld` host into a temporary directory first and set `NEW` to that directory:

   ```bash
   NEW=/usr/share/doc/trawl-server/examples/vector
   ```

2. Review local edits (such as `ca_file` in `[sinks.trawld.tls]`) before overwriting:

   ```bash
   for file in /etc/vector/vector.d/*.toml; do
     diff -u "$file" "$NEW/$(basename "$file")"
   done
   ```

   `diff` prints a missing-file message for your own custom drop-ins, which step 3 leaves untouched.

3. Copy the updated files and reapply your local edits with `sudoedit`:

   ```bash
   sudo install -m 0644 -t /etc/vector/vector.d "$NEW/base.toml" "$NEW/nginx.toml"
   ```

4. Save a rejection baseline (as in [Start Vector](#start-vector)) and restart Vector:

   ```bash
   sudo systemctl restart vector
   ```

5. Run [Check for rejected events](#check-for-rejected-events) and update any saved queries whose `service` filters changed.

## Troubleshoot delivery

Read Vector sink errors with `journalctl -u vector`. For per-event validation failures where `trawld` returns `200`, inspect `trawl_ingest_events_rejected_total{reason}` on `/metrics` (see [Confirm delivery over time](/operate/ingestion/#confirm-delivery-over-time)) or run [Preview a sample](#preview-a-sample) to see the exact `reason` and `message` immediately.

| Symptom | Cause and fix |
| --- | --- |
| Vector logs `404` | `TRAWL_URL` likely points at `trawl-web`, which returns `404` on `/api/v1/ingest`. Point `TRAWL_URL` at `trawld`'s HTTPS address. Vector drops `404` batches. |
| Vector logs `401` | `TRAWL_INGEST_TOKEN` is wrong, missing, revoked, or expired. Update `/etc/vector/trawl.env` with `sudoedit` and restart Vector. Vector does not retry `401`. |
| Vector logs `403` | The API key lacks `trawl:ingest`. Grant that permission to its role or switch to a `trawl-ingest` key. Vector does not retry `403`. |
| No Vector error and `reason="invalid_env"` rises | `TRAWL_ENV` violates the env naming rule (1 to 32 characters from `a-z`, `0-9`, `_`, and `-`, so uppercase like `Prod` fails). Fix `TRAWL_ENV` and restart Vector. |
| No Vector error and `reason="env_not_allowed"` rises | `TRAWL_ENV` is missing from `trawld`'s `[ingest] envs`. Add the env to `trawld.toml` and restart `trawld`, or fix `TRAWL_ENV`. |
| No Vector error and `reason="invalid_chars"` or `reason="service_too_long"` rises | A transform is emitting a `service` name that fails the naming rule. Refresh the shipped drop-ins by following [Upgrade the configuration](#upgrade-the-configuration) or add the validation gate from [Add your own source](#add-your-own-source) to custom transforms, then [preview a sample](#preview-a-sample). |
| No Vector error and another rejection `reason` rises | `trawld` rejected individual events inside a `200` batch. Check the `reason` code in the [event contract](/reference/events/) and run [Preview a sample](#preview-a-sample) to inspect the failing lines. |
| Vector logs `503` with `hot_buffer_full` or `trawl_hot_buffer_admission_refusals_total{kind="full"}` rises | `trawld`'s hot buffer is full. Vector retries automatically. If the `503` persists, check compaction and disk headroom on [Health and troubleshooting](/operate/health/). |
| Vector logs `503` with `request_limit_reached` and `trawl_http_requests_refused_total` rises | `trawld` hit `[server] max_concurrent_requests` and rejected the request before parsing. Vector retries with backoff. Review [The request limit](/reference/configuration/#the-request-limit) before raising the cap. |
| Vector logs `413` | A batch exceeded `[ingest] max_body_bytes` (raw or decoded gzip, logging `ingest_body_too_large` on `trawld`) or the hot-buffer per-request ceiling (`ingest_batch_too_large`). Vector drops `413` batches. Lower `batch.max_bytes` on the sink. |
| Vector logs `500` and `reason="wal_failure"` rises | `trawld` failed to write its WAL. Vector retries. Inspect `trawld`'s logs and the data directory's disk space. |
| Events arrive with `env.defaulted` in `_repairs` | The event omitted `env`, so `trawld` filled `[ingest] default_env`. Routine for senders without `env`, but unexpected from shipped Vector transforms. Diff your drop-ins against the shipped files, or set `.env = "${TRAWL_ENV:-prod}"` in custom transforms. |
| Certificate verification or hostname mismatch error | `trawld`'s generated certificate is valid only for `localhost`, `127.0.0.1`, and `::1`. Issue a certificate matching `TRAWL_URL` ([Configure TLS](/operate/access/#configure-tls)) and copy any private CA cert over a trusted channel. |
| Connection refused or timeout | `TRAWL_URL` has the wrong host or port, `trawld` is stopped, or a firewall blocks port 5514. |

## Receive UniFi syslog

Install `unifi-syslog.toml` in `/etc/vector/vector.d/` and point UniFi devices at the Vector host on UDP port 1514. To also accept TCP on port 1514, uncomment the full `sources.unifi_syslog_tcp` block. Both sources feed the same normalizer before forwarding over HTTP. An `APP-NAME` that fails Trawl's `service` rule (such as `foo/bar`) arrives as `syslog-unidentified` with the original value in `syslog_appname`.

To assign a fixed service name to a gateway, enable the gateway override in `unifi-syslog.toml` and set its source IP. `trawld`'s `[syslog.source_service_map]` applies only to direct syslog traffic, not events forwarded by Vector over HTTP.

## Add your own source

Prefix only final transforms with `trawl_*` so the `trawld` sink collects them automatically. Use another prefix for intermediate parsers, routes, and filters:

```toml
[sources.myapp]
type = "file"
include = ["/var/log/myapp/*.log"]
read_from = "end"

[transforms.trawl_myapp]
type = "remap"
inputs = ["myapp"]
source = '''
.service = "myapp"
.env = "${TRAWL_ENV:-prod}"
del(.source_type)
del(.file)
'''
```

Vector sets `timestamp` and `host` automatically, and `trawld` derives `_time` from `timestamp`. Populate `severity_text`, `severity`, or `level` whenever the source includes a log level so `trawld` can derive `_severity`. Reserve top-level fields starting with `_` for Trawl.

If a custom transform derives `service` dynamically from event data instead of a constant, validate it against the service charset and fall back to a distinct marker name rather than rewriting or truncating characters (which can collide two distinct services into one):

```toml
[transforms.trawl_myapp]
type = "remap"
inputs = ["myapp_parsed"]
source = '''
gate = r'^[A-Za-z0-9_-][A-Za-z0-9._-]{0,127}$'
service = to_string(.app) ?? ""
if !match(service, gate) {
  service = "myapp-unidentified"
}
.service = service
.env = "${TRAWL_ENV:-prod}"
del(.source_type)
'''
```

Verify every new source by running [Preview a sample](#preview-a-sample) and confirming delivery with [Prove the first event arrived](#prove-the-first-event-arrived) before rolling it out across hosts.
