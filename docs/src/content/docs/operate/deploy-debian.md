---
title: Deploy on Debian
description: Install trawld and trawl-web on Debian or Ubuntu with APT and systemd, and configure an nginx reverse proxy.
---

This guide installs `trawld`, `trawl-web`, `fleet-admin`, and the `trawl` CLI on Debian 12, Debian 13, or Ubuntu using the official APT repository and systemd.

Before you start, [provision the `fleet` and `trawl` PostgreSQL databases](/operate/deployment/#provision-the-databases).

## Install the Debian package

1. Download the APT repository signing key and verify its fingerprint. Install `curl` and `gpg` first if they are not present:

   ```bash
   sudo apt-get update && sudo apt-get install -y curl gpg
   curl -fsSL https://trawl.sh/gpg.key -o trawl.asc
   gpg --show-keys --with-fingerprint trawl.asc
   ```

   Confirm that the printed fingerprint matches this value before continuing:

   ```text
   B0A5 9AF7 3CB2 A188 0E99  74FA 8D80 8761 AF51 151E
   ```

2. Install the signing key, add the repository, and install the server and CLI packages:

   ```bash
   sudo install -m 0644 trawl.asc /usr/share/keyrings/trawl.asc
   echo "deb [signed-by=/usr/share/keyrings/trawl.asc] https://trawl.sh/apt stable main" \
     | sudo tee /etc/apt/sources.list.d/trawl.list
   sudo apt update
   sudo apt install trawl-server trawl-cli
   ```

   The `trawl-server` package creates the `trawl` and `trawl-web` system users, directories, and systemd units. Both services stay disabled and stopped until you configure database credentials.

3. Apply the Fleet schema if you have not already done so during database setup:

   ```bash
   read -r -s -p 'Fleet DSN: ' DATABASE_URL && export DATABASE_URL
   fleet-admin migrate
   unset DATABASE_URL
   ```

4. Add both PostgreSQL DSNs to `/etc/default/trawld`. These environment variables take precedence over `[auth] database_url` and `[storage] database_url` in `/etc/trawl/trawld.toml`, and only `root` and the `trawl` group can read the file:

   ```bash
   FLEET_DATABASE_URL=postgres://fleet:PASSWORD@db.example.com:5432/fleet
   TRAWL_DATABASE_URL=postgres://trawl:PASSWORD@db.example.com:5432/trawl
   ```

5. Edit `/etc/trawl/trawld.toml` to set the API listener, data directory, and browser origins:

   ```toml
   [server]
   http_addr = "0.0.0.0:5514"

   [data]
   path = "/var/lib/trawl/data"

   [web]
   public_origins = ["https://trawl.example.com", "http://127.0.0.1:8090"]
   cookie_secret_path = "/var/lib/trawl/web.cookie"
   ```

   List every origin browsers use to reach Trawl, including scheme and non-default port. Keep `http://127.0.0.1:8090` in the list so `trawl doctor` can verify `trawl-web` locally on the host. The packaged default also permits `http://localhost:8090` for local browsers. See [Set the browser origin](/operate/access/#set-the-browser-origin).

   :::tip
   If you mount a dedicated volume for log storage, mount it at `/var/lib/trawl` rather than `/var/lib/trawl/data`. Repin staging, `data.query-scratch`, and `data.results` are stored beside `data/` on the same filesystem.
   :::

6. Decide how to handle API TLS. Without `[server] tls_cert_path` and `tls_key_path`, `trawld` generates a self-signed certificate for `localhost` at `/var/lib/trawl/tls/cert.pem` and stores the private key at `/var/lib/trawl/tls-key/key.pem`. The packaged `[web] upstream_ca_path` pins `/var/lib/trawl/tls/cert.pem`, so `trawl-web` trusts `trawld` with no extra setup. If you supply your own certificate, point `upstream_ca_path` at the issuing CA and see [Configure TLS](/operate/access/#configure-tls).

7. Enable and start both services:

   ```bash
   sudo systemctl enable --now trawld trawl-web
   sudo systemctl status trawld trawl-web
   ```

   Both units should show `active (running)`. On a first start, `trawld` writes its generated certificate after connecting to both databases. Until that file appears, `trawl-web` returns `503 upstream certificate not available` on sign-in and loads the certificate automatically without a restart once written.

## Installed files and permissions

Stored data is owner-only. `trawld` sets its process umask to `077` at startup, creates missing data directories at `0700`, and strips group and other permissions from an existing data root before opening databases. Owner permissions remain intact, so a read-only local Parquet directory at `0500` stays `0500`. `trawl-web` reads only `web.cookie` and `tls/cert.pem` on disk and accesses log data exclusively through the `trawld` API.

`trawld.service` sets `MemoryMax=8G` and `LimitNOFILE=65536`, and `trawl-web.service` sets `MemoryMax=512M`. If you move `query_scratch_dir` or `results_dir` outside `/var/lib/trawl`, extend `ReadWritePaths=` in a systemd drop-in for `trawld.service`.

| Path | Owner and mode | Purpose |
| --- | --- | --- |
| `/usr/bin/trawld`, `/usr/bin/trawl-web`, `/usr/bin/fleet-admin` | `root:root 0755` | Server executables. Installing `trawl-cli` adds `/usr/bin/trawl`. |
| `/usr/lib/systemd/system/trawld.service`, `trawl-web.service` | `root:root 0644` | Run `trawld` as `trawl:trawl` and `trawl-web` as `trawl-web:trawl`. |
| `/etc/trawl/trawld.toml`, `/etc/default/trawld` | `root:trawl 0640` | Shared configuration file and `trawld` environment secrets (`FLEET_DATABASE_URL`, `TRAWL_DATABASE_URL`, `RUST_LOG`). |
| `/etc/default/trawl-web` | `root:root 0644` | Non-secret `trawl-web` environment (`RUST_LOG`). |
| `/var/lib/trawl` | `trawl:trawl 0750` | State directory. Group execute access lets `trawl-web` reach `web.cookie` and `tls/`. |
| `/var/lib/trawl/data`, `data.query-scratch`, `data.results` | `trawl:trawl 0700` | Parquet files, WAL, scheduled outputs, query spill scratch, and captured results. |
| `/var/lib/trawl/tls`, `/var/lib/trawl/tls-key` | `trawl:trawl 0755` and `0700` | Generated API certificate (`tls/cert.pem`, `0644`) and private key (`tls-key/key.pem`, `0600`). |
| `/var/lib/trawl/web.cookie` | `trawl:trawl 0640` | 32-byte session cookie key generated on first install and shared with `trawl-web` via the `trawl` group. |
| `/var/lib/trawl/cores`, `/var/log/trawl` | `trawl:trawl 0700` | Optional [crash dumps](/reference/crash-dumps/) and `[server] log_file` output directory. |
| `/usr/lib/sysusers.d/trawl.conf`, `/usr/lib/tmpfiles.d/trawl.conf` | `root:root 0644` | Declare the `trawl` and `trawl-web` users and enforce directory and cookie-key modes at boot. |
| `/usr/share/doc/trawl-server/examples/crashdump.conf` | `root:root 0644` | Optional systemd drop-in template to enable crash dumps. |

## Put `trawl-web` behind a reverse proxy

`trawl-web` listens on `127.0.0.1:8090` over HTTP. Expose it to browsers on other machines through a TLS-terminating reverse proxy such as nginx or Caddy that keeps the `Origin` header intact and disables response buffering.

1. Install nginx:

   ```bash
   sudo apt install nginx
   ```

2. Place the full certificate chain at `/etc/ssl/trawl/fullchain.pem` and its private key at `/etc/ssl/trawl/privkey.pem` (readable by `root` only), obtained from an ACME client such as certbot or from your private CA.

   :::note
   For a quick test, a self-signed certificate works in a browser after accepting the warning, but `trawl doctor --web-url` rejects untrusted certificates. Verify through `http://127.0.0.1:8090` instead.
   :::

3. Create `/etc/nginx/conf.d/trawl.conf`:

   ```nginx
   server {
       listen 443 ssl;
       listen [::]:443 ssl;
       server_name trawl.example.com;

       ssl_certificate /etc/ssl/trawl/fullchain.pem;
       ssl_certificate_key /etc/ssl/trawl/privkey.pem;

       location / {
           proxy_pass http://127.0.0.1:8090;
           proxy_http_version 1.1;
           proxy_set_header Connection "";
           proxy_set_header Host $host;
           proxy_buffering off;
           proxy_read_timeout 60s;
       }
   }

   server {
       listen 80;
       listen [::]:80;
       server_name trawl.example.com;
       return 301 https://$host$request_uri;
   }
   ```

4. Validate and reload nginx:

   ```bash
   sudo nginx -t
   sudo systemctl reload nginx
   ```

5. Confirm that `/etc/trawl/trawld.toml` lists the proxy origin in `[web] public_origins`, then restart `trawl-web`:

   ```toml
   [web]
   public_origins = ["https://trawl.example.com", "http://127.0.0.1:8090"]
   ```

   ```bash
   sudo systemctl restart trawl-web
   ```

Three proxy settings are required for Trawl to work properly:

- **Pass the `Origin` header through unchanged.** nginx forwards `Origin` by default. Do not overwrite it with `proxy_set_header`. `trawl-web` matches the exact `Origin` value against `public_origins`, ignores `Host` and `X-Forwarded-*`, and returns `403` for unlisted origins.
- **Disable response buffering.** Live tail and dashboard updates stream over server-sent events. Setting `proxy_buffering off` delivers each event immediately (`trawl-web` also sends `X-Accel-Buffering: no`).
- **Keep `proxy_read_timeout` above both keepalives and query timeouts.** `trawld` sends SSE keepalives every 15 seconds, while a search sends nothing until it finishes (up to `[server] timeout_secs`, 30 seconds by default). A 60-second `proxy_read_timeout` covers both. If you raise `timeout_secs` past 60, raise `proxy_read_timeout` above it so nginx does not return `504`.

## Next steps

- Run the installation checks in [Verify the installation](/operate/deployment/#verify-the-installation).
- Create roles, keys, and custom TLS certificates in [Access and authentication](/operate/access/).
- Ship logs from Linux hosts with [Vector on Linux](/getting-started/vector-integration/).
