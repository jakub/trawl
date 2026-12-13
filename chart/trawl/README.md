# Trawl Helm chart

Deploys a single-replica `trawld` StatefulSet, a `trawl-web` sidecar for the browser UI, a Service, and optional Ingress, HTTPRoute, ServiceMonitor, PrometheusRule, and crash-dump PVC resources. `trawld` is single-node by design, so this chart never scales above one replica.

## Quick start

You need Kubernetes 1.26 or later, Helm 3 or later, a StorageClass providing `ReadWriteOnce` volumes, PostgreSQL with the `fleet` and `trawl` databases from [Provision the databases](https://trawl.sh/operate/deployment/#provision-the-databases), a Secret (`fleet-db`) with the Fleet DSN under key `DATABASE_URL`, and a Secret (`trawl-db`) with the Trawl DSN under key `TRAWL_DATABASE_URL`.

This quick start reaches the browser UI over a local port-forward at `http://localhost:8090` with insecure cookies enabled. Behind an ingress or reverse proxy, use an HTTPS origin and keep `web.allowInsecureCookies=false`.

```bash
helm upgrade --install trawl oci://ghcr.io/jakub/charts/trawl \
  --namespace trawl --create-namespace \
  --set auth.database.existingSecret=fleet-db \
  --set storage.database.existingSecret=trawl-db \
  --set-string 'web.publicOrigins[0]=http://localhost:8090' \
  --set web.allowInsecureCookies=true

kubectl port-forward --namespace trawl svc/trawl 5514:5514 8090:8090
```

Open `http://localhost:8090` and sign in with a personal API key from [Create roles and keys](https://trawl.sh/operate/access/#create-roles-and-keys). `web.publicOrigins` is required whenever `web.enabled` is true. Set `web.enabled=false` for an API-only installation.

For a production values file, HTTPS ingress, and verification steps, see [Deploy on Kubernetes](https://trawl.sh/operate/deploy-kubernetes/#install-with-helm).

## Install from a source checkout

When installing from `./chart/trawl` instead of the published OCI chart, set `image.tag` explicitly to an image built from the matching Git revision:

```bash
--set-string image.tag="$TRAWL_IMAGE_TAG"
```

Published OCI release charts set `image.tag` to their matching release image automatically.

## Daemon API certificates

The chart supports three API TLS modes through `tls.mode`:

- **`auto` (default).** `trawld` generates a self-signed certificate under `tls/cert.pem` on the data volume and writes its key to `tls-key/`. An `init-tls-dir` init container initializes `tls/` with the `trawld` UID so `trawl-web` can mount `tls/` read-only without blocking `trawld` from writing `cert.pem`.
- **`secret`.** Mounts an existing TLS Secret (`tls.secretName`) containing `tls.crt` and `tls.key` in the release namespace.
- **`certManager`.** Creates a `cert-manager.io/v1` Certificate named `<fullname>-tls` backed by an existing `Issuer` (release namespace) or `ClusterIssuer` (cluster-scoped). The chart installs neither cert-manager nor an issuer.

`trawl-web` connects to `trawld` over pod loopback and always verifies the `trawld` certificate. In `secret` and `certManager` modes, set `tls.upstreamCa` (`secret`, `system`, or a mounted CA path) and verify the DNS name (`tls.upstreamServerName` is required for `secret` and optional for `certManager`). Browser ingress TLS is configured separately through `ingress.tls`.

For complete YAML examples, cert-manager wait commands, and client trust checks, see [Configure the daemon API certificate](https://trawl.sh/operate/deploy-kubernetes/#configure-the-daemon-api-certificate).

## Operational alerts

The chart can create a `PrometheusRule` and a `ServiceMonitor` for an existing Prometheus Operator installation. Both are disabled by default and independent of each other.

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

All 15 alert rules default to enabled (`TrawlHotBufferDrainStalled` defaults to `severity: critical`, and the other 14 default to `severity: warning`). Each alert entry under `prometheusRule.alerts` accepts only `enabled` and a static nonblank `severity` string without `{{` or `}}`. Rule expressions always select `namespace=<release namespace>` and `service=<rendered Service name>`, and `prometheusRule.additionalLabels` attaches discovery labels to the `PrometheusRule` resource so your Prometheus `ruleSelector` matches it.

For the full list of 15 alerts, runbooks, PromQL behavior, and `enforcedNamespaceLabel` guidance, see [Operational alerts](https://trawl.sh/operate/operational-alerts/) and [Keep namespace enforcement compatible](https://trawl.sh/operate/operational-alerts/#keep-namespace-enforcement-compatible). Plain Prometheus users can load [trawl.rules.yml](../../monitoring/prometheus/trawl.rules.yml) directly.

## Values

### Image and service

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `image.repository` | string | `ghcr.io/jakub/trawl` | Container image repository. |
| `image.tag` | string | `""` in source, release version in OCI packages | Image tag matching the chart revision. |
| `image.pullPolicy` | string | `IfNotPresent` | Image pull policy. |
| `imagePullSecrets` | list | `[]` | Image pull secrets for the pod. |
| `nameOverride` | string | `""` | Overrides the chart name in resource names. |
| `fullnameOverride` | string | `""` | Overrides the full resource name. |
| `service.type` | string | `ClusterIP` | Kubernetes Service type. |
| `service.port` | int | `5514` | `trawld` HTTPS API port. |
| `service.webPort` | int | `8090` | `trawl-web` HTTP port, published when `web.enabled` is true. |
| `service.annotations` | object | `{}` | Service annotations. |
| `service.syslog.enabled` | bool | `false` | Publish syslog ports on the Service (requires `config.syslog.enabled`). |
| `service.syslog.udpPort` | int | `1514` | Syslog UDP port. |
| `service.syslog.tcpPort` | int | `1514` | Syslog TCP port. |
| `persistence.enabled` | bool | `true` | Must stay `true` because the chart requires a PVC for data and TLS files. |
| `persistence.storageClass` | string | `""` | StorageClass name, or empty for the cluster default. |
| `persistence.size` | string | `50Gi` | Data PVC size. |
| `persistence.accessModes` | list | `[ReadWriteOnce]` | PVC access modes. |
| `resources` | object | cpu `250m`, memory `1Gi` to `8Gi` | `trawld` container requests and limits (no CPU limit). |
| `extraEnv` | list | `[]` | Extra environment variables for the `trawld` container. |
| `logLevel` | string | `trawl_server=info,trawld=info,fleet_auth=info,auth.backend=info,storage.backend=info,preauth.transport=info` | `RUST_LOG` filter for `trawld` (keep all six targets). |
| `serviceAccount.create` | bool | `true` | Create a ServiceAccount for the pod. |
| `serviceAccount.annotations` | object | `{}` | ServiceAccount annotations. |
| `serviceAccount.name` | string | `""` | ServiceAccount name, or empty to derive from the release. |
| `podAnnotations` | object | `{}` | Pod annotations. |
| `podSecurityContext` | object | uid, gid, and fsGroup `1000` | Pod security context. |
| `securityContext` | object | read-only rootfs, non-root, drop all capabilities | Container security context for `trawld`. |
| `nodeSelector` | object | `{}` | Pod node selector. |
| `tolerations` | list | `[]` | Pod tolerations. |
| `affinity` | object | `{}` | Pod affinity rules. |

### Ingress and Gateway

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `ingress.enabled` | bool | `false` | Create an Ingress resource. |
| `ingress.backend` | string | `web` | `web` targets `trawl-web` over HTTP, while `trawld` targets HTTPS (add `nginx.ingress.kubernetes.io/backend-protocol: "HTTPS"`). |
| `ingress.className` | string | `""` | IngressClass name. |
| `ingress.annotations` | object | `{}` | Ingress annotations. |
| `ingress.hosts` | list | `trawl.local` at `/` | Ingress host and path rules. |
| `ingress.tls` | list | `[]` | Ingress TLS certificate entries. |
| `httpRoute.enabled` | bool | `false` | Create a Gateway API HTTPRoute. |
| `httpRoute.backend` | string | `web` | `web` targets `trawl-web` over HTTP, while `trawld` targets HTTPS (requires a `BackendTLSPolicy`). |
| `httpRoute.parentRef.name` | string | `""` | Target Gateway name. |
| `httpRoute.parentRef.namespace` | string | `""` | Target Gateway namespace. |
| `httpRoute.parentRef.sectionName` | string | `websecure` | Target Gateway listener name. |
| `httpRoute.hostnames` | list | `[]` | Hostnames matched by the HTTPRoute. |

### TLS

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `tls.mode` | string | `auto` | API TLS mode: `auto` (self-signed), `secret` (existing Secret), or `certManager` (Certificate `<fullname>-tls`). |
| `tls.secretName` | string | `""` | Existing TLS Secret name when `tls.mode` is `secret`. |
| `tls.certManager.issuerRef.name` | string | `""` | Existing issuer name when `tls.mode` is `certManager`. |
| `tls.certManager.issuerRef.kind` | string | `ClusterIssuer` | Issuer kind: `Issuer` (release namespace) or `ClusterIssuer`. |
| `tls.certManager.issuerRef.group` | string | `cert-manager.io` | cert-manager issuer API group. |
| `tls.certManager.dnsNames` | list | `[]` | Required DNS SANs for `certManager`, covering any API ingress or HTTPRoute hosts. |
| `tls.upstreamServerName` | string | `""` | Non-wildcard DNS name `trawl-web` verifies against `trawld` over loopback (required for `secret`, optional for `certManager`). |
| `tls.upstreamCa` | string | `""` | CA `trawl-web` trusts in `secret` and `certManager` modes: `secret`, `system`, or an absolute path. |

### Database and web proxy

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `auth.database.existingSecret` | string | `""` | Required Secret containing the Fleet PostgreSQL DSN. |
| `auth.database.existingSecretKey` | string | `DATABASE_URL` | Secret key injected into `init-auth` (`DATABASE_URL`) and `trawld` (`FLEET_DATABASE_URL` and `DATABASE_URL`). |
| `storage.database.existingSecret` | string | `""` | Required Secret containing the Trawl app-state PostgreSQL DSN. |
| `storage.database.existingSecretKey` | string | `TRAWL_DATABASE_URL` | Secret key injected into `trawld` as `TRAWL_DATABASE_URL`. |
| `initAuth.enabled` | bool | `true` | Run `fleet-admin migrate` in an init container on every pod start. |
| `initAuth.resources` | object | cpu `50m`, memory `64Mi` to `128Mi` | Init container resource requests and limits. |
| `web.enabled` | bool | `true` | Run the `trawl-web` browser proxy sidecar. |
| `web.bindAddr` | string | `0.0.0.0:8090` | `[web] bind_addr` listen address inside the pod. |
| `web.publicOrigins` | list | `[]` | Required browser origins when `web.enabled` is true, rendered to `[web] public_origins` and `FLEET_SESSION_PUBLIC_ORIGINS`. |
| `web.sessionTtlSecs` | int | `86400` | `[web] session_ttl_secs` browser session lifetime. |
| `web.allowInsecureCookies` | bool | `false` | `[web] allow_insecure_cookies` (enable only for plain HTTP local trials). |
| `web.sharedDomain` | string | `""` | `[web] shared_domain` parent cookie domain shared across Fleet apps. |
| `web.mcp.enabled` | bool | `false` | Serve MCP over stateless HTTP on its own sidecar port (`[web.mcp]`). Requires `web.enabled`. |
| `web.mcp.port` | int | `8091` | MCP listener port, rendered to `[web.mcp] bind_addr` as `0.0.0.0:<port>`. |
| `web.mcp.allowedHosts` | list | `[]` | Required `Host` header values when `web.mcp.enabled` is true, rendered to `[web.mcp] allowed_hosts`. A bare host matches any port. |
| `web.mcp.toolTimeoutSecs` | int | `50` | `[web.mcp] tool_timeout_secs`, 1 to 59. |
| `web.mcp.timezone` | string | `UTC` | `[web.mcp] timezone`: `UTC`, `local`, or a `±HH:MM` offset. |
| `web.mcp.exposeOnMainService` | bool | `false` | Publish the MCP port on the main Service instead of a separate ClusterIP Service `<fullname>-mcp`. For full names longer than 59 characters, the Service uses the first 45 characters (minus a trailing hyphen), a hyphen, the first eight hex digits of the full name’s SHA-256 and `-mcp`. |
| `web.resources` | object | cpu `50m`, memory `64Mi` to `512Mi` | `trawl-web` sidecar requests and limits. |
| `web.runAsUser` | int | `1001` | Sidecar UID, distinct from `trawld` so `trawl-web` cannot read the private key. |
| `web.extraEnv` | list | `[]` | Extra sidecar environment variables (restrict write access because overrides can bypass certificate pinning). |
| `web.extraVolumes` | list | `[]` | Extra pod volumes, such as a ConfigMap providing a custom CA file. |
| `web.extraVolumeMounts` | list | `[]` | Extra sidecar volume mounts (mount directories rather than `subPath`, and never mount `trawld` secrets). |
| `web.logLevel` | string | `trawl_web=info,fleet_auth=info` | `RUST_LOG` filter for `trawl-web` (keep both targets). |
| `web.cookieSecret.existingSecret` | string | `""` | Existing Secret with a 32-byte session cookie key, or empty to auto-generate and preserve across upgrades. |
| `web.cookieSecret.existingSecretKey` | string | `cookie.key` | Key inside the cookie Secret. |

### Monitoring and crash dumps

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `serviceMonitor.enabled` | bool | `false` | Create a Prometheus Operator ServiceMonitor scraping `/metrics` over HTTPS. |
| `serviceMonitor.interval` | string | `30s` | Metrics scrape interval. |
| `serviceMonitor.scrapeTimeout` | string | `10s` | Metrics scrape timeout. |
| `serviceMonitor.namespace` | string | `""` | ServiceMonitor namespace, or empty for the release namespace. |
| `prometheusRule.enabled` | bool | `false` | Create the 15 operational alert rules independently of `serviceMonitor.enabled`. |
| `prometheusRule.namespace` | string | `""` | `PrometheusRule` object namespace (does not alter workload label selectors). |
| `prometheusRule.additionalLabels` | map of strings | `{}` | Discovery labels added to the `PrometheusRule` resource metadata. |
| `prometheusRule.alerts.<alert>.enabled` | bool | `true` | Enable or disable a specific alert rule by name. |
| `prometheusRule.alerts.<alert>.severity` | string | `warning` (`critical` for `TrawlHotBufferDrainStalled`) | Static severity label string without template delimiters. |
| `crashDump.enabled` | bool | `false` | Capture minidumps on fatal signals and add `CAP_SYS_PTRACE` to `trawld`. See [Crash dumps](https://trawl.sh/reference/crash-dumps/). |
| `crashDump.size` | string | `2Gi` | Crash-dump PVC size. |
| `crashDump.storageClass` | string | `""` | Crash-dump StorageClass, or empty for the cluster default. |
| `crashDump.mountPath` | string | `/var/lib/trawl/cores` | Mount path passed as `TRAWL_CRASH_DUMP_DIR` (cannot overlap `tls/` or `tls-key/`). |
| `crashDump.retain` | int | `10` | Maximum dump files kept, passed as `TRAWL_CRASH_DUMP_RETAIN`. |

### Daemon configuration

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `config.server.httpAddr` | string | `0.0.0.0:5514` | `[server] http_addr` listen address. |
| `config.server.timeoutSecs` | int | `30` | `[server] timeout_secs` query execution deadline. |
| `config.server.maxConcurrentQueries` | string | `""` | `[server] max_concurrent_queries` (empty defaults to CPU count, capped at 8). |
| `config.server.maxResultRows` | int | `100000` | `[server] max_result_rows` query row limit. |
| `config.server.maxExportRows` | int | `1000000` | `[server] max_export_rows` export row limit. |
| `config.server.maxRequestBodyBytes` | string | `128K` | `[server] max_request_body_bytes` maximum non-ingest HTTP body size. |
| `config.server.maxConcurrentRequests` | int | `32` | `[server] max_concurrent_requests` regular HTTP concurrency limit (1 to 65536), alongside fixed allowances of 3 for probes and 4 for query control. |
| `config.server.shutdownDrainSecs` | int | `30` | `[server] shutdown_drain_secs` (pod `terminationGracePeriodSeconds` is this value plus 30). |
| `config.server.maxSseConnections` | int | `32` | `[server] max_sse_connections` concurrent live-tail and SSE limit. |
| `config.server.tlsReloadIntervalSecs` | int | `300` | `[server] tls_reload_interval_secs` certificate reload interval for `secret` and `certManager` modes. |
| `config.server.corsAllowedOrigins` | list | `[]` | `[server] cors_allowed_origins` allowed CORS origins. |
| `config.server.schemaCacheTtlSecs` | int | `60` | `[server] schema_cache_ttl_secs` field catalog cache TTL. |
| `config.server.maxQueryHistory` | int | `1000` | `[server] max_query_history` stored query history entries. |
| `config.server.rateLimit.defaultRpm` | int | `100` | `[server.rate_limit] default_rpm` API requests per minute per key (`0` disables). |
| `config.server.rateLimit.ingestRpm` | int | `1000` | `[server.rate_limit] ingest_rpm` `/api/v1/ingest` requests per minute per key (`0` disables). |
| `config.server.queryScratchDir` | string | `""` | `[server] query_scratch_dir` on `/var/lib/trawl` (empty uses `<config.data.path>.query-scratch`). |
| `config.server.querySpillMaxBytes` | string | `4GiB` | `[server] query_spill_max_bytes` shared DuckDB temporary spill limit in scratch. |
| `config.server.queryMemoryLimit` | string | `2GiB` | `[server] query_memory_limit` DuckDB query database memory cap. |
| `config.server.queryThreads` | int | `4` | `[server] query_threads` DuckDB query worker thread count. |
| `config.server.resultsDir` | string | `""` | `[server] results_dir` on `/var/lib/trawl` for captured results (empty uses `<config.data.path>.results`). |
| `config.server.linkOrigin` | string | `""` | `[server] link_origin` public origin prepended to generated Search links (must be HTTPS or loopback HTTP). |
| `config.capture` | map | `{}` | `[capture]` map rendered verbatim for captured-result limits (see `values.yaml` for defaults). |
| `config.investigation` | map | `{}` | `[investigation]` map rendered verbatim for investigation evidence budgets (see `values.yaml` for defaults). |
| `config.data.path` | string | `/var/lib/trawl/data` | `[data] path` data directory under `/var/lib/trawl` with no `..` components. |
| `config.auth.auditIntervalSecs` | int | `30` | `[auth] audit_interval_secs` auth audit flush interval. |
| `config.ingest.enabled` | bool | `true` | `[ingest] enabled` toggle for HTTP and syslog ingestion. |
| `config.ingest.maxBodyBytes` | string | `16M` | `[ingest] max_body_bytes` maximum ingest payload size. |
| `config.ingest.walDir` | string | `""` | `[ingest] wal_dir` under `/var/lib/trawl`, separate from scratch, results, crash dumps, and repin roots (empty uses `{data.path}/wal`). |
| `config.ingest.compactionIntervalSecs` | int | `10` | `[ingest] compaction_interval_secs` hot-buffer compaction interval. |
| `config.ingest.compactionMemoryLimit` | string | `1GiB` | `[ingest] compaction_memory_limit` DuckDB memory limit for compaction, rollup, conform, and repin databases. |
| `config.ingest.internalTelemetry` | bool | `true` | `[ingest] internal_telemetry` self-logging toggle. |
| `config.ingest.dailyRollup` | bool | `true` | `[ingest] daily_rollup` daily Parquet compaction toggle. |
| `config.ingest.eventBusCapacity` | int | `4096` | `[ingest] event_bus_capacity` internal live-tail bus capacity. |
| `config.ingest.hotBufferMaxEvents` | int | `100000` | `[ingest] hot_buffer_max_events` hot-buffer event limit. |
| `config.ingest.hotBufferMaxBytes` | string | `100M` | `[ingest] hot_buffer_max_bytes` hot-buffer byte limit. |
| `config.ingest.statsIntervalSecs` | int | `60` | `[ingest] stats_interval_secs` ingest statistics log interval. |
| `config.ingest.telemetryFlushIntervalSecs` | int | `1` | `[ingest] telemetry_flush_interval_secs` internal telemetry flush interval. |
| `config.ingest.severityFrom` | list | `[severity, severity_text, level]` | `[ingest] severity_from` candidate severity field names or `{field, dialect}` entries (`otel` or `syslog`). |
| `config.ingest.timeFrom` | list | `[_time, timestamp, "@timestamp"]` | `[ingest] time_from` candidate timestamp field names (must include `_time`). |
| `config.retention.maxAgeDays` | int | `90` | `[retention] max_age_days` default retention age (`0` retains until disk pressure). |
| `config.retention.minFreeDiskBytes` | string | `6GiB` | `[retention] min_free_disk_bytes` free-space floor (`0` disables). Keep above `querySpillMaxBytes`. |
| `config.retention.retentionIntervalSecs` | int | `3600` | `[retention] retention_interval_secs` retention sweep interval. |
| `config.retention.envs` | map | `{}` | Per-environment `max_age_days` overrides rendered as `[retention.env.<name>]`. |
| `config.syslog.enabled` | bool | `false` | `[syslog] enabled` toggle for syslog ingestion. |
| `config.syslog.udpAddr` | string | `0.0.0.0:1514` | `[syslog] udp_addr` UDP listen address. |
| `config.syslog.udpEnabled` | bool | `true` | `[syslog] udp_enabled` UDP listener toggle. |
| `config.syslog.tcpAddr` | string | `0.0.0.0:1514` | `[syslog] tcp_addr` TCP listen address. |
| `config.syslog.tcpEnabled` | bool | `true` | `[syslog] tcp_enabled` TCP listener toggle. |
| `config.syslog.maxTcpConnections` | int | `256` | `[syslog] max_tcp_connections` concurrent syslog TCP limit. |
| `config.syslog.batchIntervalMs` | int | `500` | `[syslog] batch_interval_ms` syslog batch flush interval. |
| `config.syslog.batchMaxEvents` | int | `1000` | `[syslog] batch_max_events` maximum events per syslog batch. |
| `config.syslog.defaultService` | string | `syslog` | `[syslog] default_service` fallback service name. |
| `config.syslog.tcpIdleTimeoutSecs` | int | `60` | `[syslog] tcp_idle_timeout_secs` idle TCP connection timeout. |
| `config.syslog.maxEventsPerConnection` | int | `100000` | `[syslog] max_events_per_connection` per-connection event limit. |
| `config.syslog.allowCidrs` | list | `[]` | `[syslog] allow_cidrs` permitted sender CIDR blocks. |
| `config.syslog.sourceServiceMap` | map | `{}` | `[syslog] source_service_map` mapping source IPs to service names. |
| `config.syslog.defaultTimezone` | string | `""` | `[syslog] default_timezone` IANA zone for naive timestamps (empty uses UTC). |
| `config.syslog.senderTimezones` | map | `{}` | `[syslog] sender_timezones` mapping peer IPs to IANA timezones. |
| `config.syslog.channelCapacity` | int | `10000` | `[syslog] channel_capacity` internal syslog queue capacity. |
| `config.scheduler.enabled` | bool | `true` | `[scheduler] enabled` toggle for scheduled reports. |
| `config.scheduler.pollIntervalSecs` | int | `10` | `[scheduler] poll_interval_secs` schedule poll interval. |
| `config.scheduler.maxRunsPerSchedule` | int | `100` | `[scheduler] max_runs_per_schedule` finished runs kept per schedule (1 to 18446744073709551615). Quote integers at or above 2^53 as strings. |
| `config.scheduler.reportRetentionDays` | int | `30` | `[scheduler] report_retention_days` finished run retention in days (1 to 36500). |
| `config.scheduler.maxCatchupIntervals` | int | `24` | `[scheduler] max_catchup_intervals` maximum missed intervals run after downtime. |
