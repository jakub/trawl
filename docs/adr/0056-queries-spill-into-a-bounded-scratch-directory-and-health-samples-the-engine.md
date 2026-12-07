# Queries spill into a bounded scratch directory, and health samples the engine

status: accepted (2026-10-17), prep record for the homelab eviction of 2026-10-17; amended (2026-10-17): sizing for an 8 GiB process ceiling, and the binder-column fallback reads the error subtype, see the Amendments; amended (2026-10-22) by ADR-0057: captures do not use query scratch; amended (2026-10-23): capture staging is a fourth scratch entry; amended (2026-10-25) by ADR-0057: the apartness proof sees bind aliases between mounts; amended (2026-11-04) by ADR-0063: the memory ledger's regex row is 1.25 GiB and holds DuckDB's RE2; amended (2026-11-06): the chart refuses to run without its data volume, and the WAL and the data root sit on that volume; amended (2026-11-23): rulings moved from code comments, see the Amendment; amended (2026-12-06): trawld's own heap uses jemalloc and RE2 stays on the C library allocator, see the Amendment

On 2026-10-17 one search from the web UI took the homelab's only trawld pod out of service twice in one minute. The chart gave trawld a 512Mi `/tmp` emptyDir, and the query engine spilled into it. DuckDB sizes its spill cap from `statvfs` on the temp directory, and inside a disk-backed emptyDir `statvfs` reports the node's disk, not the `sizeLimit`. Nothing in trawld set `max_temp_directory_size`, `memory_limit` or `threads` on the query database. The kubelet evicted the pod for exceeding the emptyDir limit 30 seconds after the query timed out.

The readiness probe had failed first. The `duckdb` health check pinged through the executor pool, on the same permits as user queries, with a 250 ms budget. The node had 4 CPUs, so the pool had 4 permits. At the probe, those permits were held by a timed-out query that DuckDB had not yet stopped and by concurrent searches. Live-tail streams take an SSE slot, not an executor permit. The ping expired, health answered 503, and the Service lost its only endpoint. A busy pool made a working engine look dead.

The same spill has no bound on the other channels. Debian spills into the unit's `PrivateTmp`, and the container image and `trawl trial` spill into the container's writable layer. The hot-buffer query snapshots and the Parquet export staging file also write into `TMPDIR`, outside the private spill directory.

## Decision

**Queries spill into the query scratch directory.** `[server] query_scratch_dir` names it. The default is the sibling of the data root, `<[data] path>.query-scratch`, which puts it on the data volume on every channel: the Helm PVC, `/var/lib/trawl` on Debian, and the trawld volume in the trial. The directory holds three things: each query database's private spill directory (the random-named 0700 directory of ADR-0052), the hot-buffer query snapshots, and the Parquet export staging files. trawld writes nothing large to `TMPDIR` after this decision. The boot checks prove the configured location at startup: trawld opens the final component without following a symlink, compares the directory with the storage roots by device and inode, and takes the lock. The directories above the scratch directory are operator-trusted storage, as ADR-0052 rules for the roots, so trawld does not defend against that part of the namespace being renamed or retargeted while it runs.

The scratch directory is not the data root, the WAL directory or a repin staging root, and it is not inside or above any of them. A `spill` directory under the data root was rejected because `spill` is a legal environment name. trawld makes the directory 0700 and opens its final component no-follow, as ADR-0052 rules for the roots. It then takes an exclusive kernel lock on it for the life of the process. A second trawld that finds the lock held refuses to start. Under the lock, boot removes the entries an earlier trawld left behind, such as after a SIGKILL or an eviction. It removes only the names trawld makes, never follows a link and never crosses a mount. Any other entry refuses the start. The Postgres sole-writer lock does not authorize this cleanup: it guards one app-state database, not a directory, and a lost lock can go unseen for seconds. A query-only node whose data root is read-only sets `query_scratch_dir` to a writable directory.

**The query database has explicit budgets.** trawld applies three database-global settings once, before it clones the pool's connections, and reads each one back from a clone at startup:

| key | DuckDB setting | default |
|---|---|---|
| `[server] query_spill_max_bytes` | `max_temp_directory_size` | `512M` |
| `[server] query_memory_limit` | `memory_limit` | `256M` |
| `[server] query_threads` | `threads` | `2` |

*Amended 2026-10-17: the defaults are now 4 GiB, 2 GiB and 4. See the amendment.*

Every query, export and field sample that runs on the query database shares these budgets. DuckDB enforces the spill cap on the bytes it accounts. On disk it can hold a little more: when a temp file shrinks, DuckDB keeps one block of that file's size class past its count, so the directory can exceed the cap by one block per live temp file. A size class keeps one file until it passes 4000 blocks and then adds files of 4000 × 2^n blocks (DuckDB 1.5.5, `TemporaryFileHandle` and `TemporaryFileMap`). While every class stays within one file, that is one block per class, 1,179,648 bytes in total. At the 4 GiB default a class can hold several files (the first file of the 256 KiB class holds about 1000 MiB), and each can overshoot by one block, so the total has no fixed figure. Startup refuses a zero, an overflow or a setting DuckDB rejects. It does not compare `query_spill_max_bytes` with the free or total space of the filesystem: a maximum is not a reservation, and free space changes after the check.

`[ingest] compaction_memory_limit` drops from `2GB` to `256MB`. Compaction, conform and repin each open their own database with that limit, and they can run at the same time. The chart's trawld container moves to a 4Gi memory limit with a 1Gi request. The 2Gi limit could not hold the documented ceilings: 1 GiB of request bodies and 512 MiB of argon2 before any DuckDB database. DuckDB limits bound DuckDB-managed memory only, not the process RSS, so the change carries a committed mixed run of ingest, queries, compaction and repin at these defaults. *Amended 2026-10-17: the limit is now `1GiB`, at most two of these databases run at once, and the container limit is 8Gi. See the amendment.*

Snapshots need no budget of their own. Every query that takes a snapshot holds an executor permit, and the cache keeps one file per generation, so at most `max_concurrent_queries + 1` snapshot files exist, each no larger than the serialized hot buffer. Export staging files are bounded in count by the permits, not in size.

**A query over budget gets 503 `query_resource_exhausted`.** Every connection of the query database turns on DuckDB's `errors_as_json`, and trawld classifies a DuckDB error by its top-level `exception_type`. `Out of Memory` covers both the spill cap and the memory limit, because DuckDB reports both with that type. trawld answers 503 with code `query_resource_exhausted`, no `Retry-After`, and the message `query could not complete with the available query resources; narrow the time range or simplify the query`. The class is `service_unavailable` and the cause is `duckdb_resource_exhausted`. It is not 500, because nothing is broken, and it is not 4xx, because the budgets are shared and the same query can finish on an idle server. The response names no path, size or DuckDB text. The existing no-files and binder-column matchers move to the structured type in the same change. A diagnostic that does not parse, or names another type, stays the generic 500 `execution_error`, and every other response keeps its status, code and message. The rule covers bind, execute, row fetch and export. A 504 already sent for a timeout is never replaced. *Amended 2026-10-17: the binder-column fallback reads the `COLUMN_NOT_FOUND` subtype, not the message. See the amendment.*

**Health reads an engine sample instead of taking a permit.** trawld clones one diagnostic connection from the query database. It sits outside the executor pool: it takes no permit and never appears in the query listing. A dedicated thread, not tokio's blocking pool, runs `SELECT 1` on it every 10 seconds with a 250 ms budget. When the budget runs out, trawld interrupts the probe, and it starts no new probe until that one returns. `/api/v1/health` reads the latest sample and never waits for one. The `duckdb` check reads:

- `ok`: the latest sample succeeded within its budget;
- `slow`: the latest sample ran past its budget or failed with `Out of Memory`, and a sample succeeded in the last 60 seconds. The diagnostic connection shares the query database's budgets, so queries that fill them can starve the sample too, and a starved sample is not a success;
- `error`: the latest sample returned any other DuckDB error, no sample has succeeded in the last 60 seconds, or none has succeeded since boot.

`slow` makes the status `degraded` at HTTP 200. `error` makes it `unavailable` at 503, as before. A wedged engine therefore still fails readiness and, after the liveness threshold, gets restarted, and acknowledged ingest survives that in the WAL (ADR-0041). Pool saturation, retained permits and live streams never change the status. Exhausted budgets change it only through the sample, which shares the query memory and spill budgets. A sample that fails with a resource error after a recent success reads `slow`, and health answers `degraded` at 200. After 60 seconds with no success it reads `error`, and health answers 503. The test `engine_sample_reads_error_after_sixty_seconds_of_exhausted_budgets` pins that transition. The human ruled this on 2026-10-17: a long queue never closes the shop, but a broken till does. `/metrics` reports the permits in use, the pool size and the sample's age, so saturation stays visible. The startup, readiness and liveness probes keep calling `/api/v1/health`, and the probe and control allowances of ADR-0054 do not change.

**Retention reads real free space.** Scratch uses ordinary headroom on the data filesystem, as compaction spill does, and pressure deletion keeps comparing actual available bytes with the floor. A large query can therefore start pressure deletion early. The human ruled this on 2026-10-17: counting scratch as free would let real free space sink below the floor and leave the WAL less room.

## Considered options

- **Raise or expose the emptyDir `sizeLimit`.** It postpones the eviction, and DuckDB still cannot see the limit. Rejected.
- **A memory-backed emptyDir.** Spilled pages count against the container's memory, so it trades eviction for an OOM kill. Rejected.
- **Spill under `<data>/spill`.** `spill` is a legal environment name, so repin would walk and swap it as an environment. Rejected for the sibling directory.
- **Count scratch bytes as free for pressure deletion.** Rejected by the human: durable data loses a day early, but the WAL never loses its room.
- **Health never answers 503 after startup.** A wedged engine would stay routed until a person noticed. Rejected by the human.
- **Any failed or stale sample answers 503.** A host starved of CPU fails the 250 ms budget while the engine works, which brings back a restart under load. Rejected by the human in favour of `slow`.
- **A ping on demand with a reserved connection.** Every unauthenticated health request could start DuckDB work, and a wedged ping still holds a blocking thread. Rejected for the sampled thread.
- **A separate small DuckDB database for the probe.** It proves that some database runs, not the one queries use. Rejected.
- **Classify DuckDB errors by message text.** DuckDB does not promise its text across versions. Rejected for `exception_type`.
- **A byte ledger for snapshots.** The permits already bound the files, and a ledger adds a new refusal under normal load. Rejected.

## Consequences

- The timeout tail stays unbounded. DuckDB's interrupt is cooperative, and only a separate worker process could stop it at a deadline. The budgets bound what the tail can consume: spill, memory and the probe.
- Export staging files have no byte cap. A large export can still fill the scratch directory's filesystem. `max_export_rows` limits it indirectly.
- Compaction and conform still spill into the data root without a private directory. This decision does not change that.
- Live-tail streams take an SSE slot and no executor permit, so this decision leaves their capacity alone.
- The 512Mi `/tmp` emptyDir stays, for the read-only root filesystem, and holds no query data.

## Amendment: sizing for an 8 GiB process ceiling, 2026-10-17

The budgets above were sized to fit a 4Gi container. They are now sized for an 8 GiB process ceiling, which the chart and the Debian unit both enforce, and every byte value is written in GiB.

| key | default |
|---|---|
| `[server] query_spill_max_bytes` | 4 GiB |
| `[server] query_memory_limit` | 2 GiB |
| `[server] query_threads` | 4 |
| `[server] max_concurrent_queries` | the CPU count, at most 8; 4 when the count cannot be read |
| `[ingest] compaction_memory_limit` | `"1GiB"` |
| `[retention] min_free_disk_bytes` | 6 GiB |

trawl's byte sizes are 1024-based. `compaction_memory_limit` is a raw DuckDB string, and DuckDB reads `GB` as 10^9, so its default is spelled `1GiB`. The permit default stops at 8 because the chart sets no CPU limit: on a 64-core node every one of 64 permits would share the same 2 GiB. The shared CPU-count helper is not capped; only the permit default is.

**Memory arithmetic.** At the defaults the components that can peak together are:

| component | ceiling |
|---|---|
| query database, `query_memory_limit` | 2 GiB |
| maintenance databases at `compaction_memory_limit`, at most two at once | 2 × 1 GiB |
| in-flight ingest bodies, 32 requests × (sent + decoded) × 16 MiB | 1 GiB |
| argon2, 4 checks × 128 MiB | 512 MiB |
| regex reservation, both lanes: live-lane pattern charges and batch RE2 allowances (added 2026-11-04) | 1.25 GiB |
| DuckDB RE2, measured: 6.88 MiB a match site, 13.38 MiB an extract site and 9 KiB a call to a regex the emitter writes itself, a thread; what the allocator keeps after it (added 2026-11-04) | inside the regex reservation |
| hot buffer, self-telemetry buffer and RSS DuckDB does not account | the rest |

At most two maintenance databases are open at once: the ingest pipeline's compaction and rollup pass, and a repin. The conformance pass runs at boot, before either starts. The sum is about 6.1 to 6.6 GiB of the 8 GiB ceiling. (Amended 2026-11-04: with the regex reservation, the rows sum to 6.75 GiB and the whole to about 7.35 to 7.85 GiB. See the amendment of that date.) That is a sizing, not a measured bound. The chart's trawld container gets an 8Gi limit and keeps its 1Gi request. The trawl-web sidecar gets a 512Mi limit: 128 MiB for the request bodies it buffers, under the budget [ADR-0054](0054-trawld-counts-requests-in-progress-against-one-server-wide-limit.md)'s amendment of 2026-10-17 records, and the rest headroom. On Debian, `trawld.service` sets `MemoryMax=8G` and `trawl-web.service` sets `MemoryMax=512M`. `MemoryMax` is a ceiling, not a reservation.

**Disk arithmetic.** The 6 GiB pressure floor covers the 4 GiB spill budget, `max_concurrent_queries + 1` hot-buffer snapshots (9 × 100 MiB at 8 permits), and export staging. This is documented, not validated. The decision above already rules that startup does not compare the spill budget with free space, and the same holds for the floor: a floor below the spill budget, including `0`, still starts. The two keys are independent, and the docs tell the operator to raise them together.

**Maintenance out of memory.** Compaction, rollup, conform and repin turn on `errors_as_json` and classify a statement failure by the same `exception_type` the query database uses. An `Out of Memory` there is a resource failure, not bad input. trawld does not quarantine or isolate the WAL file, does not mark a day unreadable, and does not skip a file as foreign. It keeps the inputs, logs `maintenance_resource_exhausted`, and counts the statement in `trawl_maintenance_resource_exhausted_total`. What happens next depends on the path. Compaction and rollup run in the compaction task, which keeps the inputs and retries them on its next pass. A repin statement that runs out of memory with no fallback, such as the rewrite, aborts the repin: the job ends `failed`, abandons the shadow generation and is not retried, so the operator submits a new job. The boot conformance pass leaves the file incomplete, does not publish its completion, and retries on the next boot. Optional sampling is the exception, because it falls back and the pass completes: an `Out of Memory` there is logged and counted the same way. Misfit sample capture in compaction and conform records the conflict without samples and completes the pass with no retry. The repin scan's sampled measurement reruns as a plain count with no samples, and the repin continues. Before this change, an `Out of Memory` while compaction read a sound WAL file went to isolation, the probe ran out too, and the file was quarantined as data loss.

**Termination grace.** The chart derives `terminationGracePeriodSeconds` as `shutdown_drain_secs + 30`. After the drain, trawld gives the runtime 10 seconds to shut down and the telemetry flush 5 seconds; 30 seconds covers both with margin. It is not a proven exit bound. DuckDB's interrupt is cooperative, so a statement in flight can outlast it, and the kubelet then sends SIGKILL. Acknowledged ingest survives that in the WAL (ADR-0041). The startup probe allows five minutes (`periodSeconds: 5`, `failureThreshold: 60`, `timeoutSeconds: 5`) for boot recovery, hydration and the conformance pass.

**Descriptor limit.** Each query, maintenance pass and ingest connection holds descriptors, and DuckDB opens one per Parquet file it scans. At startup trawld raises its soft `RLIMIT_NOFILE` to the hard limit and logs both values once. It does not follow an unlimited hard limit, because Linux refuses a descriptor limit above `fs.nr_open`. If the raise fails, trawld warns and runs on the inherited limits. `trawld.service` sets `LimitNOFILE=65536`, which sets both limits.

## Amendment: the binder-column fallback reads the error subtype, 2026-10-17

The binder-column fallback first moved to the structured type and kept its text test. It took a `Binder` diagnostic whose `exception_message` said "column" or "not found". DuckDB's text form ends with the statement line, cut to about 60 columns on each side of the error, and the diagnostic carries only the error's offset. So trawld rebuilt that line, by grapheme clusters and render widths, to keep the old answers. Those answers were an accident. A type failure such as `sum` over a text field was the unknown-field 400 when the word "column" fell inside the cut, and a 500 when it did not. Review found Hangul names where the rebuilt line and DuckDB's own line disagreed.

**The fallback reads structured fields only.** A failure is a missing column when its diagnostic has the `Binder` type, the `COLUMN_NOT_FOUND` error subtype and a string `name`. DuckDB 1.5.5 sets that subtype only in `BinderException::ColumnNotFound`, which always adds `name`. The 400 names the field from `name`. trawld reads no message text for this, and no longer rebuilds the statement line, so a logged database error has DuckDB's message without the line and the caret. Every caller reads the same test: the cold lanes' unknown-field 400, the hot lanes' hot-only retry and the `_raw`-free retry. Another type, another subtype, no subtype, a diagnostic that does not parse and a driver-side error are never the fallback.

**A type failure is a 500 whatever the field is called.** This changes answers on purpose. Before, `sum(mycolumn)` over a text field was the unknown-field 400 on a query-only node. With a hot buffer that held the field as a number, the hot-only retry answered from the hot buffer alone and left the cold rows out without saying so. DuckDB gives the failure the `NO_MATCHING_FUNCTION` subtype, so it is now the 500 `execution_error`, as the same failure over any other field already was.

**`drop` of a field that no event carries is a no-op.** Some binder failures over a missing name have no subtype in DuckDB 1.5.5: a name in an `EXCLUDE` or `REPLACE` list, a struct key, and a table. The DSL reaches one of them only through `drop`, which emitted `* EXCLUDE`. The DuckDB lanes answered `drop nope` with a 400 over cold data alone and an empty 200 when hot data was present. The live tail ignores the field and passes every event ([ADR-0001](0001-streaming-eval-duckdb-parity.md)). `drop` now emits the `COLUMNS` lambda that `let` and `rename` use, which folds ASCII case as `* EXCLUDE` did and ignores an absent name, so every lane answers every row with every column. A misspelled `drop` field is not reported.

Considered and rejected:

- **Keep `* EXCLUDE` and reference each dropped name, so a missing one raises `COLUMN_NOT_FOUND`.** It keeps the 400, but it adds SQL that exists only for its side effect, and the empty 200 on the hot lanes would still disagree with the live tail.
- **Accept the 500 for `drop` of an absent field.** The live tail answers the same query with every event.
- **Match the subtype-less binder messages as text.** DuckDB does not promise its text across versions, which is why the decision above rejected text classification.

## Amendment: captures do not use query scratch, 2026-10-22

A captured result ([ADR-0057](0057-a-capture-is-an-immutable-expiring-result-that-later-reads-page.md)) must survive a restart until its deadline and may be promoted to kept evidence without a copy, so it is not written into query scratch, which boot empties. Captures live in the results root of ADR-0052's amendment of the same date. The spill a capture's execution produces still lands in query scratch under the shared budgets, and the hot snapshot it reads is still a scratch file.

## Amendment: capture staging is a fourth scratch entry, 2026-10-23

The directory now holds four kinds of entry, not three. The fourth is the file in which a capture stages its rows before DuckDB copies them to Parquet, named `trawl-stage-<6 letters or digits>.ndjson` and made 0600, like a snapshot. It lives for the write of one capture. Boot removes one that an earlier trawld left behind, under the same rules as the other three. The capture's Parquet file is still written in the results root, never here, as the amendment of 2026-10-22 rules. A capture's spill and its hot snapshot stay in scratch under the shared budgets.

## Amendment: the apartness proof sees bind aliases between mounts, 2026-10-25

The scratch directory's proof that it is apart from the data root, the WAL directory and the repin staging roots now also compares directories that sit in different mounts by their paths within the filesystem. ADR-0057's amendment of 2026-10-25 records the rule, its refusals and its limits.

## Amendment: the memory ledger gains a regex row, 2026-11-02

[ADR-0063](0063-a-querys-regex-work-is-bounded-before-it-runs.md) gives regex state a server-wide reservation, charged before matching starts and released when the physical work ends. Its calibrated size (candidate 256 MiB) becomes a row in the memory arithmetic above, added by the pull request that introduces it. The same pull request records DuckDB RE2's measured envelope beside the query database row. RE2 may allocate outside `query_memory_limit`, so that line is a measured residual, not a limit. (Amended 2026-11-04: the row is 1.25 GiB, and RE2 is held inside it. See the next amendment.)

## Amendment: the regex row is 1.25 GiB and holds DuckDB's RE2, 2026-11-04

[ADR-0063](0063-a-querys-regex-work-is-bounded-before-it-runs.md)'s amendment of this date sets the server-wide regex reservation at 1.25 GiB, a fixed constant with no config key (`REGEX_RESERVATION_BYTES`). By human ruling it covers both lanes: the charges of the live lane's prepared patterns and the RE2 allowances of batch queries. One query may hold at most 512 MiB of it. The memory arithmetic above gains it as a row.

**RE2 is inside the row, not beside it.** The amendment of 2026-11-02 expected RE2 to be a measured residual beside the query database row. The measurement (`docs/evidence/issue-335/re2-memory.txt`) ruled that out. Eight queries of 256 worst patterns on four threads gave RE2 6602.9 MiB of resident memory, which `query_memory_limit` does not see. That is about 6.45 GiB of the 8 GiB ceiling on its own, and with the other rows it passes the ceiling. So each batch query now holds an allowance from the reservation before DuckDB binds its first regex: 6.88 MiB for each match site and 13.38 MiB for each extract site, on each query thread. The figures are the worst measured over bodies at the full body limit, plus 25 %. They are measured, not enforced by RE2 for a site as a whole, and ADR-0063 states that as the residual.

**The emitter's own regexes count too** (amended 2026-11-04, after the final security review, by human ruling). The severity reading behind `sev()`, and a hot branch's `SEVERITY` conform, carry four regexes the emitter writes itself, and DuckDB binds each of them many times over: one `sev()` binds 41 calls. Each call holds 9 KiB on each query thread, the worst median of `re2-memory.txt`'s part `FIXED_SITES`, 6.6 KiB, plus 25 % and rounded up. A batch query that reads a hot buffer carrying `_severity` holds about 7.0 MiB on four threads for its conform. ADR-0063's amendment records the measurement and how the calls are counted.

**What the allocator keeps.** The same transcript measured 1932.2 MiB of resident memory left over the baseline after one query of 256 patterns on four threads dropped its statements, and 2047.0 MiB after the eight-query worst case did. That figure came from a peak with no bound. RE2 and trawld allocate through the process's C library allocator (trawld sets no global allocator) *(Amended 2026-12-06: trawld now sets jemalloc as its global allocator. RE2 still allocates through the C library. See the amendment of that date.)*, and memory that allocator keeps after a free serves the next allocations. So what it keeps from regex work is at most the high-water mark of that work, and the reservation now bounds that high-water mark at 1.25 GiB. The kept memory therefore sits inside the reservation row and adds no row of its own. Fragmentation can keep part of it from serving allocations of other sizes. `docs/evidence/issue-335/rss.txt` measures the result at the bounds: 32 live streams and eight heavy batch queries, of which seven were refused, peaked at 371.6 MiB of resident growth, and growth was 31.4 MiB five seconds after the streams closed.

**The sum.** The rows are 2 GiB for the query database, 2 GiB for the maintenance databases, 1 GiB for ingest bodies, 512 MiB for argon2 and 1.25 GiB for regex: 6.75 GiB. The hot buffer, the self-telemetry buffer and the RSS DuckDB does not account added about 0.6 to 1.1 GiB before, so the whole is about 7.35 to 7.85 GiB of the 8 GiB ceiling. That is still a sizing, not a measured bound, and the margin is now 0.15 to 0.65 GiB.

**Outside the row.** Validation builds each pattern in a check mode that holds no reservation. Its build transient, at most 4 MiB for each parse in progress, falls in the rest.

## Amendment: the chart refuses to run without its data volume, 2026-11-06

This record puts query scratch on the data volume on every channel, and on Helm that volume is the `data` PVC. The WAL, the Parquet files, the results root and the certificate trawld generates live there too. The chart still offered `persistence.enabled=false`. With it set, the chart rendered a StatefulSet whose containers mount a `data` volume that nothing provides: Kubernetes 1.34 rejects the pod template, and older versions accept the StatefulSet but fail to create the pod (#347). The human ruled on 2026-11-06 to refuse it at render.

The chart now fails the render, with one message and before any other check, whenever `persistence.enabled` is not true. That covers `false` and a `null` that removes the key. The guard replaces the narrower one that refused only `crashDump.enabled=true` without persistence. The `data` claim template renders unconditionally, and only the `cores` claim depends on `crashDump.enabled`. A render the chart accepted before keeps its `data` claim name and spec byte for byte. The `persistence.enabled` key stays, so a values file that sets it to `false` fails with a message instead of being ignored.

An `emptyDir` named `data` was rejected. It would put the WAL, the Parquet files and scratch back on pod-local storage, the class of failure this record exists to end, and acknowledged events (ADR-0041) would go with the pod.

## Amendment: the WAL and the data root sit on the data volume, 2026-11-06

The chart refuses a `config.server.queryScratchDir` or `config.server.resultsDir` off the data volume, but it rendered any `config.ingest.walDir`, including `/tmp/wal` on the 512Mi `/tmp` emptyDir. trawld acknowledges an ingest batch after the WAL fsync (ADR-0041), so a WAL on the emptyDir loses acknowledged, uncompacted events whenever the pod is replaced. A `config.data.path` off the volume rendered too, when every root that defaults beside it was set explicitly (#348).

The chart now applies the scratch rule to the WAL and to the data root:

- The effective WAL directory is `config.ingest.walDir`, or `<config.data.path>/wal` when that key is empty. It must sit strictly below `/var/lib/trawl`.
- `config.data.path` must sit at or below `/var/lib/trawl`. Equal to the mount stays legal, as it is for explicit scratch and results roots.
- A raw `..` component in either value is refused before any cleaning. trawld refuses `..` in `data.path` and `ingest.wal_dir` at boot, and a lexical clean can resolve `..` differently from the kernel walking a symlink. `.` components, repeated slashes and a trailing slash are cleaned, and the WAL directory renders cleaned.
- The effective WAL directory must not be at, under or above the effective query scratch directory, the effective results root, or `crashDump.mountPath` when crash dumps are on. A nested mount there would put the WAL on another volume, and trawld itself refuses the scratch and WAL overlap only at boot.
- The rule holds with `config.ingest.enabled=false`. Turning ingest back on changes no placement value, so the render must already keep the WAL on the volume.

A WAL equal to the data root is not refused. No contract it would break has been shown. A WAL inside the `tls` directory beside the data root is outside this amendment: whether it exposes anything depends on the order the init container and trawld run in and on directory modes, and the same question applies to every root, not only the WAL.

A release whose WAL sits off the volume now fails `helm upgrade` at render, and the running release stays as it was. To move the WAL onto the volume, drain it first: stop the senders, let compaction empty the WAL, and back up the PVC. Then set `config.ingest.walDir` below `/var/lib/trawl`, or clear it. No step moves the WAL automatically.

## Amendment: the spill cap bounds file lengths, not blocks a filesystem allocates ahead, 2026-11-10

The spill cap bounds the bytes DuckDB writes into its temp files: their lengths, plus the one block per live file that the decision already describes. It does not bound blocks that the filesystem allocates past a file's end.

XFS allocates ahead of the end of a file that keeps growing. `spill_stays_within_budget_plus_class_slack` measured both totals while a capped sort ran. With the temp directory on XFS, and on the `k8s-big` CI runners, the files' lengths stayed within the cap plus the slack, and their allocated blocks went 12 MiB to 51 MiB past the sweep's lowest cap, about 95 MiB, and up to 113 MiB past its higher caps. On btrfs and on the hosted CI runners the two totals matched.

The directory bound is now on the files' lengths, in `crates/trawl-engine/tests/query_budgets.rs` and in the two server tests that sample the same directory, `spill_budget` and `clones_share_one_spill_budget` in `crates/trawl-server/tests/query_resources.rs`. The sweep prints the largest allocated total it sampled beside the largest length, and each failing run's message carries both. The slack figure is unchanged.

The server tests saw more allocation ahead than the sweep: on the `k8s-big` runners, 270 MiB allocated for files 128 MiB long (283,443,200 and 134,643,712 bytes).

What this leaves open:

- A tool that counts allocated blocks, such as `du`, a quota or the kubelet's accounting of an `emptyDir`, can see more than the cap while a query spills on such a filesystem. The measurements here cover caps from 24 MiB to about 230 MiB only. How far allocation ahead goes at the 4 GiB default, and when the filesystem gives the blocks back, have not been measured.
- The chart, the Debian package and `trawl trial` put query scratch on the data volume, so this allocation competes with data for the same free space while a query runs.

## Amendment (2026-11-23): rulings moved from code comments

A comment audit on 2026-11-23 removed these rulings from the code, where they were the only record. They were already in force. None is a new decision.

- **An explicit `query_scratch_dir` must be absolute and free of `..`, and the data root and the WAL directory carry no `..` either.** `--check-config` and the doctors compare the scratch directory with the owned roots by spelling, component by component, and a spelling cannot show where `..` or the working directory leads. Startup compares the opened directories, but it places a root that does not exist yet by its nearest existing ancestor, so `<base>/missing/../scratch` reads as `<base>` and passes, though trawld later makes it at the scratch directory itself.
- **trawld locks and clears the scratch directory before it waits on PostgreSQL.** The scratch lock authorizes the clearing, so a second trawld on the same directory refuses before it touches the database, and boot never removes spill that a live process still uses.
- **Boot checks every scratch entry before it removes any, so an entry that refuses the start removes nothing.** The operator finds the tree as it was and can move the unknown entry out. An unlink that fails after the checks pass stops the removal partway. On Linux, when the kernel does not name mounts (before 5.8), any entry in the directory refuses the start. A bind mount keeps the device, so the device alone cannot show that an entry sits in the scratch directory's mount.
- **Every connection to the query database holds the scratch lock, not the pool alone.** A field sample or a `from saved` run can outlive its request and its `ExecutorPool`. Another lock on the directory would then reclaim the spill directory that the open database still writes into, so the lock frees only when the last connection closes.
- **The watchdog publishes an overrun as soon as the budget passes, and a probe counts as a success only if its own elapsed time is within the budget.** A wedged probe never returns, so a sampler that waited for it would leave the last `ok` standing. The watchdog is also a thread and can run late under the CPU starvation that `slow` describes, so its flag alone cannot keep a late answer out. An interrupt that stops a late probe is an overrun, not an engine failure, and `EngineError::is_interrupt` tells the two apart.
- **No read lane retries a `query_resource_exhausted` query hot-only.** Every query on the database shares the memory and spill budgets, so a retry spends them again.
- **A storage root whose path fails to look up for any reason other than a missing component or a non-directory component refuses the start with `ScratchError::RootUnreachable`.** Only those two failures let `hold_apart_from` place a root by the nearest directory above it. A path that trawld cannot search, or that loops through symbolic links, may name a directory that exists, and placing it by a directory above would miss a scratch directory inside it. Any other lookup failure on the scratch directory's own path refuses as `ScratchError::Io`. The exception is a final component that is a symbolic link or not a directory: `hold` refuses it as `ScratchError::Symlink` or `ScratchError::NotDirectory`.
- **When `crashDump.enabled` is true, the chart refuses a `crashDump.mountPath` at, under or above the effective query scratch directory.** The default scratch directory is `<config.data.path>.query-scratch`. A crash-dump mount there would shadow scratch, and a query that spills would fill the volume that holds the cores.

## Amendment: trawld's own heap uses jemalloc, 2026-12-06

trawld sets `tikv-jemallocator` as its Rust global allocator. The allocator covers what trawld's Rust code allocates. DuckDB keeps its own arrangement: its buffer manager allocates through the prefixed jemalloc that DuckDB bundles, and the rest of DuckDB, RE2 included, allocates through the C library's `malloc` and `operator new`. RE2's kept memory is therefore still at most the high-water mark of the regex work, and the regex reservation still bounds it. `docs/evidence/issue-335/re2-memory.txt` still describes RE2.

The change is a small efficiency gain, not a fix. A release build ingesting at a fixed 30,000 events a second on four cores, three runs of each allocator, used 36.5 µs of CPU an event under jemalloc and 38.2 µs under glibc. Peak resident memory was 1919 MiB and 2224 MiB. Latency did not change. Neither profile showed contention for an allocator lock. On the homelab, WAL fsyncs take 98.8% of an ingest request's time, so the gain there is small.

Both release builds work. `cargo zigbuild` builds jemalloc against the glibc 2.31 floor, and the binary runs on Debian 11. jemalloc's own configure script builds every aarch64 Linux target for pages of up to 64 KiB, the same limit as DuckDB's bundled copy, so the ARM64 package runs on kernels with 4, 16 or 64 KiB pages. Do not set `JEMALLOC_SYS_WITH_LG_PAGE`. It can only narrow that limit.

The memory ledger's rows do not change. Allocator overhead in the rest of the process is now partly jemalloc's. jemalloc returns freed pages to the kernel after a delay, so resident memory measured just after a burst can read higher than what trawld still uses. `docs/evidence/issue-335/rss.txt` was measured with the C library allocator and stays the record of that build.
