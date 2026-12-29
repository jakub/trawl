# Cut over `trawl.sh` to Cloudflare Workers and R2

> **Release freeze.** No release tag may be cut from Step 6 (apex cutover, `2026-12-18T20:11:02Z`) until **both** the `#465` pull request has merged **and** the 7-day soak has ended (`>= 2026-12-25T20:32Z`). Holding `v1.0.0` until the soak finishes keeps `gh-pages` and GitHub Pages a valid rollback target throughout the soak, and also leaves 7 days after Step 8b (`r2_publish.py bootstrap`, `2026-12-18T20:13:15Z`) for APT clients to refresh the by-hash `InRelease` before canonical indexes change (ADR-0070).

This runbook records the cutover of `trawl.sh` from GitHub Pages (`gh-pages`) to the `trawl-sh` Cloudflare Worker and private `trawl-sh` R2 bucket (ADR-0070, `#464`, `#465`), along with rollback during the 7-day soak and post-`v1.0.0` teardown.

Every step marked `[gate]` changes state outside this repository and requires explicit owner approval for that single step before execution. Published transcripts cited below are tailnet-only `plans` captures (`--keep`) linked from the `#465` pull request. Never write secret values into this file, logs, commits, or PRs; retrieve credentials via 1Password (`Homelab` vault) with `~/code/homelab/scripts/creds op read ...`.

## Recorded pre-cutover state

Captured from read-only Cloudflare and GitHub API queries on `2026-12-16` and re-verified immediately before cutover on `2026-12-18`.

- **Cloudflare account ID:** `1b1d6bab148209ec3d863d4862bcaf6b`
- **Zone:** `trawl.sh`, ID `4c1a30ef5582e8a27d4cd1c350e1e873`, plan `Free Website`, status `active`
- **Workers before cutover:** only `jakubdotme` (custom domains `jakub.me`, `next.jakub.me`). No `trawl-sh` Worker, no Worker routes on zone `trawl.sh`.
- **R2 buckets before cutover:** only `cloudflare-managed-eacc7315`.
- **Zone Logpush jobs before cutover:** `GET /zones/4c1a30ef5582e8a27d4cd1c350e1e873/logpush/jobs` returned `[]`.
- **GitHub state before cutover:** environments `copilot` and `github-pages` only; repository secret `GPG_PRIVATE_KEY`; `.github/workflows/release.yml` published docs and APT/symbols to `gh-pages`.
- **Live origin before cutover:** `https://trawl.sh/` answered `200` from GitHub Pages behind Cloudflare (`x-github-request-id`, `via: 1.1 varnish`, `x-fastly-request-id`), last-modified `Sun, 13 Dec 2026 04:50:16 GMT` (`v0.9.7`).

### Pre-cutover zone settings (`GET /zones/4c1a30ef5582e8a27d4cd1c350e1e873/settings`)

```json
{
  "always_use_https": "on",
  "automatic_https_rewrites": "on",
  "min_tls_version": "1.2",
  "security_header": {
    "strict_transport_security": {
      "enabled": true,
      "max_age": 31536000,
      "include_subdomains": false,
      "preload": false,
      "nosniff": true
    }
  },
  "ssl": "full",
  "tls_1_3": "zrt"
}
```

### Pre-cutover DNS records (`GET /zones/4c1a30ef5582e8a27d4cd1c350e1e873/dns_records`)

```json
[
  { "id": "c9ec94bb52ab41fc173c8fca2fa3cfd5", "name": "trawl.sh", "type": "A", "content": "185.199.108.153", "proxied": true, "ttl": 1 },
  { "id": "644e556281614b12229129b180c1d879", "name": "trawl.sh", "type": "A", "content": "185.199.109.153", "proxied": true, "ttl": 1 },
  { "id": "9921bb3a7f6eb182fd907c5e24ce0d19", "name": "trawl.sh", "type": "A", "content": "185.199.110.153", "proxied": true, "ttl": 1 },
  { "id": "0e47f7b6302533ede1d242c9adb605a5", "name": "trawl.sh", "type": "A", "content": "185.199.111.153", "proxied": true, "ttl": 1 },
  { "id": "44d5652b3c6eb88f12b4f0d2590452ca", "name": "www.trawl.sh", "type": "CNAME", "content": "trawl.sh", "proxied": true, "ttl": 1 },
  { "id": "265eafc49a0b3639075c0cef573fce5a", "name": "trawl.sh", "type": "CAA", "content": "0 issue \"sectigo.com\"", "proxied": false, "ttl": 1 },
  { "id": "f16022f142f94c41b8ae6d1e478f791a", "name": "trawl.sh", "type": "CAA", "content": "0 issue \"ssl.com\"", "proxied": false, "ttl": 1 },
  { "id": "3cfe876cf6c7a7d090a118f0c4748509", "name": "trawl.sh", "type": "CAA", "content": "0 issue \"pki.goog\"", "proxied": false, "ttl": 1 },
  { "id": "0f8a43c3bf45fa254e25c0ed258147be", "name": "trawl.sh", "type": "CAA", "content": "0 issue \"letsencrypt.org\"", "proxied": false, "ttl": 1 },
  { "id": "561d6a2d8a774445f081f57b6d44d79b", "name": "trawl.sh", "type": "MX", "content": ".", "priority": 0, "proxied": false, "ttl": 1 },
  { "id": "d728d3db5d66f079da4e2b4fd8ee34e9", "name": "trawl.sh", "type": "TXT", "content": "\"v=spf1 -all\"", "proxied": false, "ttl": 1 },
  { "id": "a244e8bca88fe55e31c14351097419e6", "name": "_dmarc.trawl.sh", "type": "TXT", "content": "\"v=DMARC1; p=reject; rua=mailto:ac11b85f905a4e8b930a94541c2dd894@dmarc-reports.cloudflare.net\"", "proxied": false, "ttl": 1 },
  { "id": "1c0c3195e5fc5ec16a8f5fabedb6c1b7", "name": "_github-pages-challenge-jakub.trawl.sh", "type": "TXT", "content": "\"ef491e6b787bb16825f94d6506c4e3\"", "proxied": false, "ttl": 1 }
]
```

### Pre-cutover zone rulesets (`GET /zones/4c1a30ef5582e8a27d4cd1c350e1e873/rulesets`)

No `http_request_dynamic_redirect` or `http_response_headers_transform` ruleset existed before cutover. Two zone rulesets were present:

```json
[
  {
    "id": "c12f4a5376d347ec87999ecd34562f03",
    "phase": "http_request_firewall_custom",
    "version": "1",
    "rules": [
      {
        "id": "45bed2422ad54191a39c044c5e50a12b",
        "action": "block",
        "description": "baseline: block scanner paths",
        "enabled": true,
        "expression": "(starts_with(http.request.uri.path, \"/.env\") or starts_with(http.request.uri.path, \"/.git\") or starts_with(http.request.uri.path, \"/wp-\") or http.request.uri.path contains \"xmlrpc.php\" or lower(http.request.uri.path) contains \"phpmyadmin\" or starts_with(http.request.uri.path, \"/cgi-bin\"))"
      }
    ]
  },
  {
    "id": "4a2ad00d16d248d4845e553a25d2fce5",
    "phase": "http_request_cache_settings",
    "version": "2",
    "rules": [
      {
        "id": "c8a0c813f44645f68dc6c1f3281927f5",
        "action": "set_cache_settings",
        "description": "baseline: cache github pages html at the edge, origin TTL; apt repo excluded",
        "enabled": true,
        "expression": "(http.host eq \"trawl.sh\" and not starts_with(http.request.uri.path, \"/apt/\"))",
        "action_parameters": {
          "browser_ttl": { "mode": "respect_origin" },
          "cache": true,
          "edge_ttl": { "mode": "respect_origin" }
        }
      }
    ]
  }
]
```

Bot Fight Mode was enabled (`fight_mode: true`, `enable_js: true`), which injects the Cloudflare precursor `<script>` before `</body>` on HTML pages (identical across both GitHub Pages and Workers).

## Cutover procedure (Steps 1–10)

### Step 1. `[gate]` Bucket, credentials, and GitHub environments

1. Created private R2 bucket `trawl-sh` (`WNAM`, `Standard`, jurisdiction `default`, `r2.dev` disabled, no custom domain) on `2026-12-18T19:46:45Z`.
2. Installed indefinite bucket lock rules on `trawl-sh`:
   - `lock-apt-pool-indefinite`: prefix `apt/pool/`, condition `Indefinite`, `enabled: true`
   - `lock-symbols-indefinite`: prefix `symbols/`, condition `Indefinite`, `enabled: true`
3. Created two Cloudflare account tokens:
   - `trawl-sh-r2` (ID `ef0cadf0fe9e6f0e4927834c39f1caec`): bucket-scoped (`com.cloudflare.edge.r2.bucket.1b1d6bab148209ec3d863d4862bcaf6b_default_trawl-sh`) `Workers R2 Storage Bucket Item Read` + `Workers R2 Storage Bucket Item Write`. S3 credentials use the token ID as `AWS_ACCESS_KEY_ID` and `SHA-256(token_value)` as `AWS_SECRET_ACCESS_KEY`, endpoint `https://1b1d6bab148209ec3d863d4862bcaf6b.r2.cloudflarestorage.com`.
   - `trawl-sh-deploy` (ID `5c328cce0d40e687121646055c80eac0`): account-scoped `Workers Scripts Write`, `Workers Scripts Read`, and `Workers Metadata Read-Only`.
4. Store both tokens in 1Password (`Homelab` vault) as `Cloudflare - trawl-sh-r2` and `Cloudflare - trawl-sh-deploy`.
5. Created two GitHub environments on `jakub/trawl`, both restricted to `v*` tags only (`protected_branches: false`, `custom_branch_policies: true`, tag policy `v*`):
   - `cloudflare-site`: `CLOUDFLARE_API_TOKEN`, `CLOUDFLARE_ACCOUNT_ID`
   - `cloudflare-apt`: `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `TRAWL_S3_ENDPOINT`, `TRAWL_S3_BUCKET`, `GPG_PRIVATE_KEY` (transferred from the release signing keyring on `max`, fingerprint `B0A59AF73CB2A1880E9974FA8D808761AF51151E`; repository-level `GPG_PRIVATE_KEY` remains until Teardown).

### Step 2. Premise check: R2 conditional create and bucket lock

*Evidence: published capture "Step 2: R2 premise check" (linked from `#465` PR).*

1. **Step 2A (before seed):** wrote `_premise-check/conditional-create.txt` with `If-None-Match: *` twice using `r2_publish.Bucket`:
   - First `PUT`: `HTTP 200`
   - Second `PUT`: `HTTP 412` (stored bytes unchanged)
   - Deleted the unlocked scratch key (`HTTP 204`) and confirmed bucket object count returned to `0` so `r2_publish.py seed`'s empty-bucket guard could run unmodified.
2. **Step 2B (immediately after Step 3 seed, before any Worker deploy):** tested overwrite (`PUT`) and deletion (`DELETE`) against real seeded objects under both locked prefixes (`apt/pool/trawl-cli_0.9.7-1_amd64.deb` and `symbols/trawld/AF0B03B2F336653AB2B9E26F08D980B70/trawld.sym`). All four requests returned `HTTP 409 ObjectLockedByBucketPolicy`, and `GET` verified unchanged SHA-256 digests on both objects.

### Step 3. Seed the bucket from `origin/gh-pages`

*Evidence: published capture "Step 3: R2 seed inventory" (linked from `#465` PR).*

`v0.9.6` (2026-12-07) and `v0.9.7` (2026-12-13) shipped after prep, so the seed used the live `origin/gh-pages` tip (`2e8558bb4fb42eb0b8213f87f8e197678f3862a2`):

```sh
python3 scripts/release/r2_publish.py \
  --public-key docs/public/gpg.key \
  seed \
  --git-dir /home/jakub/code/trawl/.git \
  --commit 2e8558bb4fb42eb0b8213f87f8e197678f3862a2
```

Result (`2026-12-18T19:49:11Z`–`19:50:12Z`): **37 objects** uploaded and verified byte-for-byte on re-download:
- 7 `apt/dists/stable/` files (`InRelease`, `Release`, `Release.gpg`, `amd64`/`arm64` `Packages` and `Packages.gz`)
- 6 `v0.9.7-1` `.deb` packages (`trawl-cli`, `trawl-runtime`, `trawl-server` × `amd64`/`arm64`)
- 4 `symbols/libduckdb.so/` `.sym` files (24.9–39.2 MiB each)
- 20 `symbols/trawld/` `.sym` files (18.2–56.2 MiB each)

### Step 4. `[gate]` Staging on `next.trawl.sh`

1. Extracted the static asset tree from `2e8558bb4fb42eb0b8213f87f8e197678f3862a2`, removed `apt/`, `symbols/`, `CNAME`, and `.nojekyll`, and deployed `trawl-sh` via `npx wrangler deploy` using `trawl-sh-deploy` (Version ID `6e5dd394-b20e-4759-870b-b4f854024e45`). Verified `workers_dev: false` and `previews_enabled: false` through the API with the same token.
2. Attached `next.trawl.sh` as a Worker custom domain on `trawl-sh` (domain ID `3c7770d42097ae4364e6ecbf5f204b22b667b9be`, `enabled: true`, `previews_enabled: false`).
3. Created response-header Transform Rule `a31a6dd0acaf41109ac190d0f5a02912` (ruleset `a293564b329248548c99d28a5ee36ea5`, phase `http_response_headers_transform`) setting `X-Robots-Tag: noindex` for `http.host eq "next.trawl.sh"`.

### Step 5. Staging smoke (`https://next.trawl.sh`)

*Evidence: published capture "Step 5: Staging smoke (next.trawl.sh)" (linked from `#465` PR).*

All checks passed on `2026-12-18T19:54:40Z`–`19:55:20Z`:
- 144/144 static docs files byte-identical to `2e8558bb4` (excluding the zone's Bot Fight Mode precursor script on 51 HTML pages).
- 7/7 `apt/dists/stable/` files byte-identical to `2e8558bb4`.
- `/gpg.key` returned `200`, `Content-Type: application/pgp-keys`, `Cache-Control: public, max-age=300, must-revalidate`, fingerprint `B0A59AF73CB2A1880E9974FA8D808761AF51151E`.
- `/does-not-exist-smoke-check` returned `404` with `404.html`; `/CNAME`, `/.nojekyll`, `/apt/does-not-exist`, and `/symbols/does-not-exist` returned `404` (`text/plain; charset=utf-8` under `/apt` and `/symbols`).
- `symbols/trawld/035BAE32E20F5165C007BB965037DC220/trawld.sym` (58,931,404 bytes) returned `200` with exact SHA-256 and `206` for `Range: bytes=0-1023`.
- Edge compression check (`HEAD -H 'Accept-Encoding: gzip'` on `.sym`, `InRelease`, and canonical `Packages`): no `Content-Encoding`, exact `Content-Length`, strong `ETag`, `no-transform` present on all three.
- `X-Robots-Tag: noindex` present; single `Strict-Transport-Security: max-age=31536000`.
- Stock `debian:stable` container ran `apt-get update` and `apt-get install --download-only trawl-cli`, downloading `trawl-cli_0.9.7-1_amd64.deb` with matching SHA-256.

### Step 6. `[gate]` Apex cutover

*Evidence: published capture "Steps 6–9: Apex cutover, SSL strict, bootstrap, and post-state" (linked from `#465` PR).*

1. Re-read live DNS and confirmed all four `185.199.108-111.153` A records and the proxied `www` CNAME matched pre-state.
2. Added Single Redirect rule `2df38bd6ae5c4fb086f6d541d771b808` (ruleset `0f87fdb1dc704919994c9f2a7aabbb56`, phase `http_request_dynamic_redirect`): `http.host eq "www.trawl.sh"` → `301` to `concat("https://trawl.sh", http.request.uri.path)` with `preserve_query_string: true`. Kept the proxied `www` CNAME.
3. Deleted the four Pages A records (`2026-12-18T20:11:02.831Z`–`20:11:03.814Z`) and immediately attached `trawl.sh` to Worker `trawl-sh` (domain ID `481265c20fe82b8510117941a6dd6198852a00c7`, completed `2026-12-18T20:11:04.433Z`, **API gap: 1,602 ms**).
4. Managed `AAAA 100::` record (`20bd117ef1f9d19f96935a844d965fa4`, `proxied: true`, `read_only: true`) appeared at `2026-12-18T20:11:04.658Z`. First live probe at `2026-12-18T20:11:15.699Z` answered `HTTP/2 200` from the Worker with no GitHub Pages headers.

### Step 7. Apex smoke (`https://trawl.sh`)

Passed on `2026-12-18T20:11:15Z`–`20:11:33Z`: full Step 5 suite against `https://trawl.sh`, plus `https://www.trawl.sh/operate/health/?q=smoke1` → `301` `https://trawl.sh/operate/health/?q=smoke1`, exactly one `Strict-Transport-Security` header, no `X-Robots-Tag`, `workers_dev` and previews off, and Worker domains `["next.trawl.sh", "trawl.sh"]`.

### Step 8. `[gate]` SSL Full (strict) and APT by-hash bootstrap

1. Patched zone `trawl.sh` SSL mode to `strict` (`2026-12-18T20:12:13Z`, `certificate_status: active`).
2. Repeated Step 7 apex smoke under SSL `strict` (`2026-12-18T20:12:25Z`–`20:12:43Z`): passed 100%.
3. **Bootstrap (ADR-0070 / `#464` handoff):** ran `python3 scripts/release/r2_publish.py --public-key docs/public/gpg.key bootstrap` (`2026-12-18T20:13:11Z`–`20:13:15Z`), creating the 4 `by-hash/SHA256/` index objects and re-signing `Release`, `Release.gpg`, and `InRelease` with `Acquire-By-Hash: yes` (zero canonical index or pool changes).
4. Re-ran apex smoke + `debian:stable` `apt-get -o Debug::Acquire::https=true update` (`2026-12-18T20:14:10Z`–`20:14:26Z`): confirmed `GET /apt/dists/stable/main/binary-amd64/by-hash/SHA256/ab138e7a4488c67a1b866ac989305a044e658e76418f565f9bc94d7364d6cfa1` and clean `trawl-cli 0.9.7-1` download.

### Step 9. `[gate]` Detach `next.trawl.sh` and delete staging transform rule

Executed `2026-12-18T20:32:07Z`:
1. Detached `next.trawl.sh` (`3c7770d42097ae4364e6ecbf5f204b22b667b9be`) and confirmed zero DNS records remain on `next.trawl.sh`.
2. Deleted staging transform ruleset `a293564b329248548c99d28a5ee36ea5`.
3. Verified via API: Worker `trawl-sh` domains are `["trawl.sh"]` only, `workers_dev: false`, `previews_enabled: false`, zone SSL `strict`.

### Step 10. 7-day soak (`2026-12-18` through `2026-12-25` UTC)

During the soak:
- GitHub Pages stays enabled, `gh-pages` stays frozen at `2e8558bb4fb42eb0b8213f87f8e197678f3862a2`, and the `_github-pages-challenge-jakub` TXT stays intact.
- Merge the `#465` PR so `release.yml` targets Cloudflare before `v1.0.0`.
- At the end of the 7-day soak (`>= 2026-12-25T20:32Z`), query Cloudflare GraphQL Analytics and post the query and counts on `#465` (daily zone request counts, 4xx/5xx counts under `/apt/` and `/symbols/`, and any `429` responses):

```graphql
query SoakReport($zoneTag: string!, $since: Date!, $until: Date!, $sinceTs: Time!, $untilTs: Time!) {
  viewer {
    zones(filter: { zoneTag: $zoneTag }) {
      daily: httpRequests1dGroups(
        limit: 14
        orderBy: [date_ASC]
        filter: { date_geq: $since, date_leq: $until }
      ) {
        dimensions { date }
        sum {
          requests
          responseStatusMap { edgeResponseStatus requests }
        }
      }
      prefixErrors: httpRequestsAdaptiveGroups(
        limit: 100
        filter: {
          datetime_geq: $sinceTs
          datetime_leq: $untilTs
          edgeResponseStatus_geq: 400
          OR: [
            { clientRequestPath_like: "/apt/%" }
            { clientRequestPath_like: "/symbols/%" }
          ]
        }
      ) {
        count
        dimensions {
          edgeResponseStatus
        }
      }
      rateLimited: httpRequestsAdaptiveGroups(
        limit: 10
        filter: {
          datetime_geq: $sinceTs
          datetime_leq: $untilTs
          edgeResponseStatus: 429
        }
      ) {
        count
      }
    }
  }
}
```

Variables: `zoneTag = "4c1a30ef5582e8a27d4cd1c350e1e873"`, `since = "2026-12-18"`, `until = "2026-12-26"`, `sinceTs = "2026-12-18T20:11:00Z"`, `untilTs = "2026-12-26T00:00:00Z"`.

## Rollback (during the 7-day soak, before any Cloudflare release)

> Releases published to R2 are not in `gh-pages`. Once `v1.0.0` (or any release) publishes through Cloudflare, rollback means rolling forward.

The `www.trawl.sh` redirect rule (`0f87fdb1dc704919994c9f2a7aabbb56`) stays in place; it works with either origin.

Authenticate the commands below with a Cloudflare operator credential (dashboard/MCP session or an operator API token with Zone SSL Edit, Zone DNS Edit, and Account Workers Custom Domains Edit permissions). Do **not** use `Cloudflare - trawl-sh-deploy`, which holds Workers Scripts permissions only.

0. **`[gate]` Set zone SSL mode back to `full` and confirm it took effect before moving DNS.** (GitHub Pages has no certificate for `trawl.sh`; detaching the Worker while SSL is `strict` causes `526` errors.)

```sh
CF="https://api.cloudflare.com/client/v4"
ZONE_ID="4c1a30ef5582e8a27d4cd1c350e1e873"
ACCOUNT_ID="1b1d6bab148209ec3d863d4862bcaf6b"

curl -fsS -m 30 -X PATCH \
  -H "Authorization: Bearer $CLOUDFLARE_API_TOKEN" \
  -H "Content-Type: application/json" \
  --data '{"value":"full"}' \
  "$CF/zones/$ZONE_ID/settings/ssl" \
  | jq -e '.success and .result.value == "full"'

curl -fsS -m 30 \
  -H "Authorization: Bearer $CLOUDFLARE_API_TOKEN" \
  "$CF/zones/$ZONE_ID/settings/ssl" \
  | jq -e '.success and .result.value == "full"'
```

1. **`[gate]` Detach `trawl.sh` from Worker `trawl-sh`:**

```sh
DOMAIN_ID=$(curl -fsS -m 30 -H "Authorization: Bearer $CLOUDFLARE_API_TOKEN" \
  "$CF/accounts/$ACCOUNT_ID/workers/domains?service=trawl-sh" \
  | jq -er '.result[] | select(.hostname == "trawl.sh") | .id')

curl -fsS -m 30 -X DELETE -H "Authorization: Bearer $CLOUDFLARE_API_TOKEN" \
  "$CF/accounts/$ACCOUNT_ID/workers/domains/$DOMAIN_ID" | jq -e '.success'
```

2. **Wait until the managed `AAAA 100::` record is gone:**

```sh
curl -fsS -m 30 -H "Authorization: Bearer $CLOUDFLARE_API_TOKEN" \
  "$CF/zones/$ZONE_ID/dns_records?name=trawl.sh" \
  | jq '[.result[] | select(.type == "A" or .type == "AAAA" or .type == "CNAME")]'
# Expect: []
```

3. **`[gate]` Recreate the four proxied GitHub Pages A records:**

```sh
for ip in 185.199.108.153 185.199.109.153 185.199.110.153 185.199.111.153; do
  curl -fsS -m 30 -X POST \
    -H "Authorization: Bearer $CLOUDFLARE_API_TOKEN" \
    -H "Content-Type: application/json" \
    --data "{\"type\":\"A\",\"name\":\"trawl.sh\",\"content\":\"$ip\",\"proxied\":true,\"ttl\":1}" \
    "$CF/zones/$ZONE_ID/dns_records" | jq -e '.success'
done
```

4. **Smoke the GitHub Pages origin:** confirm `curl -sSI https://trawl.sh/` returns `HTTP/2 200` with `x-github-request-id`, `https://trawl.sh/gpg.key` matches `docs/public/gpg.key`, and `https://trawl.sh/apt/dists/stable/InRelease` returns `200`.
5. **Revert the `#465` PR** if it has already merged, so `release.yml` points back at `gh-pages`.

## Teardown (after 7-day soak and `v1.0.0` publishes through Cloudflare)

Run Teardown only after the 7-day soak report is posted on `#465`, `v1.0.0` has published through `publish-docs` and `publish-apt`, and its apex smoke passes. Every step below is `[gate]`:

1. **`[gate]` Archive `gh-pages` as a verified git bundle** and record where it is stored:

```sh
git fetch origin gh-pages
git bundle create trawl-gh-pages-backup.bundle refs/remotes/origin/gh-pages
git bundle verify trawl-gh-pages-backup.bundle
sha256sum trawl-gh-pages-backup.bundle
```

   *(Historical archive only: once `v1.0.0` publishes to R2, do **not** restore this pre-`v1.0.0` `gh-pages` bundle as a production rollback target — doing so would downgrade users to `v0.9.7` and break §Rollback's roll-forward-only contract. Post-`v1.0.0` recovery rolls forward on Cloudflare using the R2 bucket and GitHub release artifacts.)*

2. **`[gate]` Disable GitHub Pages** on `jakub/trawl`:

```sh
gh api --method DELETE repos/jakub/trawl/pages
```

3. **`[gate]` Delete the `gh-pages` branch:**

```sh
git push origin --delete gh-pages
```

4. **`[gate]` Clean up obsolete Cloudflare records/rules and repo secret:**
   - Delete DNS record `_github-pages-challenge-jakub.trawl.sh` (`1c0c3195e5fc5ec16a8f5fabedb6c1b7`).
   - Delete the legacy GitHub Pages cache ruleset (`4a2ad00d16d248d4845e553a25d2fce5`).
   - Delete the repository-level `GPG_PRIVATE_KEY` secret (`gh secret delete GPG_PRIVATE_KEY --repo jakub/trawl`); `cloudflare-apt` owns the sole copy.
5. **`[gate]` Follow-up commit on `jakub/trawl`:** delete `docs/public/CNAME` and `docs/public/.nojekyll` (and remove the `Ignoring asset: CNAME` / `Ignoring asset: .nojekyll` grep assertions from `.github/workflows/docs.yml` and `.github/workflows/release.yml`, plus update `scripts/release/test_publication_order.py`).
6. **`[gate]` Fieldnotes PR:** remove the `trawl.sh` SSL Full exception from `knowledge/systems/cloudflare.md`.
