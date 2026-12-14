# trawld publishes agent skills for the installation

Status — accepted 2026-12-13. Amends [ADR-0006](0006-roles-as-data-rbac.md) and extends [ADR-0058](0058-the-mcp-server-is-a-thin-client-that-answers-in-text-first.md) and [ADR-0072](0072-the-mcp-server-also-answers-stateless-http-from-trawl-web-with-the-callers-key.md).

An agent can learn how `compare` works from its tool description. Only the operator knows that nightly backups make the previous hour a poor baseline. A skill publisher can add that guidance once for every agent querying the installation. A fresh client can also discover a whole local procedure, such as investigating a failed backup.

## What a client receives

**The installation owns the published file.** trawld ships five Markdown skills and serves them through its authenticated API. Both `trawl mcp` and the stateless HTTP listener use that API with the caller's key. A CLI on another release sees what the publisher previewed on the server. Building the file in each client would let two clients produce different instructions and digests for the same publication.

| Bundled skill | When to use it |
| --- | --- |
| `trawl-environment` | Orient to the installation, check permissions, inventory and data coverage. |
| `trawl-search` | Discover fields, validate a query, search a bounded window and inspect a capture. |
| `trawl-correlate` | Follow a literal across services and check the surrounding events. |
| `trawl-compare` | Choose a baseline and interpret rate changes, missing groups and coverage warnings. |
| `trawl-investigate` | Read a board, attach work, preserve evidence and record findings with the current cursor. |

**A bundled skill has two authors.** trawl owns the name, description and instructions. The publisher may append a clearly labeled section of local guidance. Store only that addition in the application database. An upgrade supplies new bundled text, and resetting guidance removes the addition. Copying the whole file into the database on first edit would freeze the old example indefinitely.

**A custom skill belongs to its publisher's installation.** A publisher supplies a name, description and Markdown body. Names are unique and immutable. Reserve `trawl-` for bundled skills so a later release cannot take over a local name. Retirement removes a custom skill from discovery and direct reads. It keeps the name and content for a publisher to restore under the same identity. A retired name cannot be reassigned.

## Authority and publication

| Caller | Access |
| --- | --- |
| Any key with a recognized trawl grant | The five shipped definitions. |
| `query` | Bundled skills with local guidance and all published custom skills, including their descriptions. |
| `skill_write` | The Agent skills page and publishing API, including preview, reset, retirement and restore. A publisher can inspect the content being managed without log access. |

The grants are independent. `skill_write` alone sees the shipped definitions over MCP. `server_manage` alone gives no publishing rights. A human or service key can publish with an explicit `skill_write` grant. The agent and portal role in ADR-0072 already has `query` and keeps its five permissions. MCP exposes no publishing operation.

A publisher can influence an agent with access to other systems. Only give `skill_write` to a principal trusted to do that. Show the audience before publication. Every log reader can obtain local instructions and may send them to a model provider. Keep secrets out of them. The server's trust instructions and notices stay fixed. Event text, field names, service and host labels, and investigation entries remain data. No log or board text is interpolated into a skill. Skills contain one `SKILL.md` each, with no executable attachments, templates to evaluate or publisher-provided frontmatter. Clients decide whether to load and follow a skill.

**Preview then publish.** Edits stay in the page until preview. Preview renders the proposed file without saving a draft. Publishing requires an explicit action against that preview, including for a service key. Bind it to the target, operation, previous revision and proposed content, including the shipped definition. Recheck them at commit. An intervening edit or release that changes the preview requires a new preview. The page preserves the unsaved text. Reset, retirement and restore show their effect before committing.

**Storage and recovery.** trawld stores local guidance, custom skill names, descriptions and Markdown bodies, retirement state, revisions and audit entries in the installation's application PostgreSQL database (`[storage] database_url`). The shipped definitions stay in the trawld binary. The Fleet keystore holds no skill text. Back up and restore skill content with the application database.

Commit the change and its audit entry together. Identify the actor from the verified key. Record the skill, operation, time, revision and content digests so a publisher can distinguish an acknowledged change from a lost reply. Keep bodies out of process logs and audit metadata. On an uncertain outcome read back before retrying. Competing creates, edits and lifecycle changes must never overwrite a winner or append a second audit entry for a stale request.

**Permission registration is data.** After successful schema migration, `fleet-admin migrate` registers `trawl:skill_write` idempotently in the existing advisory `app_permissions` table. A failed registration fails that command and can be retried. It grants nothing. Operators assign the permission explicitly. A role already holding that string becomes effective on upgrade because Fleet accepts unknown strings with a warning. Check existing grants before upgrading.

ADR-0059 registered its vocabulary with a numbered Fleet migration. Here that would make older consumers refuse the shared keystore on their next start. Both trawl and Coastwatch check the entire Fleet migration history. Keep the ledger and read-only startup checks intact. The new skill data lives in trawl's application database, which has its own forward migrations and restore procedure.

## Delivery and refresh

Use the [MCP Skills extension](https://skills.extensions.modelcontextprotocol.io/specification/beta/skills) over the existing resources capability. Return complete single-file manifests from `skills/list` and `skills/get`. Serve the exact UTF-8 bytes at `skill://<name>/SKILL.md` through `resources/read`. Generate [Agent Skills frontmatter](https://agentskills.io/specification) from structured fields. The size, SHA-256 digest and frontmatter must agree with the published bytes. Compute them from the caller's view. A caller without `query` must learn nothing about local content from metadata, a guessed URI or another key's cache.

Use private cache scope and zero freshness for skill replies. One response describes one snapshot. A concurrent change can invalidate a previous manifest. A verifying client rejects the mismatched file and can fetch a fresh manifest. Recheck access on each request. A backend error is a failed read. Silently returning only shipped text could make an agent miss a local procedure. Retirement or revocation cannot recall bytes a client already received.

Keep the existing tools, DSL discovery and trust notices usable independently. Direct clients over stdio and HTTP are the delivery contract. A host that only reads resources has not activated a skill. Do not inject instructions through `orient` or a fallback tool. [Cloudflare documents tool and prompt synchronization](https://developers.cloudflare.com/cloudflare-one/access-controls/ai-controls/mcp-portals/). Skill forwarding through a portal remains unverified and does not gate the editor.
