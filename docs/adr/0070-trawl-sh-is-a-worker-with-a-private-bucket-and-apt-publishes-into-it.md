# trawl.sh is a Worker with a private bucket, and APT publishes into it

status: accepted (2026-12-04): prep ruling record for moving trawl.sh off GitHub Pages

GitHub Pages served trawl.sh from the `gh-pages` branch: the manual, the
APT repository, `gpg.key`, `release.json` and the Breakpad symbol store.
Pages has no certificate for trawl.sh, so the zone could not run SSL
Full (strict), and the branch had grown to 2.87 GB. Workers static
assets refuse any file over 25 MiB, and 14 symbol files are larger.

## Decision

**One Worker serves every trawl.sh URL.** Static assets carry the
manual, `release.json` and `gpg.key`. A private R2 bucket holds
`apt/` and `symbols/`, and the Worker serves those two prefixes
through its bucket binding. No URL changes, and there is no second
hostname, so an operator whose egress allows only trawl.sh keeps
working. The Worker runs on Workers Free: zone traffic peaked at 3,917
requests a day in the 30 days before the move, under 4% of the 100,000
daily invocations Free allows. Past that limit the Worker's paths
answer 429, and the fix is Workers Paid, not a design change. The owner
chose no alarm for that limit.

**The bucket is APT's source of truth.** A release reads the previous
signed `InRelease`, checks it against the pinned signing key, and merges
the incoming packages into the indexes it names. It never downloads the
pool. A pool or symbol object is written only if absent; an existing
object with the same bytes is a successful retry, and different bytes
stop the release. `stable` never moves to a lower version. Indexes are
also published by hash (`Acquire-By-Hash`), and `InRelease` is written
last, so a client reading during a release sees one whole generation.
`Release` carries no `Valid-Until`, because the repository is signed
only at release time.

**The seeded repository is bootstrapped before any release.** The seed
keeps the `gh-pages` `InRelease` byte for byte, so its signature stays
valid, and that file does not advertise `Acquire-By-Hash`. A stock
client holding it fetches the canonical index paths. A separate
bootstrap step re-signs the unchanged indexes with `Acquire-By-Hash`,
and a release refuses a repository that has not had it. Canonical
indexes change only once a by-hash `InRelease` is live, so the bootstrap
runs well before the first release that changes an index.

**History is not migrated.** Only the packages the index names move to
the bucket; older packages remain release assets on GitHub. Only
`trawld` links the crash-dump capture, so a dump can name only `trawld`
and `libduckdb.so` modules: every published build of those two moves,
and releases stop publishing symbols for the other binaries.

**`gpg.key` is reviewed source.** It is a committed asset, and a check
proves its fingerprint equals the key that signs `InRelease`. A bucket
credential cannot replace it.

**Credentials split by blast radius.** The Workers deploy token is
account-wide, so it lives in a GitHub environment that only release
tags can use. The bucket's object credentials and the signing key live
in a second environment, and the docs deploy never sees them.

## Considered Options

- **A public bucket on `dl.trawl.sh` behind a redirect.** No Worker
  code, and range requests come free. Rejected: a second hostname
  breaks egress allowlists for an install path already published on
  trawl.sh, and traffic is far from the Free limit that motivated it.
- **Migrate the whole pool and every symbol.** Rejected by the owner:
  nobody installs the old packages, and only two modules' symbols can
  ever symbolize a dump.
- **`Valid-Until` on `Release`.** Rejected: with no scheduled signer,
  every host would fail `apt update` once a quiet period outlasted the
  window.
