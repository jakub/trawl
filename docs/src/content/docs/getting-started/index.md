---
title: Install Trawl
description: Install the Trawl CLI and server packages from APT, a GitHub release tarball, or source.
---

If someone already runs a Trawl server for you, skip the server packages and [connect to the server](/start/connect/). To inspect Parquet files on disk without a server, install only the `trawl` CLI and follow [Query local Parquet](/start/local-parquet/). To evaluate the full stack locally on Linux with Docker, install the `trawl` CLI and follow the [Quick start](/getting-started/first-query/).

A full server installation runs these components:

| Component | Responsibility |
| --- | --- |
| `trawl` | CLI queries, local Parquet queries, MCP server, and the terminal UI |
| `trawld` | Ingest, WAL and Parquet storage, DuckDB query engine, and the HTTPS API |
| `trawl-web` | Browser UI and encrypted session proxy |
| `fleet-admin` | Fleet migrations, API keys, roles, and session keys |
| PostgreSQL | Fleet keystore and Trawl app-state database |

`trawld` generates a self-signed TLS certificate on its first start. To use your own certificate and key, set `[server] tls_cert_path` and `tls_key_path`.

Run every shell block on this page in Bash. On macOS, run `bash` first before pasting the commands.

## Install from APT on Debian or Ubuntu

`trawl-cli` installs `trawl`. `trawl-server` installs `trawld`, `trawl-web`, and `fleet-admin` with systemd units, default configuration, and service accounts. Both packages depend on the exact matching `trawl-runtime` package, which provides the shared DuckDB library and installs automatically through APT.

1. Download the repository signing key and verify its fingerprint. Minimal Debian cloud images omit `gpg`, so install `curl` and `gpg` first:

   ```bash
   sudo apt-get update && sudo apt-get install -y curl gpg
   curl -fsSL https://trawl.sh/gpg.key -o trawl.asc
   gpg --show-keys --with-fingerprint trawl.asc
   ```

   Confirm that the printed fingerprint matches the one below. If it differs, stop and do not install the key:

   ```text
   B0A5 9AF7 3CB2 A188 0E99  74FA 8D80 8761 AF51 151E
   ```

2. Install the key, configure the APT source, and install the packages:

   ```bash
   sudo install -m 0644 trawl.asc /usr/share/keyrings/trawl.asc
   echo "deb [signed-by=/usr/share/keyrings/trawl.asc] https://trawl.sh/apt stable main" \
     | sudo tee /etc/apt/sources.list.d/trawl.list
   sudo apt update
   sudo apt install trawl-cli trawl-server
   trawl --version
   ```

   APT reads the armored `.asc` key directly, so no format conversion is required. `trawl --version` prints the installed version and build details. On a client-only workstation, install only `trawl-cli`.

The server package writes `/etc/trawl/trawld.toml` and installs the `trawld` and `trawl-web` systemd units disabled and stopped. Before starting the services, [provision the PostgreSQL databases](/operate/deployment/#provision-the-databases), then add their connection strings (`FLEET_DATABASE_URL` and `TRAWL_DATABASE_URL`) to `/etc/default/trawld` as shown in [Debian and systemd](/operate/deploy-debian/). Once configured, enable and start both services:

```bash
sudo systemctl enable --now trawld trawl-web
```

`trawl-web` verifies `trawld` against the self-signed certificate that `trawld` writes to `/var/lib/trawl/tls/cert.pem` on its first start, referenced by `[web] upstream_ca_path`. Until `trawld` writes that file, `trawl-web` returns HTTP 503 (`upstream certificate not available`) for sign-in requests and loads the certificate automatically once it appears, without needing a restart. To supply your own certificate instead, see [Configure TLS](/operate/access/#configure-tls).

By default, `trawl-web` listens on `127.0.0.1:8090`. To reach the browser UI from other machines, place `trawl-web` behind an HTTPS reverse proxy and register its origin in `public_origins` as described in [Debian and systemd](/operate/deploy-debian/).

## Install from a GitHub release tarball

Linux tarballs include all four executables in `bin/`. Native macOS arm64 and Intel tarballs include the `trawl` CLI. Every tarball bundles its matching DuckDB shared library in `lib/trawl/`, and both directories must stay installed together.

- **Linux:** verified on Debian 12 (Bookworm) with the system `libstdc++6` and `libgcc-s1` packages installed.
- **macOS:** requires macOS 15 or newer (arm64 or Intel). Binaries use ad-hoc signatures and are not Apple Developer ID signed or notarized, so Gatekeeper may ask for explicit approval on first launch.

Pick a release tag from [GitHub releases](https://github.com/jakub/trawl/releases) and enter it with its leading `v` when prompted:

```bash
read -r -p 'Release tag, including v: ' TRAWL_RELEASE
case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) TRAWL_TARGET=x86_64-unknown-linux-gnu ;;
  Linux-aarch64) TRAWL_TARGET=aarch64-unknown-linux-gnu ;;
  Darwin-arm64) TRAWL_TARGET=aarch64-apple-darwin ;;
  Darwin-x86_64) TRAWL_TARGET=x86_64-apple-darwin ;;
  *) echo 'No release asset for this architecture'; exit 1 ;;
esac
TRAWL_ARCHIVE="trawl-$TRAWL_RELEASE-$TRAWL_TARGET"
curl --fail --location --output "$TRAWL_ARCHIVE.tar.gz" \
  "https://github.com/jakub/trawl/releases/download/$TRAWL_RELEASE/$TRAWL_ARCHIVE.tar.gz"
curl --fail --location --output "$TRAWL_ARCHIVE.tar.gz.sha256" \
  "https://github.com/jakub/trawl/releases/download/$TRAWL_RELEASE/$TRAWL_ARCHIVE.tar.gz.sha256"
case "$(uname -s)" in
  Linux) sha256sum --check "$TRAWL_ARCHIVE.tar.gz.sha256" || exit 1 ;;
  Darwin) shasum -a 256 --check "$TRAWL_ARCHIVE.tar.gz.sha256" || exit 1 ;;
esac
tar -xzf "$TRAWL_ARCHIVE.tar.gz"
sudo install -d /usr/local/bin /usr/local/lib/trawl
sudo install -m 0755 "$TRAWL_ARCHIVE"/bin/* /usr/local/bin/
sudo install -m 0644 "$TRAWL_ARCHIVE"/lib/trawl/* /usr/local/lib/trawl/
trawl --version
```

The final command prints the release version without its leading `v`. Release tarballs do not include systemd units, databases, or a data directory. See [Linux tarball deployment](/operate/deploy-tarball/) for service setup. On Linux, keep all four executables on the same release, and on both platforms keep the executables and `lib/trawl/` matched to the same release.

## Build from source

Building from source requires the pinned Rust toolchain, a native C toolchain, Python 3.11 or newer, and `curl`.

- Linux amd64 builds also require [Zig](https://ziglang.org/download/) and [cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild).
- Linux arm64 builds use the native GNU compiler and linker against the host's system libraries. To target the Debian 12 baseline on arm64, follow the container build in the [distribution helpers](https://github.com/jakub/trawl/blob/main/scripts/release/README.md).
- Building the Linux server with its embedded browser UI also requires Trunk and the Rust `wasm32-unknown-unknown` target.

The build helper downloads the checksum-verified official DuckDB library pinned by `Cargo.lock` with ICU, JSON, and Parquet support built in, so queries do not download extensions at runtime and UTC and IANA timezone behavior stay enabled.

### Build on Linux

Build the browser bundle, the shared DuckDB runtime, and all four executables, then install them under `/usr/local`:

```bash
git clone https://github.com/jakub/trawl.git
cd trawl
TRAWL_TARGET="$(rustc -vV | sed -n 's/^host: //p')"
(cd crates/trawl-web-ui && env -u NO_COLOR trunk build --release)
cargo xtask compress-web
bash scripts/release/build-distribution.sh "$PWD" "$TRAWL_TARGET" "$PWD/target/duckdb-runtime"
sudo install -d /usr/local/bin /usr/local/lib/trawl
sudo install -m 0755 \
  "target/$TRAWL_TARGET/release/trawl" \
  "target/$TRAWL_TARGET/release/trawld" \
  "target/$TRAWL_TARGET/release/trawl-web" \
  "target/$TRAWL_TARGET/release/fleet-admin" \
  /usr/local/bin/
sudo install -m 0644 target/duckdb-runtime/libduckdb.so /usr/local/lib/trawl/
trawl --version
```

### Build the CLI on macOS

On macOS 15 or newer, build and install the `trawl` CLI with native Cargo:

```bash
git clone https://github.com/jakub/trawl.git
cd trawl
TRAWL_TARGET="$(rustc -vV | sed -n 's/^host: //p')"
bash scripts/release/build-distribution.sh "$PWD" "$TRAWL_TARGET" "$PWD/target/duckdb-runtime" --cli-only
sudo install -d /usr/local/bin /usr/local/lib/trawl
sudo install -m 0755 "target/$TRAWL_TARGET/release/trawl" /usr/local/bin/
sudo install -m 0644 target/duckdb-runtime/libduckdb.dylib /usr/local/lib/trawl/
trawl --version
```

Each binary resolves its DuckDB library relative to its own path (`../lib/trawl`), so neither Linux nor macOS requires `LD_LIBRARY_PATH` or `DYLD_LIBRARY_PATH`. `trawl --version` prints the version from `Cargo.toml`. Always install `lib/trawl/` alongside the binaries.

## Next steps

Follow the [Quick start](/getting-started/first-query/) to run a disposable Docker trial with `trawl trial up`, or jump straight to [Deployment overview](/operate/deployment/) to bring up a production server.
