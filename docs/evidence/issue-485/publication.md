# Publishing local guidance

These checks use synthetic roles and disposable databases. They cover the two direct MCP transports. Portal forwarding and a host's decision to activate a skill are separate.

## Shared Fleet history

The compatibility reader is the [Fleet CLI and validator at v0.9.5](https://github.com/jakub/trawl/tree/04603b8b8b8684afb90a70727cdd653bbb738ee9/crates/fleet-auth), the revision pinned by the sibling consumer. Its Fleet migration directory and this change's have the same Git tree `39e787f2da20573276b45b242be08bd07908e974`.

Build `cargo build --locked -p fleet-admin` at that revision and at the candidate in separate checkouts. Set `old` and `new` to their respective executables. Use an empty disposable Fleet database for `DATABASE_URL`.

```bash
"$old" migrate
"$old" roles create --name reader --perm coastwatch:stories_read
"$old" roles create --name early --perm trawl:skill_write
# Run the pre-upgrade SELECT in the access guide here.
"$old" roles remove-perm early trawl:skill_write
"$new" migrate
"$new" migrate
"$old" roles list
```

The old CLI warned and stored the unknown permission. The [pre-upgrade query](../../src/content/docs/operate/access.md#grant-publishing-access-for-agent-skills) found `early` even without a key. After both migrations the old reader accepted the ledger and returned `early` without grants and `reader` with `coastwatch:stories_read`. The keystore contained one `trawl:skill_write` vocabulary row. The successful migration versions were `20260913000001` and `20261024000001`. In a separate disposable copy, changing the second checksum caused the old reader to reject the ledger.

The [Fleet tests](../../../crates/fleet-admin/tests/pg/migrate.rs) compare the existing schema history, grants, roles and keys, check fresh installation and explicit grant and revoke, and force a registration failure before retrying.

## Fresh trial images

The [trial setup tests](../../../crates/trawl-cli/src/trial/lifecycle.rs) exercise the migration step with a stub Docker driver. Run `cargo nextest run -p trawl-cli -E 'test(trial::)'`. The tests cover interruption before key creation, failed or malformed registration reads, a new CLI with an older image, and a resumed trial whose creator had no publishing permission.

I checked the lookup separately with real PostgreSQL 18. Build `fleet-admin` at [v0.9.7](https://github.com/jakub/trawl/tree/71fdb0849b8fee6309dd3c3a7d17b6ab1fd7dfdd) and at the candidate. On a separate empty Fleet database for each binary, run its `migrate` twice. Run this query with `psql --no-psqlrc --quiet --tuples-only --no-align` against each database.

```sql
SELECT EXISTS (SELECT FROM app_permissions WHERE app = 'trawl' AND permission = 'skill_write');
```

The tagged binary returned `f` and the candidate returned `t`. Creating the trial operator role with the corresponding [permission list](../../../crates/trawl-cli/src/trial/keys.rs) and reading back its grants yielded the original 11 and those same 11 plus `skill_write`, respectively. This checked the migration and grant selection. It did not start a full trial.

## Repeat the automated checks

Run from the repository root with `DATABASE_URL` set to a disposable PostgreSQL cluster that permits database creation.

```bash
cargo nextest run -p fleet-admin --test pg migrate::
cargo nextest run -p trawl-server --lib --test http_api --test pure_suite -E 'test(skills::) | test(route_shape_guard) | test(error::tests::)'
cargo nextest run -p trawl-cli --test mcp_pg skills::
cargo nextest run -p trawl-web --test mcp process_log::
env -u NO_COLOR cargo xtask e2e --grep 'Agent skills'
```

The [HTTPS cases](../../../crates/trawl-server/tests/http_api_suite/skills.rs) race two first publications and then an edit and a reset. Each pair returned one success and one `409 skill_conflict`. A lost reply followed by another change remained identifiable at revision 3. Replays left exactly four receipts for four revisions. A rejected receipt insert left no guidance row. The [renderer tests](../../../crates/trawl-server/src/skills.rs) check every bundle at the 16 KiB local limit and substitute updated instructions under the same name.

The [direct client](../../../crates/trawl-cli/tests/mcp_pg_suite/skills.rs) checks the old digest against changed bytes of the same length, obtains a new manifest and compares complete replies for a key without query access. The [browser suite](../../../crates/trawl-web-ui/e2e/tests/agent-skills.spec.ts) uses stub responses to exercise failures and keyboard interaction.

## Browser to both transports

This is a redacted trace of a disposable run at [9124a7d3e](https://github.com/jakub/trawl/tree/9124a7d3e4dffd6d477e321628e3503d0aa68fcf). It used debug daemons, the release SPA, Chromium, a loopback HTTP MCP listener and separate Fleet and Trawl databases. A local extension to the [experiment runner](../../../scripts/app-experiment/run.mjs) kept the seed 42 workload (1,000 events at 200/s in batches of 50) and added these steps. The stock runner checks ingestion, browser search, live tail and restart. It does not perform the publishing steps.

1. Add a human role with only `trawl:skill_write`. Sign in to a separate browser context. In **Settings → Agent skills**, select `trawl-compare`. Read the bundled definition. Enter the following single line with no trailing newline, preview it and publish.
   ```text
   Use yesterday’s matching window during nightly backups. nightly-485-check-π
   ```
2. Compare the preview element’s `textContent` with the response from `POST /api/v1/skill-publications/preview` and the bundled text plus `\n## Local guidance\n\n` and the input. Check that the commit receipt carries that preview ID and digest.
3. For each read in the table, start a new `trawl mcp --profile local` with an isolated config and the generated CA. Also call the HTTP listener with the same key. Use protocol `2026-07-28`, `server/discover`, then `skills/get` and `resources/read` for `skill://trawl-compare/SKILL.md`. Compare the entire decoded text and check each manifest’s size and SHA-256 against its UTF-8 bytes.
4. Restart both daemons on the same storage. Repeat with the experiment reader and the publisher. Reload the editor, check the saved input and preview a reset. Check the preview against the original bundled definition, reset and repeat the reader check.
5. Remove `trawl:skill_write` from the publisher role while signed in and try another preview. Check process output for the synthetic marker.

| Observation | File | UTF-8 bytes |
| --- | --- | ---: |
| Browser preview and publish, revision 1 | Combined | 2,045 |
| Reader, stdio and HTTP before restart | Combined | 2,045 |
| Reader, stdio and HTTP after restart | Combined | 2,045 |
| Publisher without query access, stdio and HTTP after restart | Bundled | 1,947 |
| Browser reset preview and commit, revision 2 | Bundled | 1,947 |
| Reader, stdio and HTTP after reset | Bundled | 1,947 |

The combined SHA-256 was `671dd5cb895653e0a1cda1209bf8f1b5d58167657ca19ef54b63880b3589991d`. The bundled SHA-256 was `16ca86efc7b8e7012b178abb7bc257b88608ac8e1c7dd8b376a78f8a37cd2177`.

After revocation the open publisher session received HTTP 403 on preview and the editor disappeared. The marker was absent from both daemons’ logs on each side of the restart and from the four stdio processes’ stderr. All 1,000 event IDs and values matched after ingestion, compaction and restart. The runner verified the served SPA, executable identities and browser session after restart, then reported successful cleanup of processes, container and secrets. No session credentials or raw browser traces are included here.

I [repeated the trace at f37a9e89a](https://github.com/jakub/trawl/issues/485#issuecomment-7708990570) after the session warning landed. Both transports returned the same bytes and digests as above. After reset, I typed an unsaved draft and cleared the cookies in the publisher’s browser context. Preview returned 401. Only the editor route appeared in the sign-in URL, and the draft was absent from browser storage and the editor after sign-in. Revoking the grant during a live session returned 403 on preview and left the draft visible for copying.
