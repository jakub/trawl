---
title: Deployment overview
description: Choose a Trawl deployment method, provision PostgreSQL databases, and verify a running installation.
---

A production Trawl installation runs one `trawld` daemon for log ingest, Parquet storage, and the HTTPS API, alongside two PostgreSQL databases: `fleet` for the Fleet keystore and `trawl` for the Trawl app-state database. Add the `trawl-web` proxy when you want the browser UI.

Trawl is single-node by design. Run one `trawld` daemon per app-state database and data directory, and plan [backups](/operate/backup-restore/) before connecting log senders.

## Choose a deployment method

Pick the install path that matches your environment.

| Method | Best for | What it sets up |
| --- | --- | --- |
| [Debian and systemd](/operate/deploy-debian/) | Single Linux VM or homelab host (recommended) | APT packages, systemd units, service users, and an optional nginx reverse proxy |
| [Kubernetes and Helm](/operate/deploy-kubernetes/) | Existing Kubernetes cluster | Single-replica StatefulSet with `trawld`, `trawl-web`, PVC storage, and Ingress or Gateway API |
| [Linux tarball](/operate/deploy-tarball/) | Linux host without APT | Standalone binaries and shared DuckDB runtime with manual service configuration |
| [Local Docker trial](/getting-started/first-query/) | Five-minute evaluation | Disposable `trawl trial up` stack in Docker for testing only |

## Provision the databases

Every deployment method requires both PostgreSQL databases. They can share one PostgreSQL server, but they must be separate databases with separate owner roles. Trawl is tested with PostgreSQL 17 and PostgreSQL 18.

1. Open `psql` as a PostgreSQL superuser. On a Debian host without PostgreSQL installed, install it first:

   ```bash
   sudo apt install postgresql
   sudo -u postgres psql
   ```

2. Create the database roles and databases in `psql`:

   ```sql
   CREATE ROLE fleet LOGIN;
   CREATE ROLE trawl LOGIN;
   CREATE DATABASE fleet OWNER fleet;
   CREATE DATABASE trawl OWNER trawl;
   ```

3. Set a password for each role with `\password fleet` and `\password trawl`. If you already run another Fleet application, reuse its existing `fleet` database and skip the two `fleet` statements above.

   Each password goes into a PostgreSQL connection URL (DSN). Use alphanumeric passwords such as the output of `openssl rand -hex 24`. If a password contains `@`, `:`, `/`, `?`, `#`, or `%`, percent-encode those characters in the DSN (`%40`, `%3A`, `%2F`, `%3F`, `%23`, and `%25`).

4. Apply the Fleet database schema. Skip this step on Helm because the `init-auth` init container runs `fleet-admin migrate` on every pod start. On Debian or from a tarball, run these commands after installing `fleet-admin` (`read` keeps the DSN out of your shell history):

   ```bash
   read -r -s -p 'Fleet DSN: ' DATABASE_URL && export DATABASE_URL
   fleet-admin migrate
   unset DATABASE_URL
   ```

   This prints `fleet-admin: migrations applied`. Running it again is safe.

If you share one `fleet` PostgreSQL database across multiple Fleet applications, apply migrations once with `fleet-admin migrate` and keep every application on one shared schema version. `trawld` migrates the `trawl` app-state database automatically on every start and acquires a session advisory lock so a second daemon cannot share the same database.

## Verify the installation

Run all three diagnostic checks after starting your server: `trawld --doctor` checks the daemon, `trawl-web --doctor` checks the browser proxy, and `trawl doctor --web-url` checks client access from the outside.

1. Run `trawld --doctor` as the service user with the service environment. It verifies both databases, the data root, the TLS certificate, and the `trawld` listener without modifying anything. See the [configuration reference](/reference/configuration/#check-the-installation-with-trawld---doctor) for every check.

   On Debian:

   ```bash
   sudo systemd-run --pipe --wait --collect -p User=trawl -p Group=trawl -p EnvironmentFile=-/etc/default/trawld -p WorkingDirectory=/var/lib/trawl -E HOME=/var/lib/trawl trawld --doctor --config /etc/trawl/trawld.toml
   ```

   :::note
   `systemd-run` does not replicate unit sandboxing directives such as `ProtectSystem`, `ProtectHome`, `PrivateTmp`, or `RestrictAddressFamilies`. A path blocked by the service sandbox can still pass here.
   :::

   On Helm:

   ```bash
   kubectl -n trawl exec trawl-0 -c trawld -- trawld --doctor --config /etc/trawl/trawld.toml
   ```

   In the local Docker trial:

   ```bash
   docker compose exec trawld trawld --doctor --config /var/lib/trawl/trial/trawld.toml
   ```

   From a Linux tarball, run `trawld --doctor --config /etc/trawl/trawld.toml` as the `trawl` user with your supervisor environment.

   A healthy running daemon exits with code `0`. A daemon that has not started yet reports `will_initialize` and exits with code `3` because its listener is not running. A data root whose permissions `trawld` will set to `0700` on next start passes with `will_tighten`. Never run the doctor as `root`, because a root run always fails.

2. If the browser UI is enabled, run `trawl-web --doctor` as the proxy user with the proxy environment. It checks the proxy configuration and session cookie key, then sends a health request to `trawld` using the proxy TLS client. See the [web proxy doctor reference](/reference/configuration/#check-the-web-proxy-with-trawl-web---doctor) for details.

   On Debian:

   ```bash
   sudo systemd-run --pipe --wait --collect -p User=trawl-web -p Group=trawl -p EnvironmentFile=-/etc/default/trawl-web trawl-web --doctor --config /etc/trawl/trawld.toml
   ```

   On Helm:

   ```bash
   kubectl -n trawl exec trawl-0 -c trawl-web -- trawl-web --doctor --config /etc/trawl/trawld.toml
   ```

   In the local Docker trial:

   ```bash
   docker compose exec trawl-web trawl-web --doctor --config /var/lib/trawl/trial/web.toml
   ```

   From a Linux tarball, run `trawl-web --doctor --config /etc/trawl/trawld.toml` as the `trawl-web` user with your supervisor environment.

   A healthy proxy exits with code `0`. Without a persistent cookie key, `proxy.cookie_key` reports `not_configured` and restarting `trawl-web` ends active browser sessions. If `upstream_ca_path` points to the certificate that `trawld` generates and `trawld` has not started yet, the doctor reports `ca_not_present` and exits with code `3`. Start `trawld` and run the command again. Never run the doctor as `root`.

3. Create a personal API key by following [Create roles and keys](/operate/access/#create-roles-and-keys), then configure a [CLI profile](/start/connect/). Create the config file with mode `0600` before adding your token:

   ```bash
   install -d -m 0700 ~/.config/trawl
   touch ~/.config/trawl/config.toml && chmod 0600 ~/.config/trawl/config.toml
   ```

   If the API certificate is signed by a CA your system trusts, add this profile to `~/.config/trawl/config.toml`:

   ```toml
   [profiles.prod]
   url = "https://trawl.example.com:5514"
   token = "PASTE_THE_HUMAN_KEY_HERE"
   ```

   If `trawld` uses its generated self-signed certificate (valid only for `localhost`), copy `cert.pem` and pin it with `ca_cert`.

   On Debian:

   ```bash
   sudo cat /var/lib/trawl/tls/cert.pem > ~/.config/trawl/prod-ca.pem
   ```

   On Helm, copy the certificate out of the pod and open a port-forward in another terminal:

   ```bash
   kubectl -n trawl exec trawl-0 -c trawld -- cat /var/lib/trawl/tls/cert.pem > ~/.config/trawl/prod-ca.pem
   kubectl -n trawl port-forward svc/trawl 5514:5514
   ```

   Then add the pinned profile to `~/.config/trawl/config.toml`:

   ```toml
   [profiles.prod]
   url = "https://localhost:5514"
   ca_cert = "~/.config/trawl/prod-ca.pem"
   token = "PASTE_THE_HUMAN_KEY_HERE"
   ```

4. Run the client doctor against the profile. Include `--web-url` when the browser UI is enabled:

   ```bash
   trawl doctor -p prod --web-url https://trawl.example.com
   ```

   `--web-url` trusts system root CAs only, matching how a browser validates the origin (see [Trust](/reference/cli/#trust)). If your reverse proxy uses a private CA, verify `trawl-web` on a loopback origin instead:

   - On Debian, run on the server host with `--web-url http://127.0.0.1:8090`.
   - On Helm, add `http://localhost:8090` to `web.publicOrigins`, forward both ports (`kubectl port-forward --namespace trawl svc/trawl 5514:5514 8090:8090`), and run with `--web-url http://localhost:8090`. Use `localhost` rather than `127.0.0.1` because browsers treat them as distinct origins.

   A passing run ends with `verdict: pass (exit 0)` and marks `api.health.*`, `api.identity`, and `web.origin` as `complete` (see [Doctor mode](/reference/cli/#doctor-mode)). Each failed check prints a recommended fix.

   Together, the three checks cover the full browser request path without signing in:

   - `trawl doctor --web-url` confirms the public origin reaches `trawl-web` and matches `public_origins`.
   - `trawl-web --doctor` confirms `trawl-web` reaches `trawld` over verified TLS and checks session cookie storage.
   - `trawld --doctor` confirms `trawld` can reach both databases, its data root, and its listener.

5. Run one bounded query and sign in to the browser UI:

   ```bash
   trawl -p prod query 'last=15m | head 10'
   ```

   Internal telemetry is enabled by default, so you should see rows where `service` is `trawld` even before any log sender connects. Open your browser origin and sign in with your personal API key to load the search view.

   To explore more queries, see [Your first query](/getting-started/first-query/) and [Search in the browser](/use/browser/). If any check fails, see [Health and troubleshooting](/operate/health/).

## Next steps

- Configure roles, API keys, and TLS in [Access and authentication](/operate/access/).
- Connect log shippers in [Collect logs](/operate/ingestion/) or [Vector on Linux](/getting-started/vector-integration/).
- Add Prometheus monitoring rules from [Operational alerts](/operate/operational-alerts/).
