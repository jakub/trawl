---
title: Maintain the documentation
description: Build the documentation site locally, run automated checks, and keep each fact in one authoritative place.
---

The Trawl documentation site uses Astro and Starlight. Page sources are stored under `docs/src/content/docs/`, and `docs/astro.config.mjs` defines the sidebar navigation.

## Run the site locally

```bash
cd docs
npm ci
npm run dev
```

Astro prints a local loopback URL where you can verify that your edited pages render cleanly.

To test the static production bundle with Pagefind search enabled, build with preview mode and serve the output:

```bash
TRAWL_DOCS_PREVIEW=1 npm run build
TRAWL_DOCS_ALLOWED_HOSTS=docs.example.com npm run preview -- --host 0.0.0.0 --port 4321
```

`TRAWL_DOCS_PREVIEW=1` displays an unpublished-preview banner and emits `noindex, nofollow` metadata. `TRAWL_DOCS_ALLOWED_HOSTS` takes a comma-separated allowlist of hostnames. Binding to `0.0.0.0` exposes the preview on all IPv4 interfaces on the host. Press Ctrl+C to stop the preview server. Local previews never publish to production or modify any Trawl deployment.

## Check a change

```bash
cd docs
npm run check
```

`npm run check` builds the static site and runs `docs/scripts/check-docs.py`, which enforces these contracts:

- **Local links and fragments:** Every internal link and `#fragment` target in rendered HTML resolves to an existing page and element ID.
- **Empty renders and release placeholders:** No HTML page renders empty Markdown, no unrendered release placeholder survives in built HTML, and no `.mdx` source contains release placeholders.
- **Frontmatter:** Every `.md` and `.mdx` page defines non-empty `title` and `description` YAML fields.
- **TOML syntax:** Every `toml` code fence parses cleanly with Python's `tomllib.loads()`.
- **No bearer tokens on command lines (`TOKEN_ON_ARGV`):** No doc expands a bearer token variable or command substitution onto `curl` arguments.
- **DSL stage coverage:** `docs/src/content/docs/reference/dsl.md` defines a `### ` syntax heading for every `PipeStage` variant in `crates/trawl-core/src/ast.rs`.
- **Alert runbook parity:** Every alert in `monitoring/prometheus/trawl.rules.yml` and `chart/trawl/templates/prometheusrule.yaml` has one literal `https://trawl.sh/...` `runbook_url` pointing to a built page and fragment, and both files declare identical alert and URL inventories.
- **Browser UI links:** Every `https://trawl.sh` reference under `crates/trawl-web-ui/src/` is a complete string literal pointing to a built page and fragment.

Automated checks catch broken links and inventory drift, but they cannot prove that an operational procedure works. Run copyable install, configuration, and recovery commands in disposable infrastructure and verify the resulting server state rather than checking exit codes alone. State where every configuration snippet belongs, load full examples against real binaries, and test Helm examples with every documented value. For browser behavior, run a [full-app experiment](/contribute/experiments/) and record the revision and scenario tested.

The Docs CI workflow builds and checks every pull request that modifies `docs/` or `crates/trawl-core/src/ast.rs`. Branch and pull-request builds upload review artifacts and never overwrite the published release manual.

## Documentation and release scope

The release workflow builds the stable manual from the same resolved product commit as the release binaries, container image, Helm chart, and examples. Its release-tag banner links directly to that release, and `/release.json` records the product commit, workflow commit, release tag, and channel. The site deploys to Cloudflare Workers (`trawl-sh`), and the APT repository and crash symbols publish into the private Cloudflare R2 bucket only after release publication succeeds so both channels stay consistent.

Main-branch and pull-request builds set `TRAWL_DOCS_DEVELOPMENT=1` to mark the development manual. Their `documentation-site` workflow artifacts can describe features absent from the latest stable release and are never deployed to the stable site. Local previews use `TRAWL_DOCS_PREVIEW=1` for an unpublished-preview banner, while release builds set `TRAWL_DOCS_RELEASE_TAG` and leave `TRAWL_DOCS_DEVELOPMENT` unset.

For Helm install commands, pass `--version` followed by the release version placeholder. For GitHub links to files readers copy, use the release tag placeholder instead of a branch name. Release builds expand these placeholders from the release tag, while development builds link to `main` and omit `--version`. `docs/scripts/release-pins.mjs` enforces the allowed forms and rejects unrecognized placeholders. A rejected placeholder renders an empty page that `npm run check` catches. Astro clears its content cache whenever the active pin mode changes, so switching between development and release modes works in one checkout.

## Put each fact in one place

| Material | Owner |
| --- | --- |
| First-run setup and installation | **Start here** |
| Interactive search, CLI, TUI, saved queries, investigations, and agents | **Use Trawl** |
| Installing and configuring `trawld`, `trawl-web`, and log collectors | **Deploy** |
| Running, securing, troubleshooting, backing up, and maintaining a deployment | **Operate** |
| Syntax, endpoints, flags, config keys, event contracts, and error codes | **Reference** |
| Internal mechanisms, concurrency guarantees, and durability boundaries | **Architecture** |
| Local development, workspace layout, tests, and docs tooling | **Contribute** |
| Agent-specific workflows | Project skills under `.agents/skills/` |

Every task guide should state prerequisites, concrete steps, expected output, and failure diagnosis. Link to the owning reference or architecture page instead of copying contract tables across guides, and keep a known limitation beside the procedure it affects.

Assign each page one topic or task. When moving or renaming pages or headings, update `docs/astro.config.mjs` and every internal link, remove stub pages, and run `npm run check`.
