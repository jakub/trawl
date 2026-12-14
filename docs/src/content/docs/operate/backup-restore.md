---
title: Backup and restore
description: Take a consistent backup of both PostgreSQL databases and the state directory, restore it on a new host or cluster, and verify the result.
---

A consistent Trawl backup captures three components while `trawld` is stopped: the `trawl` app-state database, the `fleet` keystore database, and the state directory. Stopping `trawld` guarantees that the catalog in PostgreSQL matches `data/CATALOG` on disk and that stored report runs and captured results match their files. Copying Parquet files alone is an export, not a backup.

## What to back up

| Component | Contents | Tool |
| --- | --- | --- |
| `trawl` database | Field catalog, query history, saved queries, schedules, report runs, captured result records, [local skill guidance](/reference/api/operations/#publish-local-guidance), active and retired [custom skills](/reference/api/operations/#publish-custom-skills), revisions and audit receipts | `pg_dump` |
| `fleet` database | API keys and roles (shared with any other Fleet applications) | `pg_dump` |
| `/var/lib/trawl` | `data/` (Parquet files, `wal/`, `scheduled/`, `EPOCH`, `CATALOG`, repin state), `data.results/`, `web.cookie`, and generated `tls/` and `tls-key/` | `tar` or PVC snapshot |
| `/etc/trawl`, `/etc/default/trawld`, `/etc/default/trawl-web` | Server configuration, DSNs, and environment files | `tar` |

Exclude `/var/lib/trawl/cores` from backups because crash dumps contain raw process memory.

The results root (`data.results/` beside `data/`, or a custom `[server] results_dir`) stores [captured results](/reference/api/captures/) that expire after `[capture] ttl_secs` (15 minutes by default). Back it up in the same stopped window as the `trawl` database dump, adding its path to `tar` if you placed `results_dir` outside `/var/lib/trawl`. Because the `fleet` dump and `web.cookie` contain credentials, encrypt your backups and restrict access.

Run file-level backups and restores of `/var/lib/trawl` as the `trawl` user or `root`. Because `data/` and its subdirectories are owner-only, a backup agent running under another account (even in group `trawl`) cannot read stored data. On Kubernetes, run any file mover as `trawld`'s UID (`podSecurityContext.runAsUser`, `1000` by default).

## Create a backup

Ensure `pg_dump` is at least as new as your PostgreSQL server, export `TRAWL_DATABASE_URL` and `FLEET_DATABASE_URL`, and choose a destination directory outside `/var/lib/trawl` with enough free space for both dumps and the state archive.

1. Record a reference query count over a fixed UTC window to verify against after restoring:

   ```bash
   umask 077
   mkdir -m 0700 "/backup/trawl-$(date -I)" && cd "/backup/trawl-$(date -I)"
   trawl -p prod query 'earliest="2026-09-10T00:00:00Z" latest="2026-09-11T00:00:00Z" | stats count() by service' > reference.txt
   ```

2. Confirm no repin job is active and none of `data/REPIN`, `data.repin-next`, or `data.repin-aside` exist under `/var/lib/trawl` (check with `trawl -p prod schema repin-status`). If any remain, resolve [Clear suppressed retention](/operate/retention/#clear-suppressed-retention) before backing up.

3. Stop `trawl-web` and `trawld` and verify both are stopped.

   On Debian:

   ```bash
   sudo systemctl stop trawl-web trawld
   systemctl is-active trawl-web trawld
   ```

   On Kubernetes, scale the StatefulSet to zero and wait for pods to terminate:

   ```bash
   kubectl -n trawl scale statefulset/trawl --replicas=0
   kubectl -n trawl wait --for=delete pod/trawl-0 --timeout=120s
   ```

   While stopped, HTTP collectors such as Vector buffer to disk and UDP syslog senders drop packets. Do not start `trawld` to flush the WAL (the WAL is part of the backup), and do not run `fleet-admin` or other Fleet migrations during this window.

4. Dump both PostgreSQL databases:

   ```bash
   pg_dump --dbname="$TRAWL_DATABASE_URL" --format=custom --no-owner --no-acl --file=trawl.dump
   pg_dump --dbname="$FLEET_DATABASE_URL" --format=custom --no-owner --no-acl --file=fleet.dump
   ```

5. Archive the state directory and configuration, or take a Kubernetes VolumeSnapshot of the data PVC.

   On Debian:

   ```bash
   sudo tar --acls --xattrs --exclude=var/lib/trawl/cores -C / -cf files.tar \
     var/lib/trawl etc/trawl etc/default/trawld etc/default/trawl-web
   sha256sum trawl.dump fleet.dump files.tar > SHA256SUMS
   ```

   On Kubernetes, create a `VolumeSnapshot` of the data PVC alongside both `pg_dump` files (a PVC snapshot alone is not a complete backup):

   ```bash
   kubectl -n trawl apply -f - <<'EOF'
   apiVersion: snapshot.storage.k8s.io/v1
   kind: VolumeSnapshot
   metadata:
     name: trawl-data-2026-09-11
   spec:
     source:
       persistentVolumeClaimName: data-trawl-0
   EOF
   kubectl -n trawl wait --for=jsonpath='{.status.readyToUse}=true' volumesnapshot/trawl-data-2026-09-11 --timeout=300s
   ```

6. Start the services again.

   On Debian:

   ```bash
   sudo systemctl start trawld trawl-web
   ```

   On Kubernetes:

   ```bash
   kubectl -n trawl scale statefulset/trawl --replicas=1
   ```

## Restore on another host

Install the same Trawl package with both services stopped, provision empty `trawl` and `fleet` databases owned by their login roles (see [Provision the databases](/operate/deployment/#provision-the-databases)), export `TRAWL_DATABASE_URL` and `FLEET_DATABASE_URL`, and confirm `/var/lib/trawl/data` does not exist yet. Keep log senders pointed away from the restored host until verification passes.

:::caution
Restoring `fleet.dump` into a Fleet keystore shared with other applications reverts every key and role change made since the backup. For a shared keystore, restore only `trawl.dump` and reconcile API keys manually.
:::

1. Verify archive checksums:

   ```bash
   cd /backup/trawl-2026-09-11 && sha256sum --check SHA256SUMS
   ```

2. Restore both databases:

   ```bash
   pg_restore --exit-on-error --single-transaction --no-owner --no-acl \
     --dbname="$FLEET_DATABASE_URL" fleet.dump
   pg_restore --exit-on-error --single-transaction --no-owner --no-acl \
     --dbname="$TRAWL_DATABASE_URL" trawl.dump
   ```

   Because `--single-transaction` rolls back failed restores cleanly, you can fix any error and retry against the empty database.

3. Extract the files and reapply packaged permissions:

   ```bash
   sudo systemctl stop trawl-web trawld
   sudo tar --acls --xattrs -C / -xpf files.tar
   sudo systemd-tmpfiles --create trawl.conf
   ```

   Extracting `files.tar` restores your backed-up `web.cookie` so existing browser and shared Fleet sessions keep working.

   The restored data root must be owned by the user that runs `trawld` (`trawl` on Debian). Running `tar` as `root` restores ownership by username automatically. If `trawld` runs under a different account on the target host, update ownership on `/var/lib/trawl/data`, `/var/lib/trawl/data.results`, and (if present) `/var/lib/trawl/tls` and `/var/lib/trawl/tls-key` before starting `trawld`. `trawld` exits at startup if any of those directories are owned by another user and prints the exact path and fix.

4. Update host-specific settings in `/etc/default/trawld` and `/etc/trawl/trawld.toml` (DSNs, `http_addr`, TLS paths, and `public_origins`). Keep `[data] path` unchanged, and temporarily set `[scheduler] enabled = false` so restored schedules do not fire before you verify the restore.

5. Confirm that the on-disk catalog marker matches PostgreSQL:

   ```bash
   sudo cat /var/lib/trawl/data/CATALOG
   psql "$TRAWL_DATABASE_URL" -Atc 'SELECT catalog_id FROM catalog_state'
   ```

   Both UUIDs must match exactly. If they differ, the database dump and state archive came from different backups. Never edit `data/CATALOG` by hand.

6. Start `trawld`, inspect its startup log, and then start `trawl-web`:

   ```bash
   sudo systemctl start trawld
   journalctl -u trawld -n 100
   sudo systemctl start trawl-web
   ```

   Before serving traffic, `trawld` reconciles restored state and logs three startup summaries:

   - **Captured results (`results_reconcile`).** Removes orphaned files, marks missing files on live captures, expires captures past `expires_at`, and prunes oldest temporary captures if the restored host has lower capture quotas. Backups older than `[capture] ttl_secs` restore no readable captures (reads return 410 `result_gone` until `[capture] tombstone_secs` elapses after `expires_at`).
   - **Investigations (`investigations_boot`).** Prunes kept evidence whose `retain_until` has passed (leaving findings that cite it intact) and marks any investigation step without an outcome as `interrupted`.
   - **Report runs (`stale_runs_cleaned`).** Marks any report run left in `running` state as `error` with message `interrupted by server restart`.

## Verify the restore

1. Check `/api/v1/health` and confirm every check reports `ok`:

   ```bash
   curl --fail-with-body https://restore.example.com:5514/api/v1/health
   ```

2. Run the reference query from step 1 of the backup and compare it with `reference.txt`. Any events that were still in the WAL become visible after the first compaction pass (within `[ingest] compaction_interval_secs`, 10 seconds by default).

3. Verify saved queries and report runs via `GET /api/v1/saved` and `GET /api/v1/runs`, or sign in to the browser UI with a human key.

4. Send one test event following [Send events over HTTP](/operate/ingestion/#send-events-over-http), restart `trawld`, and query it again to confirm exactly one row returns.

5. Set `[scheduler] enabled = true`, restart `trawld`, and reconnect log senders. Schedules with missed windows catch up across at most `[scheduler] max_catchup_intervals` intervals.

Keep the backup archive until the restored server passes normal health and ingest checks.
