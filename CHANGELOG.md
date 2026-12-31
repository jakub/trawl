# Changelog

## 1.0.0

The [1.0 release notes](docs/releases/v1.0.0.md) introduce Trawl, shared
investigations and the MCP server. Since 0.9.7, agents can discover five
built-in guides, local guidance and custom skills over stdio or HTTP.

Before starting 1.0 on a 0.9.7 installation, [check existing grants and
back up the installation](docs/launch/1.0-release-notes.md#upgrading-from-097).
The first start applies two database migrations.

## 0.9.7

See the [0.9.7 release notes](docs/releases/v0.9.7.md) for the optional HTTP
MCP listener, investigation cursors, untrusted text in tool replies, and
fixes for live charts and terminal pastes.

## 0.9.6

See the [0.9.6 release notes](docs/releases/v0.9.6.md) for batched HTTP ingest
WAL syncs, jemalloc, JSON functions that read a non-JSON line as null, query
advice, and the changed fields of trawld's own WAL sync event.

## 0.9.5

See the [0.9.5 release notes](docs/releases/v0.9.5.md) for the 1.0 release
candidate's query-language fixes, run caps, token scoping, terminal-safe
output, and what to back up before upgrading.

## 0.9.4

See the [0.9.4 release notes](docs/releases/v0.9.4.md) for the MCP server,
captured results, investigations, the new API result format, and what to back
up before upgrading.

## 0.9.3

See the [0.9.3 release notes](docs/releases/v0.9.3.md) for the server-wide
request limit, the Vector service-name fix, and what existing installations
should check before upgrading.

## 0.9.2

See the [0.9.2 release notes](docs/releases/v0.9.2.md) for the fixes from the
0.9.1 install walk, the syslog time-zone change, and what existing Debian and
Helm installations should check before upgrading.

## 0.9.1

See the [0.9.1 release notes](docs/releases/v0.9.1.md) for shipped capabilities,
fixes, and the trawl-web certificate change for Helm installations.

## 0.9.0

See the [0.9.0 release notes](docs/releases/v0.9.0.md) for shipped capabilities,
installation choices, and the fresh-state requirement for existing deployments.

## Initial release preparation

The [prepared 1.0 announcement](docs/releases/v1.0.0.md) introduces the product,
installation choices, requirements, and limits. It is unpublished. The
[launch review notes](docs/launch/1.0-release-notes.md) track the remaining
verification and publication work; the support decisions are settled.

The [historical pre-1.0 changelog](docs/history/pre-1.0/README.md) preserves the
previous development journal byte-for-byte. Its intermediate changes are not
installation or upgrade instructions.
