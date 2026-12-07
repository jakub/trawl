---
title: Deploy from a Linux tarball
description: Install trawld, trawl-web, and fleet-admin from a standalone Linux release archive without APT or Helm.
---

The Linux [release tarball](/getting-started/#install-from-a-github-release-tarball) contains all four executables (`trawl`, `trawld`, `trawl-web`, and `fleet-admin`), the shared DuckDB library in `lib/trawl/`, the Trawl and DuckDB licenses, and `distribution.json`. It ships no systemd units, system users, or directories, so you create those yourself.

Before you start, [provision the `fleet` and `trawl` PostgreSQL databases](/operate/deployment/#provision-the-databases).

## Download and verify the archive

Pick a release tag (with its leading `v`) from [GitHub releases](https://github.com/jakub/trawl/releases), verify its SHA-256 checksum, and install the binaries alongside the shared runtime:

```bash
read -r -p 'Release tag, including v: ' TRAWL_RELEASE
case "$(uname -m)" in
  x86_64) TRAWL_TARGET=x86_64-unknown-linux-gnu ;;
  aarch64) TRAWL_TARGET=aarch64-unknown-linux-gnu ;;
  *) echo 'Unsupported architecture'; exit 1 ;;
esac
TRAWL_ARCHIVE="trawl-$TRAWL_RELEASE-$TRAWL_TARGET"
curl --fail --location --output "$TRAWL_ARCHIVE.tar.gz" \
  "https://github.com/jakub/trawl/releases/download/$TRAWL_RELEASE/$TRAWL_ARCHIVE.tar.gz"
curl --fail --location --output "$TRAWL_ARCHIVE.tar.gz.sha256" \
  "https://github.com/jakub/trawl/releases/download/$TRAWL_RELEASE/$TRAWL_ARCHIVE.tar.gz.sha256"
sha256sum --check "$TRAWL_ARCHIVE.tar.gz.sha256"
tar -xzf "$TRAWL_ARCHIVE.tar.gz"
sudo install -d /usr/local/bin /usr/local/lib/trawl
sudo install -m 0755 "$TRAWL_ARCHIVE"/bin/* /usr/local/bin/
sudo install -m 0644 "$TRAWL_ARCHIVE"/lib/trawl/* /usr/local/lib/trawl/
trawl --version
```

Keep `bin/` and `lib/trawl/` under the same prefix (such as `/usr/local`) so each binary locates `libduckdb.so` automatically without `LD_LIBRARY_PATH`. Keep all four executables on the same release version.

## Create users, directories, and configuration

1. Create dedicated system users for `trawld` and `trawl-web`, adding `trawl-web` to the `trawl` group:

   ```bash
   sudo useradd --system --user-group --home-dir /var/lib/trawl --shell /usr/sbin/nologin trawl
   sudo useradd --system --gid trawl --no-create-home --shell /usr/sbin/nologin trawl-web
   ```

2. Create the state directory before starting `trawld` for the first time:

   ```bash
   sudo install -d -o trawl -g trawl -m 0750 /var/lib/trawl
   ```

   Create `/var/lib/trawl` at mode `0750` ahead of time. A missing parent directory created by `trawld` defaults to `0700`, which prevents `trawl-web` from reaching `web.cookie` and `tls/cert.pem`.

3. Create a 32-byte session cookie key readable by `trawl` and the `trawl` group:

   ```bash
   sudo install -o trawl -g trawl -m 0640 /dev/null /var/lib/trawl/web.cookie
   head -c 32 /dev/urandom | sudo tee /var/lib/trawl/web.cookie > /dev/null
   ```

4. Create `/etc/trawl/trawld.toml` owned by `root:trawl` with mode `0640`:

   ```toml
   [server]
   http_addr = "0.0.0.0:5514"

   [data]
   path = "/var/lib/trawl/data"

   [web]
   public_origins = ["https://trawl.example.com", "http://127.0.0.1:8090"]
   cookie_secret_path = "/var/lib/trawl/web.cookie"
   upstream_ca_path = "/var/lib/trawl/tls/cert.pem"
   ```

   Keep `[web] upstream_ca_path` pointed at `/var/lib/trawl/tls/cert.pem` when using the self-signed certificate that `trawld` generates. Without it, `trawl-web` validates the self-signed certificate against system root CAs and every sign-in fails. If you provide your own API TLS certificate, point `upstream_ca_path` at its issuing CA instead.

   Supply `FLEET_DATABASE_URL` and `TRAWL_DATABASE_URL` in the environment of your `trawld` service, or set `[auth] database_url` and `[storage] database_url` in `/etc/trawl/trawld.toml`.

5. Apply the Fleet database schema if you have not already done so:

   ```bash
   read -r -s -p 'Fleet DSN: ' DATABASE_URL && export DATABASE_URL
   fleet-admin migrate
   unset DATABASE_URL
   ```

## Storage paths and permissions

Use a filesystem that supports Unix permissions under `/var/lib/trawl`, and follow these path requirements:

- **Owner-only data directories.** `trawld` sets its process umask to `077`, creates a missing data directory at `0700`, and strips group and other permissions from `[data] path` and any external `[ingest] wal_dir` on every start. If `trawld` cannot update permissions (for example, on a read-only mount whose backing directory is not owner-only), startup fails with the path, owner, mode, and fix.
- **No symlinks as data or staging roots.** `[data] path` cannot end in a symlink. Any external WAL directory and the repin staging roots (`<data>.repin-next` and `<data>.repin-aside`) must be real directories.
- **Scratch and captured results.** Query spill, hot-buffer snapshots, and export staging use `<data.path>.query-scratch` by default, and captured results use `<data.path>.results`. `trawld` enforces mode `0700` and keeps an exclusive lock on both directories. It writes no large files to `TMPDIR`. See [query scratch and budgets](/reference/configuration/#query-scratch-and-budgets) and [the results root](/reference/configuration/#the-results-root).
- **Read-only local Parquet directories.** With `[ingest] enabled = false`, `trawld` can serve an unversioned read-only Parquet directory (owner-only, such as mode `0500`) without modifying it. Point `[server] query_scratch_dir` and `[server] results_dir` at writable `0700` directories owned by `trawl`. To inspect standalone files without running a daemon, use [Query local Parquet](/start/local-parquet/).

## Run under systemd or another supervisor

Configure your service manager to run both processes:

- Run `/usr/local/bin/trawld --config /etc/trawl/trawld.toml --no-monitor` as user `trawl` with `FLEET_DATABASE_URL` and `TRAWL_DATABASE_URL` in its environment.
- Run `/usr/local/bin/trawl-web --config /etc/trawl/trawld.toml` as user `trawl-web` (in group `trawl`).

Start from the packaged systemd unit templates in [`crates/trawl-server/debian/`](https://github.com/jakub/trawl/tree/{{release.tag}}/crates/trawl-server/debian) and adjust `ExecStart` to `/usr/local/bin/`. Your supervisor does not need a `UMask` setting because `trawld` sets its own umask to `077` before creating files.

## Next steps

- Put a TLS reverse proxy in front of `trawl-web` using [Put `trawl-web` behind a reverse proxy](/operate/deploy-debian/#put-trawl-web-behind-a-reverse-proxy).
- Run all three diagnostic checks in [Verify the installation](/operate/deployment/#verify-the-installation).
- Create roles, API keys, and custom TLS certificates in [Access and authentication](/operate/access/).
