---
title: Deploy on Kubernetes
description: Deploy trawld and trawl-web on Kubernetes with the official Helm chart, configure API TLS, and size storage and memory.
---

The official Helm chart deploys a single-replica StatefulSet with `trawld`, the `trawl-web` sidecar, a PersistentVolumeClaim, and optional Ingress, Gateway API HTTPRoute, ServiceMonitor, and PrometheusRule resources.

Before you start, you need Kubernetes 1.26 or later, Helm 3 or later, a StorageClass that provides `ReadWriteOnce` volumes, and the `fleet` and `trawl` PostgreSQL databases from [Provision the databases](/operate/deployment/#provision-the-databases) reachable from the cluster.

## Install with Helm

1. Create the `trawl` namespace and one Secret for each database DSN. The key names match the chart defaults for `auth.database.existingSecretKey` and `storage.database.existingSecretKey`:

   ```bash
   kubectl create namespace trawl
   install -m 0600 /dev/null fleet.dsn &&
     read -r -s -p 'Fleet DSN: ' dsn && printf '%s' "$dsn" > fleet.dsn; echo
   install -m 0600 /dev/null trawl.dsn &&
     read -r -s -p 'Trawl DSN: ' dsn && printf '%s' "$dsn" > trawl.dsn; echo
   unset dsn
   kubectl -n trawl create secret generic fleet-db --from-file=DATABASE_URL=fleet.dsn
   kubectl -n trawl create secret generic trawl-db --from-file=TRAWL_DATABASE_URL=trawl.dsn
   rm fleet.dsn trawl.dsn
   ```

   Using `install -m 0600`, `read`, and `printf` keeps credentials out of `kubectl` command arguments and shell history.

2. Create `trawl-values.yaml`. `web.publicOrigins` is required whenever `web.enabled` is true because the chart never derives origins from ingress hostnames:

   ```yaml
   auth:
     database:
       existingSecret: fleet-db
   storage:
     database:
       existingSecret: trawl-db
   web:
     enabled: true
     publicOrigins:
       - https://trawl.example.com
   ingress:
     enabled: true
     className: nginx
     hosts:
       - host: trawl.example.com
         paths:
           - path: /
             pathType: Prefix
     tls:
       - secretName: trawl-browser-tls
         hosts:
           - trawl.example.com
   persistence:
     size: 50Gi
   ```

   This ingress targets `trawl-web` on port 8090. API clients and Vector connect to `trawld` on port 5514, either in-cluster at `https://trawl.trawl.svc.cluster.local:5514` or externally through a second ingress with `ingress.backend: trawld`. See the [chart README](https://github.com/jakub/trawl/blob/{{release.tag}}/chart/trawl/README.md) for the full list of values.

   If your ingress controller does not provision `trawl-browser-tls` automatically, create the browser TLS Secret before installing:

   ```bash
   kubectl -n trawl create secret tls trawl-browser-tls \
     --cert=browser.crt --key=browser.key
   ```

   If your cluster routes traffic with Gateway API instead of Ingress, replace the `ingress` block with `httpRoute`. The default `backend: web` targets `trawl-web` and lets the gateway terminate browser TLS:

   ```yaml
   httpRoute:
     enabled: true
     backend: web
     parentRef:
       name: public-gateway
       namespace: gateway
       sectionName: websecure
     hostnames:
       - trawl.example.com
   ```

   Setting `backend: trawld` routes to the HTTPS API instead and requires a `BackendTLSPolicy` that trusts the `trawld` certificate.

3. Install the chart from the OCI registry:

   ```bash
   helm upgrade --install trawl oci://ghcr.io/jakub/charts/trawl \
     --namespace trawl -f trawl-values.yaml --version {{release.version}}
   ```

   The `init-auth` init container runs `fleet-admin migrate` on every pod start, and `trawld` migrates the `trawl` app-state database automatically at startup.

4. Wait for the StatefulSet rollout to finish:

   ```bash
   kubectl -n trawl rollout status statefulset/trawl
   kubectl -n trawl get pod trawl-0
   ```

   Confirm that `trawl-0` reports `2/2` containers ready (`trawld` and `trawl-web`). Next, [verify the installation](/operate/deployment/#verify-the-installation) (use `kubectl -n trawl port-forward svc/trawl 5514:5514` if port 5514 is not exposed outside the cluster).

### Configure the daemon API certificate

The chart defaults to `tls.mode: auto`, where `trawld` generates a self-signed certificate. To serve a certificate trusted by API clients and log shippers, add one of the `tls` blocks below to `trawl-values.yaml` before installing.

The `trawl-web` sidecar connects to `trawld` over pod loopback and always verifies the `trawld` certificate. Each mode below also configures what `trawl-web` trusts. The sidecar runs as `web.runAsUser` (`1001` by default), a different UID from `trawld` so the sidecar cannot read the private key.

#### Keep the generated certificate

`tls.mode: auto` requires no extra settings:

```yaml
tls:
  mode: auto
```

`trawld` writes `cert.pem` to `tls/` beside its data directory on the PVC and writes the private key to `tls-key/`. The chart mounts only `tls/` read-only into `trawl-web` and sets `[web] upstream_ca_path` to `cert.pem`. On first boot, `trawl-web` returns `503` until `trawld` writes `cert.pem`, then loads the certificate automatically without a restart.

#### Mount an existing TLS Secret

Obtain a certificate and private key covering the DNS names or IP addresses your clients connect to. When `web.enabled` is true, the certificate must include at least one DNS name for `trawl-web` to verify. Create a TLS Secret in namespace `trawl` with the issuing CA in `ca.crt`:

```bash
kubectl -n trawl create secret generic trawl-api-tls --type=kubernetes.io/tls \
  --from-file=tls.crt=api.crt --from-file=tls.key=api.key --from-file=ca.crt=ca.crt
```

```yaml
tls:
  mode: secret
  secretName: trawl-api-tls
  upstreamServerName: api.example.com
  upstreamCa: secret
```

The chart mounts `tls.crt` and `tls.key` at `/etc/trawl/tls/` inside `trawld`, and mounts only `ca.crt` at `/etc/trawl/upstream-ca/` inside `trawl-web`. `trawl-web` connects to `127.0.0.1:5514` while verifying TLS against `api.example.com`, so that hostname does not need to resolve inside the pod. `tls.upstreamServerName` is required in `secret` mode and must be a single non-wildcard DNS name from the certificate. Until the Secret contains `ca.crt`, `trawl-web` returns `503`.

#### Request a certificate through cert-manager

Your cluster must already have cert-manager and an issuer authorized for the requested DNS names. The chart creates neither. The example below uses an existing private `ClusterIssuer` named `homelab-ca` because public ACME issuers cannot sign internal cluster DNS names:

```yaml
tls:
  mode: certManager
  certManager:
    issuerRef:
      name: homelab-ca
      kind: ClusterIssuer
      group: cert-manager.io
    dnsNames:
      - api.example.com
      - trawl.trawl.svc.cluster.local
  upstreamCa: secret
```

An `Issuer` must exist in the release namespace, while a `ClusterIssuer` is cluster-scoped (`issuerRef.namespace` is not supported). Use `tls.mode: secret` for certificates that need IP address SANs. Wildcard entries match one DNS label only (`*.example.com` covers `api.example.com`, not `example.com` or `deep.api.example.com`).

A CA or self-signed issuer populates `ca.crt` in the generated Secret, which `upstreamCa: secret` pins. `trawl-web` verifies the first non-wildcard entry in `dnsNames` (`api.example.com` above) unless you set `tls.upstreamServerName` explicitly.

For release `trawl`, the chart creates Certificate `trawl-tls` in namespace `trawl`, and cert-manager writes Secret `trawl-tls`. Do not reuse `trawl-tls` for database credentials or browser cookies. After `helm upgrade --install`, wait for issuance:

```bash
kubectl -n trawl wait certificate/trawl-tls --for=condition=Ready --timeout=120s
kubectl -n trawl describe certificate trawl-tls
kubectl -n trawl rollout status statefulset/trawl
```

The pod stays pending until the TLS Secret exists. The chart verifies that `dnsNames` covers any configured API ingress or HTTPRoute hosts, but does not configure DNS or install the CA on clients. See the [cert-manager Certificate documentation](https://cert-manager.io/docs/usage/certificate/) for issuance and renewal details.

#### Choose the CA the sidecar trusts

In `secret` and `certManager` modes, `tls.upstreamCa` is required and accepts three values:

| Value | What `trawl-web` trusts | When to use it |
| --- | --- | --- |
| `secret` | `ca.crt` from the TLS Secret | A private CA or self-signed issuer signed the certificate |
| `system` | Operating system roots in the image | A publicly trusted CA issued the certificate |
| An absolute path | The CA file at that path | The TLS Secret has no `ca.crt`, so you mount a CA via `web.extraVolumes` |

To mount a CA from a ConfigMap named `trawl-api-ca` (key `ca.crt`), merge these values into `trawl-values.yaml`:

```yaml
tls:
  mode: secret
  secretName: trawl-api-tls
  upstreamServerName: api.example.com
  upstreamCa: /etc/trawl/api-ca/ca.crt
web:
  extraVolumes:
    - name: trawl-api-ca
      configMap:
        name: trawl-api-ca
  extraVolumeMounts:
    - name: trawl-api-ca
      mountPath: /etc/trawl/api-ca
      readOnly: true
```

Mount the ConfigMap as a directory rather than using `subPath` so Kubernetes updates the file in place on rotation. `trawl-web` reloads its CA file every 30 seconds.

#### Verify the requested name and trust

With a port-forward to port 5514 running in one terminal (`kubectl -n trawl port-forward svc/trawl 5514:5514`), verify the API certificate against its DNS name in another terminal:

```bash
curl --fail-with-body --cacert ca.crt \
  --resolve api.example.com:5514:127.0.0.1 \
  https://api.example.com:5514/api/v1/health
```

Omit `--cacert` when the certificate is signed by a CA your system already trusts. `trawld` reloads mounted certificate files every `config.server.tlsReloadIntervalSecs` seconds (300 by default).

### Use a local browser

To access the browser UI over a local port-forward without an ingress, replace the `web` and `ingress` blocks in `trawl-values.yaml` with these values while keeping your database Secrets and persistence settings:

```yaml
web:
  enabled: true
  publicOrigins:
    - http://localhost:8090
  allowInsecureCookies: true
ingress:
  enabled: false
```

Apply the values with `helm upgrade --install`, wait for the rollout, and forward both ports:

```bash
kubectl port-forward --namespace trawl svc/trawl 5514:5514 8090:8090
```

Open `http://localhost:8090` (not `127.0.0.1`, which is a different browser origin) and sign in with a personal API key from [Create roles and keys](/operate/access/#create-roles-and-keys). Port 5514 serves the HTTPS API and port 8090 serves the browser UI.

When moving to an HTTPS ingress, update `web.publicOrigins` to the HTTPS origin, restore the `ingress` block, and set `web.allowInsecureCookies: false`. See [Set the browser origin](/operate/access/#set-the-browser-origin).

### Serve MCP over HTTP

The `trawl-web` sidecar can serve the [MCP tools over HTTP](/reference/mcp/#http-transport) on a port of its own, for AI agents and MCP portals. It is off by default and needs `web.enabled: true`. Add a `mcp` block under `web` in `trawl-values.yaml`:

```yaml
web:
  mcp:
    enabled: true
    port: 8091
    allowedHosts:
      - mcp.example.com
    toolTimeoutSecs: 50
    timezone: UTC
```

| Value | Default | Description |
| --- | --- | --- |
| `web.mcp.enabled` | `false` | Render the listener, its container port, and its Service |
| `web.mcp.port` | `8091` | Port the listener binds on all pod interfaces. Choose a free TCP port distinct from web, API and syslog TCP ports |
| `web.mcp.allowedHosts` | `[]` | Required `Host` header values, rendered to `[web.mcp] allowed_hosts`. The render fails on an empty list |
| `web.mcp.toolTimeoutSecs` | `50` | Deadline for one MCP request, 1 to 59 seconds |
| `web.mcp.timezone` | `UTC` | Display zone for times in replies: `UTC`, `local`, or a fixed offset such as `+02:00` |
| `web.mcp.exposeOnMainService` | `false` | Publish the port on the main Service instead of a separate one |

By default the chart renders the port on its own ClusterIP Service, `<fullname>-mcp` (`trawl-mcp` for a release named `trawl`), whatever `service.type` says. For full names longer than 59 characters, the chart shortens the name and includes a hash before `-mcp`. Check the rendered Service name when configuring the tunnel. List the HTTP `Host` values the listener receives in `allowedHosts`. A bare host matches any port, and `host:port` matches only that port.

For example, a `cloudflared` tunnel can route `mcp.example.com` to `http://trawl-mcp.trawl.svc.cluster.local:8091` while forwarding the incoming `Host` of `mcp.example.com`. The example above allows that host. If you set [`originRequest.httpHostHeader`](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/configure-tunnels/origin-parameters/#httphostheader), list its value instead. For a client connecting directly to the ClusterIP Service by DNS, list the Service name it uses.

Set `web.mcp.exposeOnMainService: true` to add the port to the main Service instead, for LAN or tailnet clients when `service.type` publishes it. Choose a TCP port that is also free on the main Service. No separate Service renders then. Add the name clients use to reach the main Service to `allowedHosts`.

The listener speaks plain HTTP. Put TLS and any access policy in front of it. Each client sends its own key in an `Authorization: Bearer` header, and the chart stores no key. See [A key for an HTTP MCP client or portal](/operate/access/#a-key-for-an-http-mcp-client-or-portal) for the permissions and the effect of sharing one key, and [Connect over HTTP](/use/agents/#connect-over-http) to connect Claude Code.

## Storage and resource sizing

The table below summarizes the default PVC layout and memory budgets in the chart.

| Resource or path | Default | Purpose |
| --- | --- | --- |
| `trawld` memory | `1Gi` request, `8Gi` limit | Covers the 2 GiB query database, two 1 GiB maintenance databases, 1 GiB request bodies, 512 MiB password hashing, and hot-buffer headroom. |
| `trawl-web` memory | `64Mi` request, `512Mi` limit | Browser proxy sidecar. |
| Data PVC (`/var/lib/trawl`) | `50Gi` (`ReadWriteOnce`) | Stores Parquet files, WAL, `data.query-scratch`, and `data.results`. |
| Query spill (`querySpillMaxBytes`) | `4GiB` | Shared across active queries inside `/var/lib/trawl/data.query-scratch`. |
| Free-disk floor (`minFreeDiskBytes`) | `6GiB` | Keep above `querySpillMaxBytes`. See [the disk arithmetic](/reference/configuration/#the-disk-arithmetic). |
| Captured results (`installation_bytes`) | `512MiB` | Stored under `/var/lib/trawl/data.results` on the same PVC. |
| `/tmp` emptyDir | `512Mi` | Supports the read-only root filesystem and stores no query data. |

Apply these constraints when customizing chart values:

- **Path boundaries.** `config.data.path`, `config.ingest.walDir`, `config.server.queryScratchDir`, and `config.server.resultsDir` must remain under `/var/lib/trawl` without `..` segments. Helm rejects paths that leave the data volume or overlap each other, repin staging roots (`.repin-next` and `.repin-aside`), or an enabled crash-dump mount.
- **Memory headroom.** Review [the memory arithmetic](/reference/configuration/#the-memory-arithmetic) before raising `config.server.maxConcurrentRequests`, `config.server.queryMemoryLimit`, or `config.ingest.compactionMemoryLimit`.
- **Startup and shutdown timeouts.** The startup probe allows 5 minutes (`failureThreshold: 60` at `periodSeconds: 5`) for boot recovery and hydration. `terminationGracePeriodSeconds` equals `config.server.shutdownDrainSecs` plus 30 seconds.
- **Directory permissions.** Because the chart sets `fsGroup`, `/var/lib/trawl` and its subdirectories inherit the setgid bit and display as `02700` (`drwx--S---`) instead of `0700`. The setgid bit grants no group access.
- **Crash dumps and Pod Security.** Enabling [crash dumps](/reference/crash-dumps/) adds `SYS_PTRACE` to `trawld`, which Pod Security `baseline` and `restricted` reject. Use a `privileged` namespace when enabling `crashDump.enabled`.
- **Sidecar isolation overrides.** `web.extraEnv` can override `TRAWL_WEB_UPSTREAM_CA_PATH` or `TRAWL_HTTP_ADDR`, and `web.extraVolumeMounts` can mount any pod volume into `trawl-web`. Restrict write access to Helm values so those overrides do not bypass certificate pinning or private-key isolation.

## Next steps

- Run the installation checks in [Verify the installation](/operate/deployment/#verify-the-installation).
- Enable Prometheus alert rules and ServiceMonitor scraping in [Operational alerts](/operate/operational-alerts/).
- Configure roles and API keys in [Access and authentication](/operate/access/).
