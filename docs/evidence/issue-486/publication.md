# Publishing a custom skill

These checks use synthetic data. They cover direct stdio and HTTP MCP clients. They do not test portal forwarding or whether a host follows the instructions.

## Repeat the automated checks

From the repository root, point `DATABASE_URL` at a disposable PostgreSQL 18 cluster that allows creating databases. Use a separate cluster for concurrent test runs.

```bash
cargo nextest run -p trawl-server --lib --test http_api --test store_pg --test pure_suite -E 'test(skills::) | test(schema_pg::) | test(route_shape_guard)'
cargo nextest run -p trawl-client --lib -E 'test(skill_)'
cargo nextest run -p trawl-cli --test mcp_pg -E 'test(skills::)'
cargo nextest run -p trawl-web --test mcp -E 'test(process_log::)'
env -u NO_COLOR cargo xtask e2e --grep 'Agent skills'
```

The [API tests](../../../crates/trawl-server/tests/http_api_suite/skills.rs) use two publisher keys. Concurrent creates for one name returned one success and one conflict. So did an edit and retirement at the same revision. A create and a restore competing for the final slot yielded one success and one HTTP 400. After retirement freed a slot, the refused commit succeeded. A replay after a dropped restore reply left the original receipt and the next edit intact. A forced receipt failure rolled back the write.

The same suite parsed the frontmatter as two YAML strings even with the name `123`, quotes, Unicode line separators and embedded delimiters. The body retained literal markup and CRLF. Preview and commit rejected a file one byte over 32,768 bytes and accepted the exact limit. The [migration test](../../../crates/trawl-server/tests/store_pg_suite/schema_pg.rs) inserted guidance and a receipt at version `20261214000001`. After running migrations twice the joined row matched the original and the custom catalog was empty.

## The full catalog

The [shared direct client](../../../crates/trawl-cli/tests/mcp_pg_suite/skills/custom.rs) published 95 custom skills in reverse order with 1,024-character descriptions. Both transports returned this entire sequence in one `skills/list` response. The test compares the ordered names, reads all 100 files, verifies each size and digest and compares the custom files with their previews.

```text
trawl-environment  trawl-search  trawl-correlate  trawl-compare  trawl-investigate
123                bulk-001      bulk-002         bulk-003       bulk-004
bulk-005           bulk-006      bulk-007         bulk-008       bulk-009
bulk-010           bulk-011      bulk-012         bulk-013       bulk-014
bulk-015           bulk-016      bulk-017         bulk-018       bulk-019
bulk-020           bulk-021      bulk-022         bulk-023       bulk-024
bulk-025           bulk-026      bulk-027         bulk-028       bulk-029
bulk-030           bulk-031      bulk-032         bulk-033       bulk-034
bulk-035           bulk-036      bulk-037         bulk-038       bulk-039
bulk-040           bulk-041      bulk-042         bulk-043       bulk-044
bulk-045           bulk-046      bulk-047         bulk-048       bulk-049
bulk-050           bulk-051      bulk-052         bulk-053       bulk-054
bulk-055           bulk-056      bulk-057         bulk-058       bulk-059
bulk-060           bulk-061      bulk-062         bulk-063       bulk-064
bulk-065           bulk-066      bulk-067         bulk-068       bulk-069
bulk-070           bulk-071      bulk-072         bulk-073       bulk-074
bulk-075           bulk-076      bulk-077         bulk-078       bulk-079
bulk-080           bulk-081      bulk-082         bulk-083       bulk-084
bulk-085           bulk-086      bulk-087         bulk-088       bulk-089
bulk-090           bulk-091      bulk-092         bulk-093       bulk-094
```

Creating `overflow-skill` failed. Retiring `bulk-001` made room for it. Restoring `bulk-001` then failed until `overflow-skill` was retired. The successful restore returned both clients to the exact original list. The [browser tests](../../../crates/trawl-web-ui/e2e/tests/agent-skills-custom.spec.ts) use stub responses to check that the refusal is visible and the draft survives.

## Browser to both transports

This disposable run used [c6323f064](https://github.com/jakub/trawl/tree/c6323f0641aab8c2c5b36f7a58dc488f0f6abbf0), debug daemons, the release SPA, Chromium and separate Fleet and application databases. A local extension to the [experiment runner](../../../scripts/app-experiment/run.mjs) added a loopback HTTP MCP listener and the steps below. The stock runner exercises ingest, browser search, live tail, compaction and restart. It does not perform these publishing steps.

1. Run the seed 42 workload with 1,000 events at 200/s in batches of 50. Grant one human key only `trawl:skill_write`. Sign in with that key in separate 1440×900 and 390×844 browser contexts. Open **Settings → Agent skills**.
2. In the desktop session, preview `investigate-failed-backups` with the description “Use when the nightly backup job reports a failure.” Enter this Markdown with no trailing newline.
   ```text
   # Check the backup job

   Compare the last success with the failed run. nightly-486-π
   ```
3. Before creating the skill, reload the phone session and check for the name and draft marker. Query both transports. Then create the skill. At each revision compare the visible preview's `textContent` to the complete preview response and match the preview ID, operation and digest to the receipt.
4. For the edit, replace the description with “Use when a nightly backup or snapshot fails.” Append a blank line and `Check the storage host for errors.` to the instructions. Next retire the skill, then restore it. For each change, reload the phone view and query both transports. Stop and restart trawld and trawl-web on the same storage. Repeat both reads and reload the desktop editor.
5. For each observation, start a fresh `trawl mcp --profile local` with an isolated config and the installation CA. Send the same requests to the HTTP listener with the same key. Use protocol `2026-07-28`, `server/discover`, `skills/list`, `skills/get` and `resources/read`. Check `skill://investigate-failed-backups/SKILL.md` against the list, description, SHA-256, byte length and entire preview. Compare failures to a nonexistent URI on both direct routes.
6. Preview another edit. Remove `trawl:skill_write` from the role while the page is open, then try to publish it.

### Observed results

Each before/after row covers both transports and a restart of both daemons.

| Reader observation | Catalog entries | Lookup and direct read |
| --- | ---: | --- |
| Private preview, before create | 5 | Same error as missing (`-32602`) |
| Revision 1, created, before and after restart | 6 | Original file, 194 bytes |
| Revision 2, edited, before and after restart | 6 | Edited file, 224 bytes |
| Revision 3, retired, before and after restart | 5 | Same error as missing (`-32602`) |
| Revision 4, restored, before and after restart | 6 | Edited file, 224 bytes |
| After refused edit | 6 | Edited file, 224 bytes |

The original SHA-256 was `e44585c569e98868659e1908bdf1deb9293f395921048d4dd4385b8b183a6a9b`. The edited and restored SHA-256 was `590d3f31716eb84314354173a49c48c4e391228aa29f7ccee41feaf3df3d5b5f`.

The second browser saw no draft. After creation the publisher without `query` saw five entries and the same errors as for an unknown URI. After revocation the open page received HTTP 403 on commit and retained the unsaved text for copying. The draft marker was absent from the daemon logs and stdio stderr. All 1,000 event IDs and values matched after each restart. The runner verified the served SPA and process identities, then confirmed cleanup of processes, the database container and secrets.
