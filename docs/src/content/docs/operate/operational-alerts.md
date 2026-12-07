---
title: Operational alerts
description: Load Trawl's Prometheus alert pack and triage discards, persistence failures, compaction errors, quarantined files, hot-buffer pressure, and corpus recovery.
---

Trawl ships a 15-rule Prometheus alert pack covering reported discards, WAL and persistence failures, compaction errors, quarantined files, rejected events, hot-buffer backpressure, stalled draining, and unsettled corpus recovery. The pack plugs into your existing Prometheus server and notification routing. Use your existing monitoring to alert on failed scrapes and stopped targets.

## Alert quick reference

| Alert | Severity | Metric | Trigger | Runbook |
| --- | --- | --- | --- | --- |
| `TrawlSyslogQueueDiscard` | `warning` | `trawl_syslog_events_dropped_total` | Increase in 10m | [Syslog queue discard](#syslog-queue-discard) |
| `TrawlSyslogWalDiscard` | `warning` | `trawl_syslog_wal_events_discarded_total` | Increase in 10m | [Syslog WAL discard](#syslog-wal-discard) |
| `TrawlTelemetryCapacityDiscard` | `warning` | `trawl_telemetry_events_dropped_total` (`preinit_cap`, `buffer_cap`) | Increase in 10m | [Telemetry capacity discard](#telemetry-capacity-discard) |
| `TrawlSyslogWriteOutcomeUncertain` | `warning` | `trawl_syslog_write_tasks_failed_total` | Increase in 10m | [Syslog write outcome uncertain](#syslog-write-outcome-uncertain) |
| `TrawlTelemetryWriteOutcomeUncertain` | `warning` | `trawl_telemetry_events_dropped_total` (`write_crashed`) | Increase in 10m | [Telemetry write outcome uncertain](#telemetry-write-outcome-uncertain) |
| `TrawlHttpPersistenceRejection` | `warning` | `trawl_ingest_events_rejected_total` (`wal_failure`) | Increase in 10m | [HTTP persistence rejection](#http-persistence-rejection) |
| `TrawlIngestEventsRejected` | `warning` | `trawl_ingest_events_rejected_total` (contract rejections) | Increase in 10m | [Ingest events rejected](#ingest-events-rejected) |
| `TrawlTelemetryWalWriteFailure` | `warning` | `trawl_telemetry_wal_write_failures_total` | Increase in 10m | [Telemetry WAL write failure](#telemetry-wal-write-failure) |
| `TrawlWalDurabilityDegraded` | `warning` | `trawl_wal_durability_failures_total` (`parent_directory_sync`) | Increase in 10m | [WAL durability degraded](#wal-durability-degraded) |
| `TrawlCompactionOperationFailure` | `warning` | `trawl_compaction_operation_failures_total` | Increase in 10m | [Compaction operation failure](#compaction-operation-failure) |
| `TrawlFileQuarantine` | `warning` | `trawl_files_quarantined_total` | Increase in 10m | [File quarantine](#file-quarantine) |
| `TrawlPublicationRecoveryBlocked` | `warning` | `trawl_publication_recovery_total` (`contradictory`, `failed`) | Increase in 10m | [Publication recovery blocked](#publication-recovery-blocked) |
| `TrawlIngestAdmissionRefusing` | `warning` | `trawl_hot_buffer_admission_refusals_total` (`full`) | Increase in 5m for 10m | [Ingest admission refusing](#ingest-admission-refusing) |
| `TrawlHotBufferDrainStalled` | `critical` | `trawl_hot_buffer_oldest_batch_age_seconds` | > max(10x interval, 60s) for 2m | [Hot buffer drain stalled](#hot-buffer-drain-stalled) |
| `TrawlCorpusUnsettled` | `warning` | `trawl_corpus_unsettled` | > 0 for 10m | [Corpus unsettled](#corpus-unsettled) |

## Read the observation window

Use **30-second scrape and evaluation intervals** (no longer than 2 minutes) with this pack.

Twelve rules evaluate `increase(counter[10m]) > 0` per label series with no `for` delay, firing on the next evaluation after a single observed increment. The other three rules track sustained state: [Ingest admission refusing](#ingest-admission-refusing) sums a 5-minute rate across producers for 10 minutes, [Hot buffer drain stalled](#hot-buffer-drain-stalled) compares two gauges for 2 minutes, and [Corpus unsettled](#corpus-unsettled) watches one gauge for 10 minutes.

Alert labels retain `job`, `instance`, and any target `namespace`, `service` (the Kubernetes Service, not an event's `service` field), `pod`, or `cluster` labels. Metric labels such as `reason`, `operation`, and `kind` identify the failure mode. Because Prometheus extrapolates `increase()`, treat counter deltas as signals rather than exact event-loss counts.

**Shared resolution semantics.** For every counter-based alert, resolution means only that no new increment appeared inside the lookback window. Resolution never proves that discarded events were recovered, that storage was repaired, that senders retried rejected batches, or that failed work completed. Always verify recovery directly in `trawld` logs and storage state.

**Startup and scrape caveats.** `trawld` initializes all finite metric series to zero after recorder installation and before the first scrape, even for disabled producers, and never expires idle series. However, increments before the first scrape (or across an unscraped process lifetime) cannot trigger `increase()`, and telemetry drops before recorder installation are not recorded at all. Counter resets alone do not fire alerts, and apart from hot-buffer draining and corpus state, this pack does not detect silent stalls or unreached network packets.

## Load rules into plain Prometheus

1. Copy [trawl.rules.yml](https://github.com/jakub/trawl/blob/{{release.tag}}/monitoring/prometheus/trawl.rules.yml) into your Prometheus rules directory.
2. Add the rule file and scrape job to your Prometheus configuration, replacing the target address and CA path:

   ```yaml
   global:
     scrape_interval: 30s
     evaluation_interval: 30s
   rule_files:
     - /etc/prometheus/rules/trawl.rules.yml
   scrape_configs:
     - job_name: trawl
       scheme: https
       metrics_path: /metrics
       scrape_interval: 30s
       scrape_timeout: 10s
       tls_config:
         ca_file: /etc/prometheus/certs/trawl-ca.pem
       static_configs:
         - targets: [trawl.example.com:5514]
   ```

   `/metrics` is unauthenticated on `trawld`'s HTTPS port (outside `/api/v1`) and requires no bearer token. Scrape `trawld` directly rather than `trawl-web`. Omit `tls_config` if a system-trusted CA issued `trawld`'s certificate, and confirm the certificate covers the target hostname (see [Configure TLS](/operate/access/#configure-tls)).

3. Validate the file with `promtool check rules /etc/prometheus/rules/trawl.rules.yml`.
4. Reload Prometheus.
5. Confirm that the `trawl` target is **UP** on the Targets page and that all 15 rules load cleanly on the Rules page.

The plain rule file matches `job="trawl"`. If you use a different job name, replace that matcher across all 15 rules. You can adjust static `severity` labels or remove rules, while preserving the metric reason and operation matchers.

## Enable rules in Helm

Enabling `prometheusRule` requires Prometheus Operator and its `PrometheusRule` CRD. Both default to disabled (`prometheusRule.enabled: false`), and `serviceMonitor` is configured independently.

Merge this snippet into your Helm values:

```yaml
serviceMonitor:
  enabled: true
  interval: 30s
prometheusRule:
  enabled: true
  namespace: ""
  additionalLabels:
    monitoring: homelab
  alerts:
    TrawlSyslogQueueDiscard:
      severity: page
    TrawlTelemetryCapacityDiscard:
      enabled: false
```

Enabling `prometheusRule` turns on all 15 alerts (`critical` for `TrawlHotBufferDrainStalled`, `warning` for the other 14). Override individual alerts under `prometheusRule.alerts` using the exact alert names from the [quick reference](#alert-quick-reference). Each entry accepts only `enabled` and a static, nonblank `severity` string without `{{` or `}}` template delimiters. Unknown keys, invalid types, or invalid Kubernetes label values fail chart rendering.

`additionalLabels` (such as `monitoring: homelab`) are added to the `PrometheusRule` metadata for discovery, not to fired alerts. Configure your `Prometheus` resource's `ruleSelector`, `ruleNamespaceSelector`, and ServiceMonitor selectors to match your rules and namespace:

```yaml
spec:
  evaluationInterval: 30s
  ruleSelector:
    matchLabels:
      monitoring: homelab
  ruleNamespaceSelector:
    matchLabels:
      kubernetes.io/metadata.name: trawl
```

Helm alert expressions filter by the **release namespace** and **rendered Service name** (including `fullnameOverride`). If you set `serviceMonitor.enabled: false`, supply those exact `namespace` and `service` target labels in your custom scrape configuration.

The chart's ServiceMonitor scrapes `/metrics` over HTTPS with `insecureSkipVerify: true` to accept `trawld`'s self-signed certificate. If your policy requires CA verification, deploy a separately managed ServiceMonitor that preserves the same `namespace` and `service` target labels.

### Keep namespace enforcement compatible

`prometheusRule.namespace` and `serviceMonitor.namespace` move the monitoring objects into another namespace (empty defaults to the release namespace), while the ServiceMonitor still discovers the Service in the release namespace.

If your Prometheus Operator sets `enforcedNamespaceLabel: namespace`, moving either object into `monitoring` can rewrite the `namespace` label on scraped samples or rule selectors from `trawl` to `monitoring`, causing the rules to match zero series. See the [Prometheus Operator API reference](https://prometheus-operator.dev/docs/api-reference/api/#monitoring.coreos.com/v1.CommonPrometheusFields).

Before overriding either namespace, verify how your Prometheus Operator enforces namespace labels. If your policy permits exemptions, place both objects in `monitoring` and exclude their exact names from enforcement:

```yaml
serviceMonitor:
  enabled: true
  namespace: monitoring
prometheusRule:
  enabled: true
  namespace: monitoring
  additionalLabels:
    monitoring: homelab
```

```yaml
spec:
  enforcedNamespaceLabel: namespace
  excludedFromEnforcement:
    - group: monitoring.coreos.com
      resource: prometheusrules
      namespace: monitoring
      name: trawl
    - group: monitoring.coreos.com
      resource: servicemonitors
      namespace: monitoring
      name: trawl
```

Replace `trawl` with your actual rendered resource name if you changed the release name or overrides, and never omit `name` (omitting it exempts all matching resources in that namespace). Also ensure both `ruleNamespaceSelector` and `serviceMonitorNamespaceSelector` select `monitoring`. If exemptions are prohibited, keep both monitoring objects in the workload namespace or work with your monitoring administrator to align label enforcement and verify scraped labels against rendered rule expressions.

## Inspect the affected target

Use the firing alert's target labels to identify the `trawld` instance and time window. Read daemon logs with `journalctl -u trawld --since '15 minutes ago'` on Debian or `kubectl logs` on the `trawld` container in Kubernetes. Keep filesystem paths and error details in restricted incident notes.

Inspect the raw counter on `/metrics` and compare it with Prometheus history. Always check daemon stdout and stderr when internal telemetry may be incomplete, because the telemetry flush path writes its own errors to stderr to avoid recursion. See [Health and troubleshooting](/operate/health/) for general serving checks and the [operations API reference](/reference/api/operations/) for metric inventories.

## Alert runbooks

### Syslog queue discard

**Trigger.** `TrawlSyslogQueueDiscard` fires when `trawl_syslog_events_dropped_total{reason}` increases over 10 minutes (unit: events). It cannot detect UDP packets dropped by the OS or network before receipt.

**Impact.** The syslog receiver abandoned events under one of two reasons tracked by the syslog batcher's own state:

- `queue_full`: the listener queue filled while the batcher was not blocked (UDP drops under slow batching), or the batcher closed during daemon shutdown (affecting both UDP and waiting TCP frames).
- `backpressure`: the batcher was blocked waiting on hot-buffer admission when UDP datagrams hit a full queue, or shutdown abandoned waiting TCP frames and buffered batcher events. See [Syslog delivery under load](/operate/ingestion/#syslog-delivery-under-load).

**Triage and fix.**

1. Compare this counter against `trawl_syslog_events_total{transport}` and read queue or shutdown messages in the `trawld` log.
2. For `backpressure`, triage [Ingest admission refusing](#ingest-admission-refusing) first. For `queue_full`, check for sender traffic bursts or a recent daemon shutdown.
3. Reduce sender load or resolve downstream storage bottlenecks before increasing traffic, and retain sender logs for reconciliation.

### Syslog WAL discard

**Trigger.** `TrawlSyslogWalDiscard` fires when `trawl_syslog_wal_events_discarded_total` increases over 10 minutes (unit: events).

**Impact.** A WAL write failed for a syslog batch group and `trawld` abandoned that group's events from normal ingestion. Successful sibling groups are unaffected. Temporary WAL bytes or sender copies may still exist.

**Triage and fix.**

1. Read the WAL error in `trawld`'s log and inspect the WAL filesystem's free space, mount state, and write permissions.
2. Preserve the WAL directory and any temporary files while investigating.
3. Fix the storage fault, confirm new syslog writes succeed, and reconcile sender copies before deciding whether to resend.

### Telemetry capacity discard

**Trigger.** `TrawlTelemetryCapacityDiscard` fires when `trawl_telemetry_events_dropped_total{reason=~"preinit_cap|buffer_cap"}` increases over 10 minutes (unit: events). It excludes `write_crashed` and `unmetered_cap` (which covers unmetered 5xx events past the 60-event-per-minute persistence cap that still reach stdout).

**Impact.** `trawld` dropped internal telemetry events either before the telemetry sink initialized (`preinit_cap`) or because the shared active-buffer, retry-queue, and in-flight memory budget filled (`buffer_cap`). Drops before metrics recorder installation are unrecorded, so a zero `preinit_cap` value does not prove zero startup drops.

**Triage and fix.**

1. Check the `reason` label alongside startup messages, telemetry drop logs, and `trawl_telemetry_wal_write_failures_total`.
2. Read stderr and the journal directly because stored internal telemetry is incomplete.
3. Fix any underlying WAL persistence problem, or dial back noisy debug `RUST_LOG` filters while keeping the default operational targets.

### Syslog write outcome uncertain

**Trigger.** `TrawlSyslogWriteOutcomeUncertain` fires when `trawl_syslog_write_tasks_failed_total` increases over 10 minutes (unit: failed flush tasks).

**Impact.** A background syslog flush task failed or panicked before reporting completion. Earlier groups or the active write may already have published WAL bytes, so the full batch size is not a confirmed loss count.

**Triage and fix.**

1. Search `trawld` logs for `syslog_flush_panic` and associated panic or task diagnostics.
2. Preserve WAL files and sender copies, and record the incident time window.
3. Fix the task failure and reconcile durable output before replaying anything, because blind replay can duplicate already-written events.

### Telemetry write outcome uncertain

**Trigger.** `TrawlTelemetryWriteOutcomeUncertain` fires when `trawl_telemetry_events_dropped_total{reason="write_crashed"}` increases over 10 minutes (unit: consumed in-memory batch events).

**Impact.** The background task handling a telemetry WAL write and publication crashed. WAL bytes may already exist on disk. The same crash also increments `trawl_telemetry_wal_write_failures_total`, so `TrawlTelemetryWalWriteFailure` can fire at the same time.

**Triage and fix.**

1. Read the `[trawl-telemetry] WAL write failed` stderr message and task diagnostics.
2. Preserve WAL files and compare both telemetry alert histories for the same target. Do not add the two counters together or assume permanent batch loss.
3. Fix the task failure and reconcile stored telemetry before any replay.

### HTTP persistence rejection

**Trigger.** `TrawlHttpPersistenceRejection` fires when `trawl_ingest_events_rejected_total{reason="wal_failure"}` increases over 10 minutes (unit: events in failed WAL groups).

**Impact.** `trawld` returned a redacted HTTP 500 because one or more WAL groups in an HTTP ingest request failed to persist (a failed environment directory fsync rejects all groups for that environment in the request). Other groups in the same request that succeeded remain accepted and published, so retrying the whole request duplicates those accepted groups.

**Triage and fix.**

1. Read daemon WAL errors and check the sender's retry and disk-buffer status.
2. Preserve sender buffers and any temporary WAL files while investigating.
3. Fix the storage fault and reconcile accepted sibling groups before running a controlled retry.

### Ingest events rejected

**Trigger.** `TrawlIngestEventsRejected` fires per `reason` when `trawl_ingest_events_rejected_total` increases over 10 minutes for any reason except `wal_failure`, `hot_buffer_full`, and `ingest_batch_too_large` (unit: events).

**Impact.** `trawld` rejected individual events that violated the [event contract](/reference/events/#rejection-reasons), stored the valid events in the same request, and listed rejections in the response body. Rejected events are never stored. Senders that inspect only HTTP status codes (such as Vector) log no error and do not retry them.

**Triage and fix.**

1. Check the `reason` label in [Rejection reasons](/reference/events/#rejection-reasons).
2. Locate the sender by querying `trawld`'s `ingest_rejections` warnings (or reading daemon stdout if `internal_telemetry` is disabled). Keep `samples` in restricted incident notes because they can quote rejected field values:

   ```bash
   trawl -p "$TRAWL_PROFILE" query 'service=trawld _producer=trawld event_type=ingest_rejections last=1h | table _time, user, rejected, reasons, samples'
   ```

3. If the sender uses Trawl's shipped Vector configuration and the reason is `invalid_chars` or `service_too_long`, restore the current config via [Upgrade the configuration](/getting-started/vector-integration/#upgrade-the-configuration) and verify zero rejections with [Preview a sample](/getting-started/vector-integration/#preview-a-sample). For other Vector reasons, follow [Troubleshoot delivery](/getting-started/vector-integration/#troubleshoot-delivery).
4. For custom HTTP senders, test a sample batch through [Ingest preview](/operate/ingestion/#ingest-preview) (which stores nothing and does not trigger this alert), fix the sender, and preview again until zero events are rejected.

### Telemetry WAL write failure

**Trigger.** `TrawlTelemetryWalWriteFailure` fires when `trawl_telemetry_wal_write_failures_total` increases over 10 minutes (unit: failed write attempts).

**Impact.** One or more telemetry WAL write attempts failed. Ordinary WAL errors retain the batch in memory for retry, while crashed tasks also fire `TrawlTelemetryWriteOutcomeUncertain`. Attempts and events are different units, so never subtract them.

**Triage and fix.**

1. Read telemetry write errors on stderr and inspect the WAL filesystem.
2. Compare `TrawlTelemetryCapacityDiscard` and `TrawlTelemetryWriteOutcomeUncertain`. Repeated retries can increment this counter without discarding retained events.
3. Fix the reported storage or task fault and verify subsequent telemetry writes succeed. The built-in retry path flushes retained batches automatically.

### WAL durability degraded

**Trigger.** `TrawlWalDurabilityDegraded` fires when `trawl_wal_durability_failures_total{operation="parent_directory_sync"}` increases over 10 minutes (unit: failed directory fsyncs).

**Impact.** `trawld` failed to fsync a WAL directory (either an environment directory after linking WAL files, or the WAL root or an ancestor before linking). Because `trawld` acknowledges writes only after fsync succeeds, every affected group is rejected. HTTP returns 500 (`TrawlHttpPersistenceRejection`), syslog discards the group (`TrawlSyslogWalDiscard`), and telemetry retains the batch unless file withdrawal failed or was non-durable (`TrawlTelemetryWalWriteFailure`). Before returning the error, `trawld` unlinks any linked files and fsyncs the directory again. If that withdrawal fsync also fails, one incident increments this counter twice.

**Triage and fix.**

1. Find `wal_dir_fsync_failed` in the log and inspect `cause_kind`. For an environment directory, also read `linked_files` and `withdrawn_files` (events for the WAL root or ancestors occur before linking and omit both counts, so skip steps 2 and 3). Enable `DEBUG` logging if you need the OS error string (see [Read the error text of a failure](/operate/health/#read-the-error-text-of-a-failure)).
2. If `withdrawn_files` is less than `linked_files`, check `left_visible` and `withdraw_cause_kind` on `wal_write_failed` (HTTP) or `pipeline_wal_write_failed` (syslog), or read stderr for telemetry (rate-limited to one line per minute). Files left visible in the WAL can still be compacted later, so retrying the HTTP request can duplicate rows (telemetry skips retry in this case).
3. If `withdrawn_files` is greater than `0`, check `withdrawal_durable`. If `false`, read `withdrawal_sync_cause_kind`. A power loss before the next directory sync could restore the unlinked files on reboot, causing compaction to merge rejected groups (telemetry skips retry here too).
4. Inspect storage and filesystem health and repair the fsync failure.

### Compaction operation failure

**Trigger.** `TrawlCompactionOperationFailure` fires per `operation` when `trawl_compaction_operation_failures_total{operation}` increases over 10 minutes (unit: failed attempts). See the [operations API reference](/reference/api/operations/) for all eight operation labels.

**Impact.** A compaction, rollup, recovery, or WAL-cleanup operation failed. Best-effort failures increment this counter even when the overall cycle succeeds, and one unreadable scan at a WAL or daily-rollup root counts once while healthy environments keep running. The dashboard's cumulative compaction error count mixes errors and quarantines and is not a failed-cycle count. Empty cycles, missing cold-start WAL roots, and intentional repin suppression do not increment this counter.

**Triage and fix.**

1. Match the `operation` label to `compaction_error`, `rollup_error`, recovery, or WAL-removal log entries on the affected target.
2. Inspect the reported path, `cause_kind` (enable `DEBUG` if needed via [Read the error text of a failure](/operate/health/#read-the-error-text-of-a-failure)), and retained WAL or rollup files. `NotFound` errors on file reads or publication can reflect races with retention.
3. Fix the permission, filesystem, or data fault while preserving evidence. For a latched publication-scan failure, review [Daily rollup](/architecture/recovery/#daily-rollup) before restarting, and preserve all recovery markers.

### File quarantine

**Trigger.** `TrawlFileQuarantine` fires per `kind` (`wal` or `parquet`) when `trawl_files_quarantined_total{kind}` increases over 10 minutes (unit: files isolated by a successful quarantine rename). Normal `.parquet.merged` retirements do not increment this counter.

**Impact.** `trawld` moved a corrupt or unreadable WAL or Parquet file out of active compaction into quarantine with its bytes intact.

**Triage and fix.**

1. Read `compaction_quarantine` or `rollup_quarantine` log lines to get the original and quarantine paths, and check for a companion `TrawlCompactionOperationFailure` alert.
2. Preserve both the quarantined file and any related source files for diagnosis and backup.
3. Diagnose the format or disk corruption before planning a controlled recovery. Never delete quarantined files automatically or replay uncertain writes blindly.

### Publication recovery blocked

**Trigger.** `TrawlPublicationRecoveryBlocked` fires when `trawl_publication_recovery_total{outcome=~"contradictory|failed"}` increases over 10 minutes (unit: publication markers).

**Impact.** Compaction writes a publication marker before publishing a Parquet file and deletes it after retiring the consumed WAL files (see [Crash recovery](/architecture/recovery/)). While a marker stays blocked:

- Its environment and service stop compacting, cleaning stale temporary files, running daily rollup for that day, and deleting that date under retention.
- Repin cutovers are rejected.
- Every failing compaction pass disables early pressure-driven compaction passes for **all** services until the fault clears, limiting draining to `[ingest] compaction_interval_secs`.
- If recovery could not resolve the marker at boot, queries, exports, and manual runs return 503 `corpus_recovering` (`restart_backlog`) and [Corpus unsettled](#corpus-unsettled) fires after 10 minutes.
- If the marker is invalid or unreadable, `trawld` also rejects new ingest for that environment and service (HTTP 500 `wal_failure`, syslog discard, telemetry retry). Valid contradictory markers do not block ingest.

Two outcomes fire this alert:

- `failed`: a filesystem error stopped recovery of the marker. Recovery retries on each compaction tick until the marker settles.
- `contradictory`: on-disk evidence contradicts the marker (for example, the canonical Parquet file lacks the marker's identity and the temporary output is gone). Recovery touches nothing and re-reports the marker on every tick until an operator resolves it, so the alert continues firing until resolved.

**Triage and fix.**

1. Find `publication_recovery_failed` in the `trawld` log to get the environment, service, marker path, and `reason` (`invalid_marker`, `not_regular_file`, `output_missing`, or `output_mismatch`) or `cause_kind` (enable `DEBUG` for filesystem error text via [Read the error text of a failure](/operate/health/#read-the-error-text-of-a-failure)). If the log omits service and marker path because a WAL directory listing failed, also check `TrawlCompactionOperationFailure` for `wal_root_scan` or `wal_environment_scan`.
2. For `failed`, fix the permission or storage error on the reported path. The next compaction tick completes the marker and resumes normal compaction.
3. For `contradictory`, stop `trawld` and preserve the marker, listed WAL files, and partition Parquet and temporary files. Determine what modified the partition (such as a manual edit, partial backup restore, or disk fault) and verify whether the listed WAL rows are already in the canonical Parquet file before touching the marker. Deleting a marker whose rows were already published causes compaction to duplicate them.
4. Once resolved, confirm the next compaction pass drains the scope (and logs `corpus_settled` if search had been rejected as `restart_backlog`).

### Ingest admission refusing

**Trigger.** `TrawlIngestAdmissionRefusing` fires when `trawl_hot_buffer_admission_refusals_total{kind="full"}` (summed across `producer`) increases in every 5-minute window for 10 consecutive minutes. Short bursts cleared by compaction and `oversized` single-request rejections do not fire it.

**Impact.** The hot buffer is full and rejects new reservations rather than evicting resident events. HTTP senders receive 503 `hot_buffer_full` and retry, syslog TCP stalls, syslog UDP drops with `reason="backpressure"`, and internal telemetry queues its batch. Already-admitted events remain visible, and `/api/v1/health` returns HTTP 200 with `ingest_capacity: refusing`.

**Triage and fix.**

1. Check `trawl_hot_buffer_admission_state` and `trawl_hot_buffer_oldest_batch_age_seconds`. If the oldest batch age keeps climbing, compaction is stuck. Follow [Hot buffer drain stalled](#hot-buffer-drain-stalled).
2. If the age stays near the compaction interval, senders are outpacing compaction. Compare `trawl_hot_buffer_events` and `trawl_hot_buffer_bytes` against `trawl_hot_buffer_max_events` and `trawl_hot_buffer_max_bytes` to find the tight cap. Also check `TrawlCompactionOperationFailure` and `TrawlPublicationRecoveryBlocked`, because a repeating compaction failure disables early pressure-driven draining for all services.
3. Read the `producer` label on the raw counter and check `http_failure` `WARN` logs with `cause_kind=hot_buffer_full` to identify affected senders.
4. Throttle senders or raise `[ingest] hot_buffer_max_events` or `hot_buffer_max_bytes` if host memory allows (see the [`[ingest]` reference](/reference/configuration/#ingest)).

### Hot buffer drain stalled

**Trigger.** `TrawlHotBufferDrainStalled` (`critical`) fires when `trawl_hot_buffer_oldest_batch_age_seconds` stays above `max(10 * trawl_compaction_interval_seconds, 60)` for 2 minutes (100 seconds at the default 10-second interval). Hydrated WAL batches measure age from their WAL filename timestamp, so restarting `trawld` does not reset the age.

**Impact.** Only compaction removes batches from the hot buffer. When draining stalls, the hot buffer fills and rejects new ingest while already-admitted events remain visible. Common causes are an unreachable app-state store, an active repin cutover, or a blocked [publication marker](#publication-recovery-blocked).

**Triage and fix.**

1. Read `compaction_error` and `publication_recovery_failed` in the `trawld` log and check `TrawlCompactionOperationFailure` and `TrawlPublicationRecoveryBlocked`.
2. Check `storage_db` in `/api/v1/health` and verify PostgreSQL connectivity for the app-state store.
3. Check for a running repin job with `trawl schema repin-status` (see [Repin a field](/operate/catalog/#repin-a-field)).
4. Resolve the blocker and verify `trawl_hot_buffer_oldest_batch_age_seconds` drops on the next scrape. Also check [Ingest admission refusing](#ingest-admission-refusing) to confirm ingest has resumed.

### Corpus unsettled

**Trigger.** `TrawlCorpusUnsettled` fires when `max without (reason) (trawl_corpus_unsettled)` stays above `0` for 10 minutes. Switching between reasons does not reset the 10-minute timer.

**Impact.** While the corpus is unsettled, `trawld` cannot guarantee exact single-counting of every stored event (see [Reads while the corpus is unsettled](/architecture/data-flow/#reads-while-the-corpus-is-unsettled)):

- Searches, exports, uncached field-value lookups, and manual report runs return 503 `corpus_recovering`.
- Scheduled reports pause and catch up once the corpus settles.
- Repin jobs fail with status `blocked`.
- Live tail, `/api/v1/health` (with `checks.corpus` naming the active reason), and `/metrics` continue working.

The `reason` label is either `restart_backlog` (pre-restart WAL files not yet proven covered) or `rollup_pending` (an unfinished daily rollup marker or failed rollup-marker scan, which takes precedence in health responses when both apply).

**Triage and fix.**

1. Read `checks.corpus` in `/api/v1/health` and inspect both series of `trawl_corpus_unsettled{reason}`.
2. For `restart_backlog`, inspect the `boot_hydration` log line from the last startup to see why WAL files stayed non-resident:
   - `capacity` or `examine_bound_hit=true`: backlog exceeded hot-buffer caps (for example, after lowering buffer limits across a restart). Compaction drains it automatically.
   - `oversized` or `undecodable`: compaction merges or quarantines the file.
   - `unreadable` or `unlisted`: check file type, permissions, and storage health on the WAL directory.
   - `claimed`: a pending publication marker blocks a service. Follow [Publication recovery blocked](#publication-recovery-blocked).
3. Inspect the `coverage_proof` event logged after each compaction pass (`settled`, `incomplete`, `marker_pending`, `too_many_candidates`, or `not_resident`). If `too_many_candidates` or `not_resident` persists while `trawl_wal_files` does not drop, compaction is stuck. Check `compaction_error`, `storage_db`, and [Hot buffer drain stalled](#hot-buffer-drain-stalled).
4. For `rollup_pending`, check `rollup_boot_recovery` (`ERROR`), `rollup_error`, and `TrawlCompactionOperationFailure` for `pending_rollup_scan` or `pending_rollup_recovery`. Fix the filesystem error so the next compaction pass retries and logs `publication_scan_recovered`. On a query-only node, restart `trawld` after fixing the error to clear a failed scan.
5. If `rollup_recovery_unresolved` appears at `ERROR`, automatic retries cannot clear it and compaction halts publication. Stop `trawld`, back up the data root, inspect `server.recovery.publication` via `trawld --doctor`, and follow [Resolve an unresolved rollup marker](/architecture/recovery/#resolve-an-unresolved-rollup-marker).

:::caution
Never delete WAL files or markers to clear an unsettled corpus. Deleting WAL files loses events, and deleting a publication marker can duplicate rows. The only exception is an unresolved rollup marker confirmed by `trawld --doctor`, removed strictly according to the recovery steps after stopping `trawld` and backing up the data root.
:::

When `trawl_corpus_unsettled` returns to `0` for both reasons, queries resume immediately and the next scheduler tick claims waiting windows.

## Additional operational checks

These two signals are not included in the 15 shipped Prometheus alert rules, but they are useful during sender onboarding and load tuning.

### Ingest repairs needing inspection

`trawld` logs an `ingest_repairs` warning for each HTTP ingest request that acknowledged at least one event with an actionable repair (such as `time.unparseable`, `time.out_of_range`, or `time.ahead_of_arrival` when a sender's timestamp is more than 15 minutes in the future due to a wrong clock or missing timezone). Actionable repairs mean no data was lost, though you should inspect the sender. Routine repairs such as `env.defaulted` and `host.from_peer` write no warning. See [Repair codes](/reference/events/#repair-codes) for every code's class.

1. Query recent `ingest_repairs` warnings (or read daemon stdout when `internal_telemetry` is off). Group by `key_id` because multiple keys can share a display `user`:

   ```bash
   trawl -p "$TRAWL_PROFILE" query 'service=trawld _producer=trawld event_type=ingest_repairs last=1h | table _time, user, key_id, repairs_actionable, actionable_codes, actionable_detail'
   ```

   `repairs_actionable` and `actionable_codes` count code occurrences across acknowledged events (`actionable_detail` lists up to eight `service/code:count` pairs, with omitted counts in `actionable_detail_omitted_pairs` and `actionable_detail_omitted_occurrences`).

2. Run a sample payload from that sender through [Ingest preview](/operate/ingestion/#ingest-preview) to see the exact repair codes and offending fields without storing events.
3. Fix the sender and re-run the preview until the actionable codes clear. For `field.stamp_claimed` (where a sender sent `_ingested`, `_repairs`, `_producer`, or `_trawl_wal_file`), `trawld` keeps its own stamp and moves the sender's value to the bare field name (such as `ingested`), or drops it with `field.reserved_prefix_collision` if the bare field already exists.

`ingest_repairs` warnings are bounded by each key's `[server.rate_limit] ingest_rpm` cap (one warning per request). Repaired events stay stored with their repair codes in `_repairs`.

### Net run caps full

Scheduled and manual report runs share bounded concurrency leases. Hitting a lease cap is normal load shaping rather than a failure, so Trawl ships no default alert rule for it. To monitor saturation, compare `trawl_net_run_leases_in_use{origin}` with `trawl_net_run_lease_limit{origin}` and pick a duration matching your schedule cadence:

- When `origin="scheduled"` is at its limit, due schedules wait for a later poll and coalesce missed windows into one run.
- When `origin="manual"` is at its limit, manual **Run now** requests return HTTP 429 `manual_run_busy` until an active manual run finishes.

Because a run keeps its lease until its DuckDB worker finishes (even after timing out), a full lease cap with no `running` rows in `/api/v1/runs` points to retained work. Check `trawl_query_permits_retained` and `/api/v1/queries` (see [Inspect capacity](/operate/health/#inspect-capacity)), and see the [reports API reference](/reference/api/reports/) for run limits.
