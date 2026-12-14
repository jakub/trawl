# Direct skill verification

From the repository root, point `DATABASE_URL` at a disposable PostgreSQL cluster where the test role can create databases. Run the [shared conformance tests](../../../crates/trawl-cli/tests/mcp_pg_suite/skills.rs).

```sh
cargo nextest run -p trawl-cli --test mcp_pg --no-capture skills::
```

The following lines come from that run. The client prints the transport, method, catalog request paths, public file metadata and verification results. Each transport includes one complete JSON-RPC reply for `skills/get` with the numeric request ID. The transcript omits keys, file contents, capture and board IDs and event text.

The verifier used a key with only the ingest grant. It checked discovery and compared every listed entry with `skills/get` and the authenticated catalog. For each resource it compared the URI, media type, exact text, frontmatter, UTF-8 length and SHA-256. It also checked private scope and zero freshness for list, get and read. Each negative check flipped a bit in the last byte without changing the length.

## Stdio

```text
stdio server/discover 2026-07-28 io.modelcontextprotocol/skills {}
stdio skills/list ["/api/v1/skills"] 5 entries, private ttlMs=0
skills/get + resources/read skill://trawl-environment/SKILL.md 1399 sha256:fe1a45a5b5851c4e1bff697de0bc200883f2fbe1c1826e53f03346761f5eae8c verified, changed byte rejected
skills/get + resources/read skill://trawl-search/SKILL.md 2040 sha256:704b8d4a266ff9b667ecb10d1e9834a1c90b523482a48041489bb3bab5df9f09 verified, changed byte rejected
skills/get {"id":7,"jsonrpc":"2.0","result":{"cacheScope":"private","resultType":"complete","skill":{"frontmatter":{"description":"Trace a known literal such as a request ID across services and inspect events around a matching row on its host.","name":"trawl-correlate"},"resources":[{"digest":"sha256:e4595fc1070c5b5d8faabf7b4268ae0e7734304593bd7dd07048083869c07f7f","size":1882,"uri":"skill://trawl-correlate/SKILL.md"}],"uri":"skill://trawl-correlate/SKILL.md"},"ttlMs":0}}
skills/get + resources/read skill://trawl-correlate/SKILL.md 1882 sha256:e4595fc1070c5b5d8faabf7b4268ae0e7734304593bd7dd07048083869c07f7f verified, changed byte rejected
skills/get + resources/read skill://trawl-compare/SKILL.md 1947 sha256:16ca86efc7b8e7012b178abb7bc257b88608ac8e1c7dd8b376a78f8a37cd2177 verified, changed byte rejected
skills/get + resources/read skill://trawl-investigate/SKILL.md 2766 sha256:5d29a633c4a5236001684091b81d83ef77e1e08d38304d1667f6e9f928f854c2 verified, changed byte rejected
```

## Stateless HTTP

```text
HTTP server/discover 2026-07-28 io.modelcontextprotocol/skills {}
HTTP skills/list ["/api/v1/whoami", "/api/v1/skills"] 5 entries, private ttlMs=0
skills/get + resources/read skill://trawl-environment/SKILL.md 1399 sha256:fe1a45a5b5851c4e1bff697de0bc200883f2fbe1c1826e53f03346761f5eae8c verified, changed byte rejected
skills/get + resources/read skill://trawl-search/SKILL.md 2040 sha256:704b8d4a266ff9b667ecb10d1e9834a1c90b523482a48041489bb3bab5df9f09 verified, changed byte rejected
skills/get {"id":7,"jsonrpc":"2.0","result":{"cacheScope":"private","resultType":"complete","skill":{"frontmatter":{"description":"Trace a known literal such as a request ID across services and inspect events around a matching row on its host.","name":"trawl-correlate"},"resources":[{"digest":"sha256:e4595fc1070c5b5d8faabf7b4268ae0e7734304593bd7dd07048083869c07f7f","size":1882,"uri":"skill://trawl-correlate/SKILL.md"}],"uri":"skill://trawl-correlate/SKILL.md"},"ttlMs":0}}
skills/get + resources/read skill://trawl-correlate/SKILL.md 1882 sha256:e4595fc1070c5b5d8faabf7b4268ae0e7734304593bd7dd07048083869c07f7f verified, changed byte rejected
skills/get + resources/read skill://trawl-compare/SKILL.md 1947 sha256:16ca86efc7b8e7012b178abb7bc257b88608ac8e1c7dd8b376a78f8a37cd2177 verified, changed byte rejected
skills/get + resources/read skill://trawl-investigate/SKILL.md 2766 sha256:5d29a633c4a5236001684091b81d83ef77e1e08d38304d1667f6e9f928f854c2 verified, changed byte rejected
```

## Guide examples

The example test reads the JSON calls in each served guide. It binds the generated capture IDs from the preceding responses and runs the calls against fixture events and a board shared by two keys. The January 2 sample has no January 1 history. During the board example another key appends a note after the initial read. The search starts at sequence 2 and finishes at 3. The activity cursor advances only through the note at 1.

```text
trawl-environment orient found api
trawl-search fields, validation, execution and second page of five rows
trawl-correlate sightings found 14 matches, context read row 0
trawl-compare one ranked group, baseline retention_reach warning
trawl-investigate read, concurrent note, attached search seen_seq 0 -> 1, finding with kept row at seq 4
```

The same command checks unauthenticated API calls, exact names, URI rejection and loss of the last recognized grant in both protocol eras. All four tests passed. Host activation and Cloudflare portal forwarding were untested.
