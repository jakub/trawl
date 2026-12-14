# trawl

Shared vocabulary for the trawl log platform. This file is a glossary and nothing else — decisions live in `docs/adr/`, implementation detail in `CLAUDE.md` and the docs site.

## Language

### Actors

**Sender**:
Whatever emits events into ingest: vector, a syslog device, trawld observing itself. The sender owns bare-name vocabulary and the values of the sender-asserted slots.
_Avoid_: user, client, producer (that names the entry point, not the emitter)

**Operator**:
The human administering the installation — the only actor who can repin, force a lossy change, or grant permissions.
_Avoid_: admin, user

**Client**:
Software consuming the API with a key: the CLI, TUI, web UI, trawl-client, or the MCP server acting for an agent. Rate limits and permissions attach to the client's key.
_Avoid_: user, consumer, door (that names nothing here; an ingest entry point is a producer, and the MCP server is a client)

### Installations

**Installation**:
One running trawl: its app-state database, its data directory, and the Fleet keystore it trusts. Nets, tables, and the automation key belong to it, and an operator administers it.
_Avoid_: instance, deployment, server (when the whole is meant)

**Trial**:
A disposable installation that one person's CLI creates, owns, and deletes on one machine, reachable only through loopback. A trial is never promoted. A durable installation always starts fresh.
_Avoid_: demo, sandbox, quickstart, dev stack (that is fleet-dev's)

**Teardown marker**:
The file `trial.teardown` that `trawl trial down` writes beside the trial directory before its first deletion and removes after everything else. While it exists, the trial's teardown is unfinished: `up` refuses, and `down` finishes the teardown.
_Avoid_: tombstone, lock (that is `trial.lock`), phase (phases live in `state.json`)

**Doctor**:
A read-only diagnosis run from one vantage: the server host, the web proxy's host, or a client holding a key. It reports each named check as proven, disproven, not configured, or not sampled, and it never repairs, initializes, or writes what it inspects. Distinct from `fleet-dev doctor`, which checks a developer's machine.
_Avoid_: health check (that is the endpoint), preflight, self-test

**Agent skill**:
Instructions for an agent carrying out a task in trawl, such as comparing two time windows. A bundled skill combines the instructions trawl ships with any local guidance, while a custom skill comes entirely from the installation.
_Avoid_: tool (an operation the agent can call), permission (authority to perform an operation)

**Local guidance**:
An installation's addition to a bundled skill, such as which baseline to use during the nightly backup. It survives changes to the bundled instructions.
_Avoid_: override, system prompt

**Skill publisher**:
A person or service authorized to change the instructions agents receive from an installation. This authority is independent of reading logs and administering the server.
_Avoid_: operator (the responsibilities can be separate)

### Ingest

**Envelope**:
The ten declared event fields: six trawl-owned `_` slots and four sender-asserted slots, `env`, `service`, `host`, and `message`. A declared field is not necessarily present on every event; its presence depends on the producer and available values.
_Avoid_: metadata, system fields, keywords

**Reserved name**:
Any field name starting with `_`. Reserved is a namespace rule, not a list: only trawl creates these names, and it is never said of `service` or the other sender-asserted slots.
_Avoid_: internal field, special field

**Time lead**:
How far an event's `_time` is after its arrival. Ingest bounds it at 15 minutes and stores the arrival time, with the `time.ahead_of_arrival` repair, in place of a `_time` further ahead.
_Avoid_: clock skew, future timestamp

**Producer**:
The entry point an event arrived through: http, syslog, or trawld (self-telemetry). Stamped on every event as `_producer`; senders cannot forge it.
_Avoid_: source, door, listener

**Profile**:
The fixed canonicalization behavior of one producer: what identity it asserts and which sources it reads first. One profile per producer. Unrelated to the CLI's `--profile` connection settings.
_Avoid_: mode, pipeline config

**Canonicalization**:
The single step every event passes through at ingest, regardless of producer. It captures `_raw`, enforces the namespace rules, and fills the envelope.
_Avoid_: normalization, sanitization, the door

**Ingest preview**:
Canonicalization of a bounded sample as one producer would do it, with nothing stored, counted, or logged. It shows what each event would become. It promises nothing about admission, durability, or the deployment.
_Avoid_: dry run (repin's records job state), test ingest, simulation, preview (alone; that is a read-only net run)

**Visible**:
An event is visible when a query can return it — it is in the hot buffer or in a finished parquet file. An event that is only in the WAL is safe on disk but not visible yet.
_Avoid_: queryable, searchable, live

### Storage

**Hot buffer**:
The in-memory store of freshly ingested events, visible to every query until compaction drains it. "Hot" always means this buffer's contents.
_Avoid_: cache, staging area

**Admission**:
A producer reserving hot-buffer space for a batch before writing it to the WAL. A batch that cannot be admitted is refused whole, and nothing is written. Nothing admitted leaves the hot buffer except through compaction.
_Avoid_: backpressure (that is the sender's experience of a refusal), eviction (removed)

**Hot snapshot**:
The hot buffer's atomic view handed to one query: one file, plus exactly the pins that apply to the fields in it.
_Avoid_: snapshot (unqualified)

**Cold data**:
Finished parquet files, hourly or daily. Cold never includes the WAL.
_Avoid_: archive, on-disk data (the WAL is on disk too)

**WAL**:
The durability log between ingest and compaction. An event recorded in the WAL may also be visible through the hot buffer; WAL storage alone does not make it visible.
_Avoid_: journal, buffer

**Quarantine**:
A WAL, Parquet or temporary rollup file removed from normal processing because it is corrupt or unreadable, with its bytes retained for investigation. Quarantine does not establish how many events are lost or whether other copies can recover them.
_Avoid_: deletion, event loss

**Marker**:
A small file at the top of the data directory stating a fact about the whole archive: its epoch, which catalog owns it, a repin in progress. After a crash the marker is also the authority — it licenses recovery actions, like deleting a staging root.
_Avoid_: lockfile, flag file

**Publication marker**:
The durable record of one compaction publishing its WAL batches into a parquet file: which WAL files it consumes and which output it installs. While it exists, recovery decides from it whether the publish happened, and nothing else may compact, hydrate, retire or delete the files it names.
_Avoid_: lock, journal entry

**Rollup marker**:
The durable record of one daily rollup replacing a service's hourly files in one day directory with its daily file. It records the identity of the replacement, of each input hourly file, and of the daily file the merge folds in, if any. While it exists, reads refuse as `rollup_pending`, and recovery decides from those identities whether to finish the rollup, abort it, or stop for an operator. Distinct from a publication marker, which brackets one compaction publish from the WAL into an hourly file.
_Avoid_: rollup lock, journal entry, publication marker (that is compaction's)

**Batch identity**:
The name of one ingest batch: its environment and its WAL file name without the extension. The WAL, the hot buffer, publication markers and compaction all refer to the batch by it.
_Avoid_: batch id (in prose), file name

**Hydration**:
The one-time load at boot of surviving WAL batches into the hot buffer, under their existing batch identities. It is not the field catalog's pin-cache load, which older code comments also call "hydrate".
_Avoid_: replay, reload, warm-up

**Overhang**:
WAL that existed at boot and did not become resident in the hot buffer. While any may exist, a corpus read cannot count every acknowledged event exactly once. Overhang ends when compaction proves that none remains.
_Avoid_: backlog (that is all surviving WAL), spill

**Canonical partition**:
An `{env}/{YYYY-MM-DD}/{HH}` directory whose date is a real calendar date in exactly that spelling and whose hour is 00 to 23. One layout owner parses and builds these names.

**Reserved root entry**:
A top-level name in the data root that trawl owns and no env may take: `wal`, `scheduled`, `CATALOG`, `EPOCH`, `REPIN`, staged `EPOCH.next.*` files and the repin shadow root. Not a reserved name, which is a field rule.

**Epoch**:
A generation of the stored data's format and meaning. Files in one epoch share the same interpretation rules.
_Avoid_: schema version, migration level

**Compaction**:
The step that turns WAL batches into hourly parquet files — the moment events become cold. Never used for the hourly-to-daily merge.
_Avoid_: flush, rollup

**Rollup**:
The merge of one day's hourly parquet files into a single daily file. It is lossless file consolidation — not downsampling, despite what the word means in metrics systems.
_Avoid_: compaction, downsampling

**Deletion floor**:
The free space trawl keeps on the data filesystem (`min_free_disk_bytes`). Falling below it starts pressure deletion; it reserves nothing and does not stop writes.
_Avoid_: reserve, quota, threshold (unqualified)

**Headroom**:
The free space on one filesystem trawl writes to, and on the data filesystem, how far it sits above or below the deletion floor. Headroom belongs to a filesystem, never to a directory or an environment.
_Avoid_: capacity (the Health card of that name is about uptime and pools), disk left

**Pressure deletion**:
Retention deleting date directories because free space fell below the deletion floor, ahead of their age limit. It shortens retention; the disk stays above the floor while it does.
_Avoid_: cleanup, eviction

**Observed day**:
One of an environment's recent dates, from today−8 through today−2, that a capacity projection reads for its daily volume. A date newer than the environment's oldest date holding Parquet is observed even with no partition; it counts as a quiet day of zero bytes. Today and yesterday are never observed days; they are still settling.
_Avoid_: settled day, sample

**Retention reach**:
How many days of an environment's configured retention the disk is projected to hold if its observed days repeat. A projection, not a guarantee, and never a countdown to a full disk.
_Avoid_: days left, days until full, forecast (unqualified)

### Catalog

**Pin**:
The type the catalog has recorded for a field name. Once a field is pinned, all of trawl uses that type: data written to disk is cast to it, and query comparisons follow its rules.
_Avoid_: inferred type, schema type, type hint

**Contract-typed**:
A pin that belongs to the envelope. An operator can retype (repin) an ordinary field, but never one of these.
_Avoid_: system-typed, locked, built-in

**Observation**:
A record that a (field, service) pair was seen at least once, and when it was last seen. It claims nothing about whether that data still exists; readers must window on `last_seen` themselves.
_Avoid_: presence, liveness

**Degraded pin**:
A pin the analyzer judges to be doing sustained damage: its type keeps shelving real values. The pin is what is wrong and a repin is the fix — say "degraded pin", not "degraded field" (the wire key `degraded_fields` is accepted shorthand).
_Avoid_: degraded field (outside the wire), broken field

**Conflict**:
The record that conform shelved rows for a (field, service) pair: a tally, sample values, and aggregates the degraded-pin analyzer reads.
_Avoid_: type error, schema mismatch

**Repin**:
An operator-triggered change to one field's pinned type across the whole stored corpus. Its effect on query results follows the comparison contract; a repin does not promise unchanged results for every query.
_Avoid_: migration, retype (as a noun)

**Resurrection**:
The repin rewrite's recovery of shelved values: re-extracting the original from `_raw` under the same lossless guard, so data a bad pin shelved returns under the new type.
_Avoid_: backfill, recovery (too generic)

**Repin permit**:
The in-process right to run one repin job, from before its claim to after its last staging deletion. trawld has one. A repin request that cannot take it is refused, not queued. The job row says whether a job is running; the permit says whether its work has ended.
_Avoid_: lock, mutex, tenure, slot (that is the job row's one-running index), permit alone (that is the executor pool)

### Query

**Pin snapshot**:
The full catalog pin set, taken once and used consistently for one query — or for an SSE stream's whole life, which is why a repin only reaches a running stream at reconnect.
_Avoid_: snapshot (unqualified)

**Lane**:
One of the four evaluators that can answer a query: batch SQL, the live stream (SSE), the kv batch tail, and embedded `--data`. "All four lanes" means literally all four; when embedded is excluded (it has no catalog), say "the three pinned lanes". The kv batch tail runs stages in the order the query writes them. A `sort` or a `dedup` with fields there is a barrier: it reads its whole input before the next stage sees a row (ADR-0064).
_Avoid_: path, mode

**Corpus read**:
A read that counts or returns events from the hot buffer and parquet together. Only corpus reads carry the exactly-once guarantee. Parquet footer statistics and the live stream are not corpus reads.
_Avoid_: query (unqualified), cold read

**Conform**:
To cast a value to its pin under the lossless round-trip guard — one operation, wherever it runs (compaction, a query's hot branch, the boot pass, a repin rewrite). A cast that would change the value shelves it instead.
_Avoid_: coerce, normalize

**Field**:
The logical name and value of an event: what a sender wrote or trawl guarantees, what the DSL references, what the catalog pins. Only events have fields; a table has columns and an analysis declares output columns.
_Avoid_: column (that is its storage form), key, attribute, output field (an analysis declares output columns)

**Absent field**:
A field the current stage's input does not carry: no selected source has it, or an earlier stage removed it. An absent field reads as NULL in every lane.
_Avoid_: unknown field (that is an error name), missing column

**Column**:
A field's physical form in a parquet file or a DuckDB result. You pin a field; you read a column.
_Avoid_: field (when talking about storage or SQL output)

**Bind**:
DuckDB's prepare/plan phase, before any row is read. A bind can keep an executor permit occupied after the request ends because cancellation does not reliably stop this phase.
_Avoid_: prepare, compile, plan (as a verb)

**Canonical form**:
A parsed query with every source position removed: its spans and the record of where time clauses sat in the text. Two queries are the same query when their canonical forms are equal. Formatting must keep a query's canonical form.
_Avoid_: normalized query, round-trip (that names the conform guard's lossless cast)

**Pattern**:
A glob, a regex, or a `like` or `ilike` pattern in a query. A pattern is always literal text the author wrote, so its cost is known before any event arrives. An exact or quoted value is not a pattern.
_Avoid_: computed pattern (refused), matcher, expression (that is the larger tree a pattern sits in)

**Row-scalar position**:
An expression evaluated once per row: a `where` condition or a `let` assignment, at any depth. An aggregate call there is refused in both lanes. A scalar call's argument takes the position of the call: in a row-scalar position it is row-scalar, and in an aggregation slot it is part of the slot. So `stats coalesce(sum(x), 0)` is legal, and `where lower(count(x)) == "a"` is refused. Every call there and in an aggregation slot is checked against the function table in both lanes before either runs: its name, its argument count and its literal arguments.

**Aggregation slot**:
The head of a `stats`, `timechart`, `eventstats` or `pivot` aggregation. It names an aggregate; batch also takes a scalar head there, and the live lane refuses one.

**Display zone**:
The zone a client renders instants in. It is presentation only: trawld answers in UTC, and `local` means the machine running the client, read per instant.
_Avoid_: server timezone, query timezone

**Lateral expansion**:
Additional expression work caused by substituting earlier same-stage targets, including repeated references introduced by SQL translation. Independent expressions and flat lists without such references have zero lateral expansion.
_Avoid_: query complexity, bind cost, node count

**Tree depth**:
The number of levels on the longest path from the root of one expression, or of a query's search, down to a leaf. Each operator, `not`, minus sign, call, `in` list, search `NOT` and search bracket adds a level. Fields, values and search words add none, and neither does the top-level `OR` between search filters. An `or` of n comparisons is n deep; `x in (1, 2, 3)` is 1 deep, however long its list.
_Avoid_: chain length, node count, nesting depth

**JSON path**:
The string literal that says where `json`, `json_extract_string` and `json_extract` read inside a document. It is one of: `$` or the empty string for the root, a `$`-rooted chain of member and index steps, an RFC 6901 pointer that starts with `/`, or one bare key. The query check refuses any other path, and any path that is not a string literal, before either lane runs. ADR-0017's amendment of 2026-11-13 lists the forms.
_Avoid_: JSONPath (the full language, most of which trawl refuses), selector, pointer (when a rooted path is meant)

**Advice**:
A note about a query that parses: it says the text probably asks a different question than its author meant, such as `-service=coredns` (a text search) where `service!=coredns` (a field filter) was meant. trawl-core computes it from the query text alone. Each surface shows it in its own place: next to the draft in an editor, on stderr in the CLI, and among an MCP reply's hints. Advice never makes a query invalid and never stops it from running. ADR-0068 lists the shapes.
_Avoid_: warning (the CLI and editors may draw it with warning styling, but it is not an error of lower severity), lint, hint (a parse error's hint is a different thing)

**Executor pool**:
The fixed set of connections to the query database that user queries, exports and field samples take turns on, one permit each. Its size is `max_concurrent_queries`.
_Avoid_: query pool, connection pool, worker pool

**Query scratch**:
The directory where the query database writes transient bytes: its spill files, the hot-buffer query snapshots and export staging files. It belongs to one trawld at a time and holds nothing that must survive a restart.
_Avoid_: temp dir, tmp, spill directory (that is one database's private directory inside it)

**Spill budget**:
The most bytes the query database may write into query scratch as spill at once, shared by every query running on it. A query that needs more fails with a resource error; it does not wait.
_Avoid_: spill quota, scratch limit, disk budget

**Engine sample**:
The latest result of the periodic `SELECT 1` that trawld runs on its own connection to the query database, outside the executor pool. The health check reads it and never waits for a new one.
_Avoid_: ping, liveness check, engine probe

**Retained permit**:
An executor-pool permit still held by physical work after its request has ended. Request completion and permit reclamation are separate events.
_Avoid_: leaked permit, stuck query (the permit is the thing named)

**Metered**:
Counted by the per-key rate limiter. A metered request is attributable to a verified key and bounded by that key's rate; an unmetered one reached the server before any key was counted.
_Avoid_: authenticated (a request can be authenticated and still refused before metering)

**Request in progress**:
One HTTP/1.1 request that trawld has taken into its server-wide count and not yet answered. It still counts while blocking work that holds its body keeps running after the client has gone.
_Avoid_: slot (that is a declared envelope field), permit (that is the executor pool), admission (that is the hot buffer), in-flight

**Probe allowance**:
The fixed number of requests in progress kept apart for health and metrics, the routes that need no key, so that probes and scrapes stay reachable while keyed requests fill the regular count or the control allowance. It grants capacity, never permission or a healthy answer, and any caller who can reach the server can fill it.
_Avoid_: health reserve (metrics shares it), liveness allowance (readiness and scrapes share it), lane, exemption (the allowance is bounded)

**Control allowance**:
The fixed number of requests in progress kept apart for query listing and cancellation, so that they stay reachable while regular requests fill the count. It is chosen before any key is checked, so it grants capacity, never permission.
_Avoid_: operator reserve, operator allowance (callers need a key, not the operator role), lane, exemption (the allowance is bounded)

**Query phase**:
One named kind of work in the life of one executed query, such as waiting for a permit, binding, or executing. A query's time is split across its phases; repeated work of the same kind adds to one phase.
_Avoid_: stage (that is a DSL pipeline stage), lane, step

**Bounds**:
The absolute half-open interval, `[earliest, latest)` in microseconds, that one corpus read through the MCP server resolves to from `last=`, `earliest=` and `latest=` or a structured window, and records with the executed text. A read of stored rows has no bounds and says so.
_Avoid_: window (that is a schedule's), range (that is the search page's control), time scope, period

**Captured result**:
The immutable, typed copy of the rows one execution produced, written once to the results root with its executed text and bounds, paged by later reads without re-running anything, and expiring on its own clock. Everything an agent reads back is a page of one.
_Avoid_: snapshot, cache, run (that is a net's execution), result set

**Captured row**:
One row of a captured result, named by the result's id and its 0-based row number. It names a row of a frozen copy, never an event identity, because identical events exist.
_Avoid_: event id, reference (that is on Citation's avoid line), anchor (that is a link in the runs page), handle

**Focus row**:
The captured row a context read centres on. Its `_time`, `env` and `host` set the default neighbourhood.
_Avoid_: anchor, pivot (that is a DSL stage), selected event

**Sighting**:
One occurrence of a literal in one field of one event, as attributed from a captured result after one text search. Sightings are counted over the captured matches, and the read says so beside the exact per-service counts over all matches.
_Avoid_: pivot (that is a DSL stage), hit, correlation

**Correlation read**:
A capture whose query the server builds from typed inputs instead of taking the caller's text: context, sightings or compare. What it established is stored beside its rows as facts, which travel with every page and name their own denominators.
_Avoid_: analysis (that is a table's), join, pivot (that is a DSL stage)

**Context scope**:
Which of the focus row's `env` and `host` hold a context read to the focus row's own values. A focus row without a value the scope needs is refused, never read more widely.
_Avoid_: filter, neighbourhood (that is the window around the focus row)

**Foreground**:
The bounds a compare read asks about, counted against a baseline by the same statement.
_Avoid_: current window, target, window (that is a schedule's)

**Baseline**:
The bounds a compare read measures the foreground against: by default the bounds of equal length that end where the foreground starts. The two may touch but never overlap.
_Avoid_: control, previous window, reference (that is on Citation's avoid line)

### Schedules

**Schedule**:
The cadence, window and lag attached to one saved query. Replacing a schedule replaces the whole shape: a schedule without a window is in query mode, and "omitted" never means "unchanged".
_Avoid_: cron, timer, job (that is a repin)

**Window**:
What one scheduled run covers in event time: absent (the query text owns its time), since the previous run's covered point, or a fixed trailing span ending at the run. Half-open.
_Avoid_: range (that is the search page's control), period, report window (the wire name is accepted shorthand)

**Lag**:
The late-arrival allowance that moves both bounds of a window back. It exists only beside a window; zero is spelled as absence.
_Avoid_: delay, grace period, offset

**Manual run**:
A run a person starts on a scheduled net outside its cadence: the schedule's next window, fired early. Its success moves coverage and stands in for any scheduled run already overdue; its failure changes nothing.
_Avoid_: trigger run, ad-hoc run (that is a search), side run

**Run budget**:
The number of runs a schedule may claim over its life, set by `max_runs` and spent one claim at a time, scheduled or manual, failures included. Editing the schedule keeps what was spent; only a new schedule starts a new budget. A schedule with no runs left is spent, which the API reports as `exhausted`, and claims nothing until its cap is raised.
_Avoid_: retained runs (that is what retention keeps), quota, run limit, exhausted flag (nothing is stored)

**Due schedule**:
An enabled schedule whose fire time has come and whose run budget is not spent. The scheduler lists due schedules oldest first. One it cannot start, because its key cannot run it or its window fails to resolve, stays due with its coverage untouched, so it resumes once the cause is fixed.
_Avoid_: pending schedule, ready job, overdue (a due schedule may be on time)

**Run lease**:
A hold on one place in a run gate, taken before a run is claimed and kept until the last of that run's work stops, however the run ended. Scheduled runs and manual runs take leases from separate gates. A run that gets no lease is not claimed: it spends no budget, writes no run and moves no coverage.
_Avoid_: slot (that is a declared envelope field), permit (that is the executor pool), request in progress, in-flight count

### Tables and analyses

Objects added in 1.1 (ADR-0035). They belong to the installation and share one namespace; access comes from grants, never from ownership.

**Table**:
Editable rows with declared, typed, immutable columns and an optional key, stored as one parquet file per revision under a definition Postgres owns. A table is written by people and by nets alike; whoever writes it, it has one definition.
_Avoid_: lookup file, kv store, saved run (that is a run's result), `| table` (that is a projection stage)

**Table key**:
The columns declared at creation that identify a row: a uniqueness and non-null constraint on every write, and the only columns `upsert … on` may name. A keyless table accepts append and replace only.
_Avoid_: primary key, match columns, index

**Revision**:
One version of a table's rows: an immutable file, numbered, made by one write and made visible by one Postgres commit. `from <table>` reads the current one; every write names the revision it saw and fails if it moved.
_Avoid_: snapshot (unqualified), version, epoch (that is the stored format's generation), generation

**Citation**:
A retained run's record of the revision it read. A citation holds the file against retention for the run's lifetime and names bytes, not a type; whether the cited revision still exists is a separate, named fact.
_Avoid_: pin (that is the catalog's type), anchor (that is a link in the runs page), snapshot, reference

**Net**:
A saved query the installation owns: its optional schedule, its retained runs, and the analyses it triggers by version. A net that ends in a save writes a table like any other writer and does not own it.
_Avoid_: saved search, report (that is a run's output), job

**Run**:
One execution of a net: the resolved query text, the window it covered, its retained result, its citations, and a separate outcome for each analysis and save. `run=latest` is the newest run whose query succeeded, never an older one.
_Avoid_: report, execution, receipt (a run carries facts, and there are no write receipts)

**Analysis**:
An installation-owned object that runs a model over rows: instructions, declared output columns, a closed read-only tool set, and an optional save. A net triggers one by version; a person runs one by hand. Its output is data, validated against its declared columns, and can never choose a destination.
_Avoid_: agent, llm call (one analysis makes several), prompt (that is one of its parts)

**Save**:
The terminal write stages, one verb per behaviour: `append`, `upsert … on <key>`, `replace … [key=]`. A save is the last stage, at most one per query, refused in read-only lanes, and one write is one revision is one transaction.
_Avoid_: publish (that is durable file publication, ADR-0026), export, `save mode=`

**Lookup**:
The stage that left-joins a table onto the pipeline on equality: no match keeps the row with NULLs, more than one match fails the query naming the value, and a lookup on the key can never match twice.
_Avoid_: join (the SQL word), enrich (the outcome, not the stage)

**Automation key**:
The one installation-wide key under which scheduled runs execute, checked live at every gate and never an administrator. Revoking it stops all unattended work; disabling a net stops one. It grants nothing to whoever edits a net.
_Avoid_: owner key, service account, the scheduler's key (it is the installation's)

### Investigations

The first installation-owned object, visible by grant (ADR-0059). It belongs to no key and sits outside the table, net and analysis namespace.

**Investigation**:
A titled question the installation keeps while an agent or a person works it: its steps, kept evidence, findings and notes, with one sequence over every change. Readable by anyone holding `investigation_read` with `query`; writable, closable and reopenable by anyone holding `investigation_write` as well.
_Avoid_: case, session, conversation, thread, incident (that is what it may be about)

**Step**:
The server's record of one corpus read attached to an investigation: the executed text, the bounds, the request id, the execution facts and the outcome, written at admission and completed when the work ends, failures included. Not a query phase and not a run.
_Avoid_: action, tool call, run, phase (that is a query's), query (unqualified)

**Kept evidence**:
A captured result an investigation retains past its temporary life, whole, so every reader of the investigation can page the rows the agent saw after the source events have left the corpus. A keep circles rows in it with a reason; it copies nothing.
_Avoid_: pinned (that is the catalog's), bookmark (that is the keep, not the evidence), attachment, snapshot

**Keep**:
A row number in kept evidence with the reason it matters, written by the agent or by a person from the board. Keeping a row of a temporary captured result makes that result kept evidence.
_Avoid_: pin, star, flag, save (that is a write stage)

**Finding**:
An attributed statement about the investigation with a status of hypothesis, supported, refuted or unresolved, the captured rows it cites, optional counterevidence and an optional remaining question. The status is the author's claim; trawl checks the citations exist, not that they prove the sentence.
_Avoid_: conclusion, result, verdict, note (that is uncited)

**Activity**:
The entries other keys wrote to an investigation after a position the reader names. The reader carries that position from reply to reply. trawl keeps no position for a reader, a key or a connection.
_Avoid_: feed, notifications, unread, session (trawl's MCP server keeps none)

### API

**Error envelope**:
The `ErrorResponse` body every trawld and trawl-web failure carries: a code, a public message, and optional details. Not the ingest envelope.

**Public message**:
The one client-safe text of a server error. The wire sends it, and every record of the failure stores the same text. Internal detail stays in logs.

**Credential binding**:
The API base (scheme, host, effective port, path prefix) a saved or exported token belongs to. The CLI sends the token only to a target equal to that base.

### Outcome verbs

Ordered by blast radius. These are the words for "what happened to the data", so precision here is an incident-response concern.

**Reject**:
Refuse a whole event at ingest, with a typed reason. Nothing lands.
_Avoid_: drop, discard

**Repair**:
Alter an event at ingest where the server has an honest answer. The event lands, and `_repairs` records what changed. A repair is never a finding of sender fault or intent.
_Avoid_: fix up, coerce

**Routine repair**:
A repair that fills an absence or adapts a name without loss, as the contract intends. It needs no action.
_Avoid_: expected repair, harmless repair

**Actionable repair**:
A repair that means someone should inspect the sender: a sent value was dropped, cut, replaced or flagged as implausible, a field conflicted with an asserted value, or the sender claimed one of trawl's stamps.
_Avoid_: bad repair, data-loss repair, tampering

**Drop**:
Discard one field at ingest; the rest of the event lands, and the field's name and value stay findable in `_raw`.
_Avoid_: reject, strip

**Shelve**:
Null a value at conform time because the cast would have changed it. The value survives in `_raw`, the shelving is counted as a conflict, and a repin can resurrect it.
_Avoid_: drop, lose, null out
