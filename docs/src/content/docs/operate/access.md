---
title: Access and authentication
description: Create roles and API keys, rotate or revoke keys, configure TLS, set allowed browser origins, and share sessions across Fleet applications.
---

Permissions in Trawl are fixed in code. Roles are named sets of permissions stored in the Fleet keystore, and each API key receives the union of the permissions from its assigned roles. A role name grants nothing on its own. See the [HTTP API reference](/reference/api/) for the complete list of Trawl permissions.

Every `fleet-admin` command except `generate-session-key` reads the Fleet keystore DSN from `DATABASE_URL`, which is separate from `trawld`'s `FLEET_DATABASE_URL`.

## Create roles and keys

1. List the existing roles. A new Fleet keystore starts with none:

   ```bash
   fleet-admin roles list
   ```

2. Create one role per job. Prefix each `--perm` value with `trawl:`:

   ```bash
   fleet-admin roles create --name trawl-reader \
     --perm trawl:query --perm trawl:schema_read --perm trawl:validate \
     --perm trawl:export --perm trawl:stream --perm trawl:saved_query \
     --perm trawl:query_cancel
   fleet-admin roles create --name trawl-ingest --perm trawl:ingest
   fleet-admin roles create --name trawl-schema-admin \
     --perm trawl:schema_read --perm trawl:schema_write
   fleet-admin roles create --name trawl-operator --perm trawl:server_manage
   ```

   Keep `trawl-operator` separate from `trawl-reader`. The `trawl:server_manage` permission lets a key read server stats and the dashboard, run [ingest previews](/operate/ingestion/#ingest-preview), and cancel any key's query. Operator health checks also run queries and list running queries, which require `trawl:query`, so assign operators both `trawl-reader` and `trawl-operator`.

   If `fleet-admin` prints a warning about an unrecognized permission, check the permission name for typos. It warns and stores the string anyway.

3. Create one key per person or collector. Use `--kind human` for people and `--kind service` for software:

   ```bash
   install -m 0600 /dev/null alice.token &&
     fleet-admin keys create --name alice --kind human --role trawl-reader > alice.token
   install -m 0600 /dev/null alice-ops.token &&
     fleet-admin keys create --name alice-ops --kind human \
       --role trawl-reader --role trawl-operator > alice-ops.token
   install -m 0600 /dev/null vector.token &&
     fleet-admin keys create --name vector --kind service --role trawl-ingest \
       --expires 90d > vector.token
   ```

   Running `install -m 0600 /dev/null` creates or replaces the target file with owner-only permissions before the token is written. `fleet-admin` prints the token to standard output once and writes the name, kind, roles, 8-character prefix, and expiry to standard error. Pass `--role` multiple times to assign more than one role. Pass `--expires` with `24h`, `90d`, or `52w` to set a lifetime, or omit it for a non-expiring key.

   Save the operator key in a CLI profile named `ops` as shown in [Keep more than one server in profiles](/start/connect/#keep-more-than-one-server-in-profiles) so you can run `trawl -p ops` for ingest previews and diagnostics.

:::tip[Running `fleet-admin` on Kubernetes]
On a Helm deployment, run `fleet-admin` inside the `trawld` container, which already has `DATABASE_URL` configured. Omit `-t` when creating keys so standard error does not mix into the redirected token file, and pass `-it` or `--yes` for commands that prompt `[y/N]`:

```bash
kubectl -n NAMESPACE exec -i trawl-0 -c trawld -- fleet-admin roles list
(umask 077
 kubectl -n NAMESPACE exec -i trawl-0 -c trawld -- \
   fleet-admin keys create --name alice --kind human --role trawl-reader > alice.token)
```
:::

### Create a key for an agent

An AI agent using [`trawl mcp`](/use/agents/) records its work in [investigations](/reference/api/investigations/). Create a dedicated `service` key and a single role scoped to the permissions the MCP server uses:

```bash
fleet-admin roles create --name trawl-agent --rate-rpm 60 \
  --perm trawl:query --perm trawl:schema_read --perm trawl:validate \
  --perm trawl:investigation_read --perm trawl:investigation_write
install -m 0600 /dev/null agent.token &&
  fleet-admin keys create --name claude-agent --kind service --role trawl-agent \
    --expires 90d > agent.token
```

This role omits `stream`, `export`, `saved_query`, and `query_cancel` because no MCP tool uses them. The `--rate-rpm 60` flag caps the key at 60 requests per minute. Because a key's effective rate cap is the highest cap among its roles, keep the agent key on this role alone. When the 90-day key nears expiry, replace it using [Rotate or revoke an API key](#rotate-or-revoke-an-api-key).

#### A key for an HTTP MCP client or portal

A client of the [MCP listener](/reference/mcp/#http-transport) in `trawl-web` sends its key in an `Authorization: Bearer` header. It needs the same five permissions as the role above: `query`, `schema_read`, `validate`, `investigation_read`, and `investigation_write`. Leave out `server_manage`, which the MCP tools do not need and which would also let the key delete investigations.

Name the key after who sends it, because every board entry it writes carries that name. Use a neutral name such as `homelab-mcp` for a portal that serves several AI providers, or `claude-ai` for an upstream that only claude.ai uses:

```bash
install -m 0600 /dev/null homelab-mcp.token &&
  fleet-admin keys create --name homelab-mcp --kind service --role trawl-agent \
    --expires 90d > homelab-mcp.token
```

Every client that sends the same static bearer, such as every chat behind one portal, acts as one key:

- **Attribution.** Board entries from all of those clients carry the same key name, so a board cannot tell them apart.
- **Activity.** An investigation's activity leaves out the caller's own key, so those clients never see each other's writes as activity. `read since=` still shows every entry.
- **Revocation.** Revoking the key cuts off every client that uses it at once.
- **Rate and capture limits.** The key's rate cap and `trawld`'s per-key capture limit apply to all of them together. `trawld` runs one capture at a time per key by default ([`[capture] per_key_running`](/reference/configuration/#capture)), so parallel searches queue behind each other and can approach the MCP deadline. If that happens, raise `per_key_running`, which applies to every key.

Give a person or tool that should be told apart its own key. To rotate a portal's key without a gap, create the new key, change the portal's header, then revoke the old key.

To let a person read agent investigations from the browser or their own `trawl mcp` profile, grant `query`, `schema_read`, and `investigation_read` (without `schema_read`, `orient` skips per-service fields as forbidden). Either assign a dedicated reader role or add the permission to an existing role:

```bash
fleet-admin roles create --name trawl-investigation-reader \
  --perm trawl:query --perm trawl:schema_read --perm trawl:investigation_read
fleet-admin keys assign-role PREFIX trawl-investigation-reader
```

```bash
fleet-admin roles add-perm trawl-reader trawl:investigation_read
```

To let a person keep rows, send searches from **Search**, and close or reopen investigations from the browser board, also grant `investigation_write`. Give each person their own `human` key rather than sharing the agent's key so every keep, search, close, and reopen records the right actor:

```bash
fleet-admin roles create --name trawl-investigation-writer \
  --perm trawl:query --perm trawl:schema_read --perm trawl:investigation_read \
  --perm trawl:investigation_write
fleet-admin keys assign-role PREFIX trawl-investigation-writer
```

See the [Web UI reference](/reference/web-ui/#investigations) for which browser controls each permission unlocks.

| Permission | Required with | Scope |
| --- | --- | --- |
| `investigation_read` | `query` | Read every investigation in the installation, including steps, findings, notes, keeps, and kept evidence |
| `investigation_write` | `query` and `investigation_read` | Create investigations, attach searches and correlation reads, keep rows, record findings and notes, and close or reopen any investigation |

Deleting an investigation or extending its kept evidence past the 30-day ceiling requires `trawl:server_manage` in addition to the write permissions. No role includes these permissions by default. Add them through `roles create` or `roles add-perm`. See the [HTTP API reference](/reference/api/) for the full permission list.

### Grant publishing access for agent skills

A publisher can change instructions for **every key with query access**. Agents may act on those instructions using other systems, send them to model providers or keep a copy after reset or retirement. Grant `trawl:skill_write` only to trusted publishers. Keep it off the normal agent and portal roles. A human publisher can use the [editor](/reference/web-ui/#agent-skills). A human or service key with the same grant can [publish guidance](/reference/api/operations/#publish-local-guidance) or [manage custom skills](/reference/api/operations/#publish-custom-skills) without log access. Neither `query` nor `server_manage` grants permission to publish.

**Before upgrading**, check the Fleet keystore for roles that already contain the string. Fleet accepts unknown permissions with a warning. An old assignment takes effect as soon as the new `trawld` recognizes it, even before you run `migrate`.

```sql
SELECT r.name, k.prefix, k.active
FROM role_permissions p
JOIN roles r ON r.id = p.role_id
LEFT JOIN key_roles kr ON kr.role_id = r.id
LEFT JOIN api_keys k ON k.id = kr.key_id
WHERE p.app = 'trawl' AND p.permission = 'skill_write'
ORDER BY r.name, k.prefix;
```

Review even roles without keys. Remove unintended grants with `fleet-admin roles remove-perm ROLE trawl:skill_write`. Take a [coordinated backup](/operate/backup-restore/) before starting the new server. Its first start migrates the Trawl application database.

Point `DATABASE_URL` at the Fleet keystore and run the new `fleet-admin migrate`. After successful schema migration it registers the permission name. This step is safe to repeat after a failure. It leaves existing grants and the numbered Fleet history intact. Startup validation remains read-only. The development manifest explicitly includes the grant. A [fresh trial](/reference/cli/#up) grants it to the operator when the selected image supports publishing.

To authorize a human or service key, create a dedicated role once and assign it to the key's eight-character prefix from `fleet-admin keys list`.

```bash
fleet-admin roles create --name skill-publisher --perm trawl:skill_write
fleet-admin keys assign-role -- PREFIX skill-publisher
```

To revoke access, run `fleet-admin keys unassign-role -- PREFIX skill-publisher` and confirm. Check for other roles granting the same permission. Each request checks the current grants, including a commit after an earlier preview. Revocation cannot recall instructions a client has already read.

### Keep a key in a curl config file

Passing a bearer token on the `curl` command line exposes it in process listings and shell history. Store the header in an owner-only config file instead. The [health checks](/operate/health/) and [HTTP API reference](/reference/api/) reference this file through `TRAWL_CURL_CONFIG`.

1. Copy the CA certificate that `curl` needs to trust `trawld`. Skip this step if a publicly trusted CA issued `trawld`'s certificate.

   The self-signed certificate that `trawld` generates covers only `localhost`, `127.0.0.1`, and `::1`. When using it, run `curl` on the `trawld` host or over a port-forward and connect to `https://localhost:5514`.

   On Debian, copy the certificate from `/var/lib/trawl` using `sudo`:

   ```bash
   sudo cat /var/lib/trawl/tls/cert.pem > trawl-ca.pem
   ```

   On Kubernetes, copy the certificate out of the `trawld` container and open a port-forward in another terminal:

   ```bash
   kubectl -n trawl exec trawl-0 -c trawld -- cat /var/lib/trawl/tls/cert.pem > trawl-ca.pem
   kubectl -n trawl port-forward svc/trawl 5514:5514
   ```

   If you configured `tls_cert_path`, copy the issuing CA certificate instead. Whenever `trawld` generates a new certificate, copy it again.

2. Write the config file. Because `printf` is a shell builtin, the token stays out of process listings:

   ```bash
   install -m 0600 /dev/null alice.curl &&
     printf 'header = "Authorization: Bearer %s"\ncacert = "%s"\n' \
       "$(cat alice.token)" "$PWD/trawl-ca.pem" > alice.curl
   export TRAWL_CURL_CONFIG="$PWD/alice.curl"
   ```

   Delete the `cacert` line if a publicly trusted CA signed `trawld`'s certificate. Keep both paths absolute because `curl` does not expand `~` in config files, and do not print the file contents.

3. Verify the key's effective permissions:

   ```bash
   curl --fail-with-body --config "$TRAWL_CURL_CONFIG" https://localhost:5514/api/v1/whoami
   ```

   The response returns the key's `roles` and resolved `permissions`. If your certificate covers a DNS hostname, use that URL instead, such as `https://trawl.example.com:5514`.

Create one config file per key, such as `alice-ops.curl` for health checks and `vector.curl` for [sending a test batch](/operate/ingestion/#send-events-over-http).

### Change roles and keys later

Use these `fleet-admin` commands to update roles and keys after setup. Replace `PREFIX` with the 8-character prefix printed by `fleet-admin keys list`.

| Task | Command |
| --- | --- |
| Add permissions to a role for all keys assigned to it | `fleet-admin roles add-perm ROLE trawl:export trawl:stream` |
| Remove permissions from a role | `fleet-admin roles remove-perm ROLE trawl:export` |
| Show a role and how many keys use it | `fleet-admin roles show ROLE` |
| Set or clear a role's request-per-minute cap | `fleet-admin roles set-rate ROLE --rate-rpm 600`, `fleet-admin roles set-rate ROLE --default` |
| Delete a role (pass `--force` to unassign it from all keys first) | `fleet-admin roles delete ROLE` |
| Assign or remove a role on one key | `fleet-admin keys assign-role PREFIX ROLE`, `fleet-admin keys unassign-role PREFIX ROLE` |
| Change a key between `human` and `service` | `fleet-admin keys retype PREFIX service` |
| List all keys, including revoked keys | `fleet-admin keys list --all` |

`keys revoke`, `keys unassign-role`, and `roles delete` prompt `[y/N]` on an interactive terminal and exit without changes in non-interactive shells unless you pass `--yes`.

## Rotate or revoke an API key

1. Look up the key's prefix and assigned roles with `fleet-admin keys list`. Saved queries, schedules, and query history are tied to the key ID and do not transfer to a replacement key.

2. Create a replacement key with the same roles following [Create roles and keys](#create-roles-and-keys).

3. Update the client or log collector with the new token. Verify it with `/api/v1/whoami` and a real request. For collectors, confirm that `trawld` accepts incoming events rather than only checking that the collector restarted.

4. Revoke the old key:

   ```bash
   fleet-admin keys revoke PREFIX
   ```

   Confirm the `revoke this key? [y/N]` prompt. Because `trawld` validates every request against the Fleet keystore, the next request with the old token receives HTTP 401 and any browser session signed in with that key ends immediately. Revocation applies across every Fleet application sharing that keystore.

## Configure TLS

`trawld` serves HTTPS only. When `tls_cert_path` and `tls_key_path` are unset, `trawld` generates a self-signed certificate at startup for `localhost`, `127.0.0.1`, and `::1`. It writes the certificate to `tls/cert.pem` beside the data root and the private key to `tls-key/key.pem` inside an owner-only directory.

For clients connecting from other hosts, supply a certificate and key that your clients trust:

```toml
[server]
tls_cert_path = "/etc/trawl/cert.pem"
tls_key_path = "/etc/trawl/key.pem"
tls_reload_interval_secs = 300
```

Configure both `tls_cert_path` and `tls_key_path`, or leave both unset. Make the private key readable by the `trawl` group and restart `trawld`:

```bash
sudo chown root:trawl /etc/trawl/key.pem && sudo chmod 0640 /etc/trawl/key.pem
sudo systemctl restart trawld
```

`trawld` reloads both files every `tls_reload_interval_secs` seconds, so certificate renewals take effect without a restart. The CLI flag `trawl --insecure` disables certificate verification. Restrict it to local checks on the same host.

### Choose how `trawl-web` trusts `trawld`

`trawl-web` always verifies `trawld`'s TLS certificate. It trusts either:

- The system trust store when `[web] upstream_ca_path` is unset.
- Only the CA certificates in the PEM file specified by `upstream_ca_path`.

In both modes, `trawld`'s certificate must cover the host in `upstream_url` (by default `127.0.0.1`, derived from `[server] http_addr`). `trawl-web` exits at startup if `upstream_url` is not `https://` or includes credentials. It never follows upstream redirects and ignores environment proxy variables such as `HTTPS_PROXY` so it always connects to `trawld` directly.

The Debian package pins `trawld`'s generated certificate by default:

```toml
[web]
upstream_ca_path = "/var/lib/trawl/tls/cert.pem"
```

When you configure a custom `tls_cert_path`, update `upstream_ca_path` to the CA that issued it, confirm that the certificate covers the host in `upstream_url`, and restart `trawl-web`.

`trawl-web` can start before the pinned CA file exists so it does not race `trawld`'s first startup. Until the file appears, `/healthz` returns `ok` and requests to `trawld` return HTTP 503 with `{"error":{"code":"service_unavailable","message":"upstream certificate not available"}}`. Once the file appears, the next request loads it and succeeds.

`trawl-web` re-reads `upstream_ca_path` every 30 seconds and reloads CA changes without a restart. An unparseable CA file at startup stops `trawl-web`. If a later update is unparseable or the file disappears, `trawl-web` keeps the last valid CA and logs one `upstream_ca_refused` warning.

### Verify a certificate name over another address

Set `upstream_connect_addr` when `trawld`'s certificate covers a DNS name that does not resolve to `trawld` from where `trawl-web` runs. `trawl-web` dials the IP and port in `upstream_connect_addr` while verifying the TLS hostname from `upstream_url`. For a certificate issued to `api.example.com` running on the same host as `trawl-web`:

```toml
[web]
upstream_url = "https://api.example.com:5514"
upstream_connect_addr = "127.0.0.1:5514"
upstream_ca_path = "/etc/trawl/ca.pem"
```

Follow three rules when setting `upstream_connect_addr`:

- Specify an IP address and port (bracket IPv6 addresses, such as `[::1]:5514`). Hostnames are rejected.
- Use a DNS hostname in `upstream_url`, not an IP address.
- Match the ports in both settings. An `upstream_url` without an explicit port implies port `443`.

The Helm chart configures `upstream_url` and `upstream_connect_addr` automatically when `tls.mode` is `secret` or `certManager`. See [Configure the daemon API certificate](/operate/deploy-kubernetes/#configure-the-daemon-api-certificate).

## Set the browser origin

`trawl-web` accepts cookie-authenticated requests only when the request's `Origin` header matches an entry in `[web] public_origins`. List every origin that browsers use, including scheme and any non-default port:

```toml
[web]
public_origins = ["https://trawl.example.com"]
bind_addr = "127.0.0.1:8090"
cookie_secret_path = "/var/lib/trawl/web.cookie"
allow_insecure_cookies = false
```

- `trawl-web` compares the exact `Origin` header, so `http://localhost:8090` and `http://127.0.0.1:8090` require separate entries. `Forwarded` and `X-Forwarded-*` headers never expand the allowlist, and an empty `public_origins` stops `trawl-web` at startup.
- Behind a TLS-terminating reverse proxy, include the public `https://` origin (not only `http://127.0.0.1:8090`), and keep `allow_insecure_cookies = false`. Set `allow_insecure_cookies = true` only when browsers connect directly over HTTP.
- `bind_addr` defaults to loopback. To serve browsers on other hosts, [put `trawl-web` behind a reverse proxy](/operate/deploy-debian/#put-trawl-web-behind-a-reverse-proxy).

Restart the proxy with `sudo systemctl restart trawl-web` after editing `trawld.toml`. See the [`[web]` reference](/reference/configuration/#web) for `session_ttl_secs`, `upstream_url`, and `cookie_secret_env`.

## Share a browser session across Fleet applications

By default, `trawl-web` reads its session key from `cookie_secret_path` and scopes cookies to its own origin. To let one sign-in work across Trawl and another Fleet application, configure every application with the same 32-byte session key and the same `shared_domain`.

1. Generate the session key once and save it to an owner-only file:

   ```bash
   install -m 0600 /dev/null fleet-session.b64 &&
     fleet-admin generate-session-key > fleet-session.b64
   ```

   The output is a single 43-character base64url string. Store it in your secret manager and distribute the same value to each Fleet application.

2. On Debian, decode the key to raw 32 bytes and install it over the package-generated key:

   ```bash
   install -m 0600 /dev/null web.cookie.new &&
     { tr -d '\n' < fleet-session.b64; printf '='; } | basenc --base64url -d > web.cookie.new
   test "$(stat -c %s web.cookie.new)" -eq 32
   sudo install -o trawl -g trawl -m 0640 web.cookie.new /var/lib/trawl/web.cookie
   ```

   Running `install` replaces the file atomically, and mode `0640` with group `trawl` lets the `trawl-web` user read it. Alternatively, set `cookie_secret_env` to an environment variable containing the base64url string (it takes precedence over `cookie_secret_path`). Protect the environment file that defines it, because `/etc/default/trawl-web` is world-readable.

3. On Kubernetes, create a Secret from the raw bytes and reference it in your Helm values:

   ```bash
   kubectl -n trawl create secret generic trawl-session --from-file=cookie.key=web.cookie.new
   ```

   ```yaml
   web:
     sharedDomain: .fleet.example.com
     cookieSecret:
       existingSecret: trawl-session
   ```

4. Set the same parent domain in every application while keeping each application's own `public_origins`. On Debian:

   ```toml
   [web]
   shared_domain = ".fleet.example.com"
   ```

5. Restart each application's proxy, then sign in to one application and open the other. Replacing the session key invalidates existing browser sessions without affecting API keys.

:::caution
A shared session cookie puts all participating applications in one trust boundary. A compromised application can overwrite or clear the cookie for all of them, and `public_origins` does not prevent it.
:::
