---
title: Query Language (DSL)
description: Syntax, operators, pipe stages, functions, and evaluation rules for Trawl's pipeline query language.
---

A Trawl query consists of a search stage followed by pipe stages. The search stage selects matching events, and each `|` passes rows to the next stage.

See the [event reference](/reference/events/) for input field definitions and [Query execution](/architecture/query-execution/) for how query lanes run.

## Query structure

```text
[search stage] | [pipe stage] | [pipe stage] ...
```

The search stage is optional, so a query can start directly with its first pipe stage. Whitespace between search tokens acts as an implicit `AND`.

- A query can be up to 65,536 bytes long. Longer queries return `query too long (N bytes, max 65536)`.
- The parser reports at most 8 errors per query, with `(N earlier errors omitted)` appended to the final message.
- A `/pattern/` filter value must contain at least one character and cannot contain `/`.
- Globs, regexes, `like`, and `ilike` patterns are subject to [Pattern limits](#pattern-limits), and pipeline structure is subject to [Query limits](#query-limits).

### Quoted strings

Double-quoted strings decode five escape sequences:

| Escape | Decodes to |
| --- | --- |
| `\\` | Backslash (`\`). |
| `\"` | Double quote (`"`). |
| `\n` | Line feed. |
| `\t` | Tab. |
| `\r` | Carriage return. |

Any other backslash sequence is a parse error pointing to the backslash and following character. For example, `\s` returns `unknown escape \s: a quoted string decodes only \\, \", \n, \t and \r`, with a hint suggesting three fixes: double the backslash, use a `/…/` regex in a regex position, or leave an `extract` or `rex` body unescaped. A trailing backslash at the end of input returns `unterminated string literal`.

These escape rules apply to all ordinary quoted strings: search phrases, filter values and list elements, `earliest=` and `latest=` bounds, saved-query names, and expression or function string arguments (including the right-hand side of `matches`, `like`, and `ilike`). Three positions take backslashes verbatim without decoding escapes: `/…/` regexes, `extract` or `rex` regex bodies, and the `sep=` argument of `extract kv`.

Because `\s` is not a valid string escape, `* | where m matches "^\s+at "` fails to parse. Use a slash-delimited regex or double the backslash:

```
# a regex takes backslashes as written
* | where m matches /^\s+at /
# a quoted pattern doubles them
* | where m matches "^\\s+at "
```

### Query advice

Query advice is a non-blocking diagnostic on a syntactically valid query. `trawl-core` computes advice from query text alone to flag constructs that likely ask a different question than intended and suggest the alternative form. Advice never invalidates a query, prevents execution, or changes results or exit codes. When a query has parse errors, only the errors are shown.

Three search-stage patterns trigger advice:

- A negated bare term shaped like a field filter, such as `-service=coredns`. This is a text search rather than a field filter. See [Text search](#text-search).
- A field name followed by `in`, `not in`, or `NOT in` and a parenthesized group, such as `event_type in (a, b)`. The search stage has no `in (…)` operator. See [Field filters](#field-filters).
- A bare `last=` followed by digits and a time unit that is not a valid duration, such as `last=0s` or `last=100000000d`. It filters a field named `last` instead of setting a time window. Write `` `last`=… `` to filter that field without the note. See [Time filters](#time-filters).

Each note identifies the field and elides the value as `…`. A query receives at most 8 advice notes in source order, and each interface reports how many additional notes were omitted:

| Surface | Where advice appears |
| --- | --- |
| Web editor | Inline mark on the text, a gutter marker labeled **Query advice**, and the first note below the editor (additional notes expand via disclosure). |
| Terminal UI | Advice panel below the query draft when the draft has no parse errors. |
| `trawl validate` and `trawl query` | Printed to stderr as `advice:` with a caret line and a `hint:` line. Stdout, the `valid` line, exit code, and exported files are unchanged. |
| MCP validate and execute | One hint line per note (`<message>; <hint>`) ahead of other hints. Dropped first if the response exceeds its size budget. |

## Comments

`#` starts a line comment extending to the end of the line. No other comment syntax exists.

A comment begins at the start of input or immediately after an ASCII space, tab, carriage return, or newline. Other Unicode whitespace separates tokens without opening a comment, so `foo`, a no-break space, and `# note` form a single token containing `#`.

```
# find the noisy services
_severity>=error last=1h    # only the last hour
| stats count() by service
| where count > 10
```

Formatting strips comments because it prints from the parsed AST (with time keywords placed first). This applies to the web editor's **Format** button, `Ctrl+F` in the TUI (which also runs before execution), and the `formatted` field returned by `/api/v1/validate`. If formatting cannot produce text that parses back to the identical query, it rejects the request with a reason and leaves your text unchanged.

To include `#` in a value or field name, quote it. Double-quoted values, backtick-quoted field names, and regex bodies accept `#` verbatim. `//` does not start a comment, so URLs and paths work unquoted.

| Query | Result |
| --- | --- |
| `a=1 # note` | Filter `a=1` followed by a comment. |
| `a=1# note` | Parse error: `'#' inside an unquoted value` |
| `color=#ff0000` | Parse error: `'#' inside an unquoted value` |
| `foo#bar` | Parse error: `'#' inside an unquoted token` |
| `count(),# x` | Parse error: `'#' inside an unquoted token` |
| `-foo#bar` | Parse error: `'#' inside a negated search term` |
| `co#unt()` as a stage name | Parse error: `'#' inside a pipe stage name` |
| `//cdn.example.com` | Parse error: ``'//' does not start a comment — '#' is the comment character`` |
| `-//cdn.example.com` | Ordinary negated text search term. |
| `host="a#b"` | Exact value `a#b`. |
| `` `a#b`=1 `` | Filter on field `a#b`. |
| `message=/a#b/` | Regex containing `#`. |
| `url=https://example.com/x` | Exact value `https://example.com/x`. |
| `path=/api//v1` | Exact value `/api//v1`. |

Each comment parse error includes a hint ending with `put whitespace before the '#' to start a comment` (and suggests a concrete rewrite when the exact token text is known):

- Unquoted search term: `quote it ("foo#bar") to search for it, or ...`
- Unquoted value: `quote the value ("#ff0000"), or ...` (values containing `*` or `?` append `to carry the '#' (a quoted value is never a pattern)`).
- Negated search term: `write it as NOT "foo#bar", or ...`
- Other positions, including stage names: whitespace advice alone, or ``put whitespace before the '#' to start a comment, or carry the '#' inside a quoted value ("…") or a backticked field name (`…`)``.
- Bare term starting with `//`: `write '#' to start a comment, or quote the term to search for the slashes`.

## Search stage

The search stage filters events before they enter the pipeline. Tokens separated by whitespace are joined with `AND`.

### Field filters

```text
<field><operator><value>
```

| Operator | Meaning |
| --- | --- |
| `=` | Equality, or set membership for comma lists. Matches when the value is a glob or regex. |
| `!=` | Inequality, or set exclusion for comma lists. Excludes matches when the value is a glob or regex (`host!=web*`, `msg!=/timeout/`). |
| `>` `>=` `<` `<=` | Ordered comparison. Globs and regexes are parse errors here. Quote text to compare lexically (`host<"a*"`). |

Value syntax determines match kind while the operator remains unchanged: an unquoted value containing `*` or `?` is a glob, a `/pattern/` value is a regex, and every other value is exact.

```
# exact match
service=nginx
# IN list
status=200,301,404
# ordered comparison
status>=400
# glob pattern
path=/api/*
# regex pattern, slash-delimited
message=/error.*/
# quoted value, for spaces and special characters
host="db host"
```

Quoted values are always exact text, never patterns, so `host="a*"` matches the literal text `a*`. Globs and regexes accept only `=` and `!=` and are case-sensitive.

A glob matches the entire field value byte by byte, matching DuckDB's `GLOB` semantics:

- `*` matches any sequence of bytes, including empty strings and newlines.
- `?` matches one byte. Multi-byte UTF-8 characters require one `?` per byte (`é` needs `??`, `€` needs `???`).
- `[…]` matches one byte from a set (`[abc]` lists bytes, `[a-z]` defines a range). A `]` right after `[` is a literal member (`[]a]` matches `]` or `a`). Non-ASCII characters add each individual UTF-8 byte to the set, so `[é]` does not match `é`. Keep range bounds ASCII because non-ASCII bounds depend on platform byte comparison.
- `[!…]` matches one byte outside the set. `^` is a literal character (`[^4]` matches `^` or `4`).
- Outside a class, `\` escapes the next byte (`\*` matches literal `*`). Inside a class, `\` is literal.
- Malformed globs (unclosed `[` such as `a[b*`, empty `[]`, inverted range `[z-a]*`, or trailing `\`) match nothing, so `host!=a[b*` matches every event.

A character class without `*` or `?` is an exact string, so `host=[ab]` matches the literal text `[ab]`.

Globs have no quoted form and cannot contain delimiters that end bare tokens (ASCII whitespace, `|`, `,`, `(`, `)`, backticks, `#`, or a leading `"`). For patterns requiring those characters, filter in a `where` stage using `like` (`%` matches any run, `_` matches one character rather than one byte) or a regex:

```
# a glob that would need a space
* | where host like "a b%"
```

You can also use a regex: `* | where host matches /^a b/`.

Any value starting with `"` must be a complete quoted string. `host="*` fails with `a value that opens with '"' must be a complete quoted string` and hint `close the quote`. The same rule applies to comma-list elements such as `f=a,"b`.

A `/pattern/` token parses as a regex only when its closing `/` is immediately followed by ASCII whitespace, `|`, `)`, `(`, a backtick, `,`, or end of input (`(` and backticks start the next token, and `,` starts the next list element). A `"` directly after the closing `/` is a parse error, and `#` triggers the comment-opener error. Followed by any other byte, the token parses as an ordinary value, so `path=/api/*` is a glob and `path=/var/log` is exact.

Regex bodies can contain spaces, `,`, and `|` (subject to the two cuts below), but not `/`. Regexes that violate [Pattern limits](#pattern-limits) fail to parse. Slash-delimited regexes have no trailing flags (`/err.*/i` parses as a glob). Use inline `(?i)` at the start of the pattern for case-insensitive matching. Applying `(?i)` over large Unicode classes such as `\p{…}` consumes much more translation budget than plain text or ASCII classes. Across all lanes, `\d`, `\w`, `\s`, `\b`, and `\B` use ASCII definitions, and case folding follows RE2 rules (for example, `(?i)\w` matches the Kelvin sign `U+212A`). Use `\p{Nd}` and `\pL` for Unicode digits and letters.

```
# a regex that a group closes
(service=api OR message=/timeout|refused/)
# case-insensitive regex
message=/(?i)timeout/
# a regex body holding a space
message=/connection refused/
```

Two sequences terminate a regex body in both search filters and `matches` expressions: a raw line break (`\n` or `\r`), and ASCII whitespace followed by `|`. Because whitespace followed by `|` always starts a new pipe stage, `msg=/err|warn/` and `msg=/err| warn/` are valid regexes, while `msg=/err | warn/` splits at `|`:

- In a search filter, whitespace then `|` ends an ordinary value and starts a pipe stage (even across lines), so `path=/tmp* | where x / 2 == 1` parses as glob `/tmp*` followed by a `where` stage.
- If the text after `|` does not parse as a pipe stage, the parser also reports `a regex cannot hold '|' after whitespace, which starts a new pipe stage` with hint `drop the spaces or write \s` (for example, `msg=/err | warn/`).
- A raw line break inside a regex body returns `a regex cannot hold a raw line break` with hint `write \n`. Use `\n` to match newlines.
- After `matches`, either sequence produces its error and hint directly, so `| where m matches /a | b/` returns the `'|'` error.

```
# a glob, then a pipe stage
path=/tmp* | where x / 2 == 1
```

Comma lists accept only `=` and `!=`, so ordered lists such as `f>=a,b` fail to parse. Each element keeps its own match kind: `f=a,b*,/c/` evaluates as `f=a OR f=b* OR f=/c/`, while `f!=a,b*,/c/` evaluates as `f!=a AND f!=b* AND f!=/c/` with search-stage null inclusion on each term (so events missing `f` match). Quote an element to force exact matching (`f="b*",c`). Because regexes parse before list splitting, `f=/a,b/` is a single regex rather than two list elements.

The search stage does not support `in (…)`. Writing `event_type in (a, b)` or `event_type NOT in (a, b)` parses as bare text searches followed by a parenthesized group and emits [query advice](#query-advice). Use comma lists in the search stage (`event_type=a,b` or `event_type!=a,b`), or use `in (…)` in a `where` expression (`| where event_type in ("a", "b")`). Expressions have no `not in` operator, so place `not` in front: `| where not event_type in ("a", "b")`.

A bare `*` matches all events without adding a filter. Unquoted field names match `[A-Za-z_][A-Za-z0-9_]*` with `.` separating segments. `@name` and backtick-quoted names are also valid field names.

#### Quoted list elements

Any comma-list element can be double-quoted in any position. Quotes delimit the element and are not part of its value:

```
# the three values 200, 301, 404
status=200,"301",404
# a value with a space, beside a bare one
host="db host",web-01
# a value carrying a comment opener
tag="a#b",plain
```

Quoting lets you include spaces, backticks, or `#` inside a comma list. A list starting with a quoted element and continuing with bare elements stays one list (`a="x",y` evaluates as `a IN ("x","y")`).

#### Pinned comparison semantics

On a server, every stored field has a type pin in the field catalog. Envelope columns are pinned at initialization (`host`, `service`, `env`, `message`, and `_raw` as `VARCHAR`, and `_severity` as `SEVERITY`), and custom fields pin on first typed observation.

`trawld` stores the conformed value under the pin whenever casting preserves the value. If casting would alter the value, `trawld` shelves it: the typed column stores `NULL`, `trawl schema conflicts` records the conflict, and the original text remains in `_raw`. Formatting differences are not alterations, so `"0404"` under a `BIGINT` pin stores as `404`, while `"1.5"` shelves instead of rounding to `2`.

The field's catalog pin controls comparison semantics rather than the query literal's syntax. Batch SQL, live tail, and the `extract kv` batch tail apply the same rules (see [Batch and streaming differences](#batch-and-streaming-differences) for per-value edge cases). The hot buffer conforms using the same expression as compaction. Embedded `--data` mode has no catalog and uses literal-driven comparisons, except that the `extract kv` batch tail compares `TIMESTAMP` columns as instants.

##### The numeric reading

Both `VARCHAR`-pinned numeric rules cast the column and literal to `DECIMAL(38,6)`, which is exact for all 64-bit integers and values up to 10^32:

| Text | Numeric reading |
| --- | --- |
| `" 200"` | `200` (leading and trailing ASCII whitespace ignored). |
| `"200_000"` | `200000` (`_` separates digits). |
| `"0404"` | `404`. |
| `"+5"`, `"1."`, `".5"`, `"1e3"`, `"1E-3"` | Corresponding numeric value. |
| `"nan"`, `"inf"`, `"infinity"` | No reading. |
| `"0x10"` or other radix prefixes | No reading. |
| `"1,000"` or grouped digits | No reading. |
| Empty or blank text | No reading. |
| Magnitude >= 10^32 | No reading. |
| Fraction below 10^-6 | Rounded half away from zero to 6 decimal places (values 1 ns apart compare equal). |

A value with no numeric reading evaluates to unknown (never a false match), and `NOT` does not invert unknown to true.

##### The rules, per pin

The pattern target column specifies the string that globs and regexes match against:

| Pin | `=`, `!=`, `in` | Ordered comparison | Pattern target |
| --- | --- | --- | --- |
| None | Literal-driven. | Literal-driven. | Column value. |
| `VARCHAR` | Exact text, or any equivalent numeric form when the literal is numeric. | Numeric for a numeric literal, lexical otherwise. | Column value. |
| `BIGINT` | Stored integer. | Stored integer. | Integer text (for example, `404`). |
| `DOUBLE` | Stored double. | Stored double. | DuckDB double text, always with a decimal fraction and signed two-digit exponent outside 1e-4 to 1e16 (`200.0`, `0.0`, `-3.0`, `1e-07`, `1.2345678901234568e+17`). |
| `BOOLEAN` | Stored boolean. | Not applicable. | Lowercase `true` or `false`. |
| `TIMESTAMP` | Stored instant. | Stored instant. | RFC 3339 UTC microseconds (`2026-01-15T09:00:00.000000Z`). |
| `SEVERITY` | Severity band containing the token. | Exact severity number of the token. | Canonical OTel short name (for example, `error2`). |

Pin-specific notes:

- **`VARCHAR`.** `status=200` matches `"200"`, `"0200"`, and `"200.0"`, and excludes `"accepted"` and `"404"`. `status!=200` returns `"accepted"` and all other non-200 values. Non-numeric literals such as `status=nan` or `id=1e40` use text comparison only. For ordered comparisons, `status>=400` matches `"404"` and `"500"`, while `"accepted"` is unknown (so `NOT status>=400` excludes it too). An unreadable ordered literal matches nothing.
- **`BIGINT`.** Stores `"0404"`, `"4.0"`, `" 200"`, `"200_000"`, and `"1e3"` as integers, so `status=4*` matches `404` and `status=0*` does not. `"1.5"`, `"0x10"`, and `"accepted"` shelve as `NULL`.
- **`BOOLEAN`.** Accepts only wire values `true` and `false`. `"TRUE"`, `"t"`, `"yes"`, and `"1"` do not round-trip and shelve. `flag=/^true$/` matches stored `true`, while `flag=TRUE*` matches nothing.
- **`DOUBLE`.** Stores any value DuckDB casts to `DOUBLE` (no round-trip guard). `dur=/^200$/` matches nothing, while `dur=/^200\.0$/` matches `200.0`.
- **`TIMESTAMP`.** Applies wire offsets so `2026-01-15T09:00:00+05:30` stores as `2026-01-15T03:30:00.000000Z`. Offset-less strings read as UTC, bare dates read as midnight, and subseconds truncate to 6 digits. Because `_time` and `_ingested` are canonicalized at ingest, this rule applies to custom `TIMESTAMP`-pinned fields.
- **Typed literals and shelved values.** Shelved values store `NULL` (unknown, not false): if `duration` is pinned `BIGINT` and wire `1.5` shelves, `duration>1` and `NOT duration>1` both exclude it, while `duration!=2` includes it. Query literals bind through DuckDB's column cast, so `flag=TRUE` and `flag=yes` match stored `true`, while offsets in timestamp literals are ignored.

#### Missing fields and nulls

A field absent from an event reads as `NULL`, and any comparison against `NULL` yields unknown (neither true nor false). Only rows evaluating to true are returned across all lanes, whether pinned or unpinned.

| Syntax | Events missing the field | Emitted SQL shape |
| --- | --- | --- |
| `f!=x` in the search stage | Match. | `("f" != ? OR "f" IS NULL)` |
| `f!=a*` in the search stage | Match. | `NOT COALESCE(<target> GLOB ?, FALSE)` |
| `f!=/re/` in the search stage | Match. | `NOT COALESCE(regexp_matches(<target>, ?), FALSE)` |
| `NOT f=x` in the search stage | Do not match. | `NOT ("f" = ?)` |
| `where f != x` in a pipe stage | Do not match. | `("f" != ?)` |

`<target>` is the pin's pattern target. `f!=a*` and `f!=/re/` are exact complements of `f=a*` and `f=/re/`: every event matches one or the other, including events missing `f` or with shelved values. Thus `f!=*` selects events missing `f`. `NOT` preserves three-valued logic, so `NOT f=a,b*` excludes events missing `f` while `f!=a,b*` includes them.

Any field missing from the current stage's input reads as `NULL`, whether no source file contains it or an earlier stage (`table`, `fields`, `drop`, `stats`, `top`, `rare`, `timechart`, `pivot`, or the old name of `rename`) removed it:

- In the search stage, `f!=x`, `f!=*`, `f!=a*`, `f!=/re/`, and `f!=a,b` match every event. Every other comparison on `f` is unknown and matches nothing.
- `OR` and `AND` use three-valued logic, so an absent field never suppresses matches from another branch (`host=web1 OR nosuch=x` returns `web1` events).
- `where` is strict: `where f != "x"` matches nothing, while `where isnull(f)` matches every row.
- `count(f)` and `dc(f)` return `0`. `sum(f)`, `avg(f)`, `min(f)`, and `max(f)` return `NULL`. A zero from `dc` does not distinguish an absent field from an all-null field.
- `stats ... by f`, `top 10 f`, `rare 10 f`, `timechart ... by f`, and `dedup f` group absent fields and explicit nulls into a single null group, distinct from `""` and `"null"`.

Misspelled field names behave identically (`levle=debug` returns nothing, and `levle!=debug` returns every event) with no warning.

Reading an absent field does not add a column by itself. Output depends on the stage:

| Stage | Output when input lacks `f` |
| --- | --- |
| Filter or expression reading `f` | No `f` column added. `*` output is unchanged. |
| `table f`, `fields f` | Adds an all-`NULL` `f` column in the requested position. |
| `let y = f`, `rename f as y` | Adds an all-`NULL` `y` column. |
| `let y = <expr of f>`, regex `extract`, `eventstats` | Writes the target column (`NULL` where source is absent). Expression results keep their inferred type (for example, `sum(f)` is `HUGEINT`). |

An all-`NULL` column copied from an absent field has type `VARCHAR` if unpinned, or the catalog pin's type if pinned. Query results, saved results, and exports agree on that type.

Four exceptions apply:

- **Same-stage `let` references.** Within one `let`, existing input columns bind before earlier sibling targets. If input lacks `a`, `let a = 1, b = a` sets `b = 1`. If input has a null `a`, `b` is `null`. If recent hot-buffer events sent `a` only as JSON `null` with no pin and no stored column, batch queries treat `a` as absent (`b = 1`), whereas live tail sees the `null` (`b = null`).
- **Columns after `pivot`.** Reading a `pivot` value column that no event produced yields an all-`NULL` column of the aggregate's type (such as `BIGINT` for `count()`), not `VARCHAR`. In a `let` after `pivot`, reading a name before assigning it reads the pivot column (or `NULL`), so `let web1 = web1 + 1` increments `web1`. Reading a name both before and after assigning it in the same `let` after `pivot` is rejected. Split it across two `let` stages instead.
- **`timechart` with `on`.** `timechart on f count()` fails if `f` is absent and unpinned because `NULL` is not a timestamp. If `f` has a `TIMESTAMP` pin, the query runs and places every event in the null bucket.
- **Envelope timestamps.** Missing `_time` or `_ingested` on an input source raises an error rather than reading `NULL`, because every Trawl event includes both. After a column-replacing stage such as `stats`, `_time` behaves as an ordinary absent field.

On live tail, `f!=x` on a sparse custom field streams nearly all events. Pair it with `f=*` to require the field's presence, or write `f!=x` alone if you want events missing `f` included. The same applies to `NOT _severity=...` for events without derived severity. Repinning a field does not alter missing-field behavior.

Numeric-literal detection inspects value content rather than quotes: `status>"400"` equals `status>400`, and `where status == "400"` binds identically to `where status == 400`.

#### Pin-aware `| where` and `| let`

Bare field-to-literal comparisons inside `| where` and `| let` use the same catalog pin and rule table as the search stage:

```
# DECIMAL(38,6) comparison on a VARCHAR pin
| where status > 400
# the stored text or its numeric reading
| where status == 200
# each element routes through the equality rule
| where status in (200, "accepted")
```

Three expression shapes are pin-aware: `where field <op> literal`, reversed `where literal <op> field` (`400 < status` equals `status > 400`), and `where field matches|like|ilike <pattern>` (left operand only).

All other expressions use literal-driven comparisons: field-to-field (`where a == b`), function calls around a field (`where lower(status) == "a"`), arithmetic on a field (`where status * 2 > 400`), `where f == null`, and unpinned fields.

Pin resolution tracks schema transformations through the pipeline rather than using a flat name table:

| Stage | Effect on pins |
| --- | --- |
| `rename status as st` | Moves the pin to `st`. `status` no longer resolves the pin. |
| `let s2 = status` | Bare alias copies the pin to `s2`. |
| `let status = <expr>` | Computed value drops the pin. |
| `stats ... by status` | Group keys keep their pins. Aggregate outputs, aliases, and `timechart` buckets have no pins. |
| `extract <regex>` | Named capture groups have no pins. |
| `extract kv` | Preserves existing pins. A kv key matching a pinned field name uses that pin. |
| `from saved` | Starts with no pins. |

Within one `let` stage, existing input columns take precedence over sibling assignments: `let a = 1, b = a` assigns the original `a` to `b`, while `let ms = 1000, total = ms * 2` uses the new `ms` because `ms` is not on the input row. Pins stay pre-stage, so `let a = status, b = a` leaves `b` unpinned.

In the `extract kv` batch tail, timestamps compare as stored instants in every mode. Any column returned as `TIMESTAMP` from SQL compares as an instant unless overridden by a pin. Results transmit timestamps in UTC, and clients format every `timestamp` column in your display timezone.

`rename _time as t`, bare alias `let t2 = _time`, and timestamp-returning functions like `let d = date_trunc("day", _time)` produce `timestamp` columns formatted in your display timezone. By contrast, the tail represents timestamps as offset-less UTC text (`2026-01-01 05:30:00`), so a pass-through expression such as `let t = coalesce(_time, x)` yields a `string` column displayed verbatim.

### The two namespaces

Bare field names identify sender fields, with ASCII case folding and catalog conformance applied at ingest and storage. `env`, `service`, `host`, and `message` are declared envelope fields. Other bare names such as `level` and `timestamp` are ordinary sender fields without aliases. Always use `_time` for event time and `_severity` for derived severity.

The underscore namespace belongs to Trawl. Its declared fields are `_time`, `_ingested`, `_raw`, `_repairs`, `_severity`, and `_producer` (see [declared fields](/reference/events/#declared-fields)).

- Incoming underscore-prefixed fields lose their leading underscore run. See [name handling](/reference/events/#names-and-original-values) for `_time` and `_raw` proposals and collisions.
- `let _foo = 1` and `rename x as _foo` are parse errors, and `_foo` regex capture groups in `extract` fail before execution.
- `extract kv` drops keys starting with `_` (their text stays in the source field and `_raw`).
- `head`, `fields`, `eval`, and `rex` are supported aliases for `limit`, `table`, `let`, and `extract`.

### Backtick-quoted names

Wrap any field name in backticks to force it to parse as a field reference:

```
# a name the bare form cannot spell
`http-status`=500
# the field last, beside the time keyword
`last`=5 last=2h
# a doubled backtick escapes one: the name a`b
| table `a``b`
```

Backticks change lexing only, not naming rules. Any character except a backtick is allowed inside backticks, and doubled backticks escape a literal backtick. Dots inside backticks are literal characters rather than segment separators. ASCII lowercase folding and the reserved `_` namespace apply identically: `` `Dur` `` resolves to `dur`, and ``let `_foo` = 1`` fails with the same error as the unquoted form.

- Empty backticks return ``` empty field name: `` names no column ```.
- Control characters, line or paragraph separators, bidirectional or zero-width format characters, and soft hyphens return `field name contains a control, separator or invisible format character (U+XXXX); such characters are not part of any column name`.

Backticks work in every field position: search filters, expressions, aggregate arguments, `by` keys, `table`, `fields`, `sort`, `drop`, `dedup`, both sides of `rename`, `let` targets, and `as` aliases. They do not work for function names, stage names, or saved-query names (`` `lower`(x) `` parses as a field reference, not a call).

Because a backtick terminates unquoted values and words, double-quote any value or search term containing a backtick (`` host="a`b" `` or `` "er`ror" ``). Backticks are not value quotes (`` service=`nginx` `` is a parse error), and `-` cannot negate a backticked name (use ``NOT `http-status`=500``). Writing `NOT-` immediately before a backtick (even with non-ASCII whitespace such as a no-break space between `NOT` and `-`) fails: ``NOT-`http-status`=500`` returns `'NOT-' cannot sit directly before a backticked name` with hint `put a space after NOT to negate the field, or quote "NOT-" to search for the text`.

In the search stage, `last=`, `earliest=`, and `latest=` take precedence over field names, so use backticks to filter fields with those names. Inside `| where`, `| let`, and aggregation arguments, literal keywords (`true`, `false`, `null`) and operators (`and`, `or`, `not`, `in`, `matches`, `like`, `ilike`) take precedence over bare field names, so write ``| where `true` == 1`` for a column named `true`.

`and`, `or`, and `not` are recognized in all-lowercase or all-uppercase only (`Or` is a field name). Where an expression operand starts, a field named `NOT` or starting with `NOT.` requires backticks (`` `NOT` `` or `` `NOT.x` ``). The formatter also backticks fields named `AND` or `OR`. A `#` inside backticks is literal (see [Comments](#comments)).

### Severity: `_severity`

`_severity` stores the derived OpenTelemetry `SeverityNumber` (1 to 24) and is pinned to `SEVERITY` on every server.

```
# the ERROR band: BETWEEN 17 AND 20
_severity=error
# NOT BETWEEN 9 AND 12, or _severity IS NULL
_severity!=info
# two adjacent bands merge: BETWEEN 13 AND 20
_severity=warn,error
# disjoint, so two ranges: 13-16 OR 21-24
_severity=warn,fatal
# the token's exact number: >= 13
_severity>=warn
# the OTel exact short name: exactly 18
_severity=error2
# glob over the canonical token text: 13-16
_severity=warn*
```

- Equality (`=`, `in`) matches the entire severity band containing the token (for example, `notice` maps to the `INFO` band). Ordered comparisons (`>`, `>=`, `<`, `<=`) compare against the token's exact number.
- Comma lists merge into minimal contiguous numeric ranges (`warn,17` becomes `13..=17`, and all six base bands merge to `BETWEEN 1 AND 24`). Merging improves performance without changing results.
- Negated comma lists combine scalar `!=` predicates, so `_severity!=warn,error` matches severities outside `13..=20` plus events without `_severity`.
- Exact OTel short names (`trace2`, `warn3`, `error2`) always match one exact number under every operator.
- Globs and regexes match the canonical OTel short name shown in table output (`error` rather than `17`). `-f json`, `-f csv`, and SSE output the numeric value.
- Unrecognized tokens fail with ``unknown severity value 'x' — a severity field takes a band token (trace, debug, info, notice, warn, error, fatal, alert, emerg), an exact OTel short name (error2, warn3), or a number on the 1-24 ladder``.
- Embedded `--data` has no `SEVERITY` pin, so compare by number there (`_severity>=17`).

Band tokens are case-insensitive:

| Token and aliases | Number |
| --- | --- |
| `trace`, `t` | 1 |
| `debug`, `d` | 5 |
| `info`, `i` | 9 |
| `notice` | 10 |
| `warn`, `warning`, `w` | 13 |
| `error`, `err`, `e` | 17 |
| `fatal`, `critical`, `crit`, `f` | 21 |
| `alert` | 23 |
| `emerg`, `panic` | 24 |

`trawld` derives `_severity` at ingest and never accepts `_severity` directly from a sender. By default, `[ingest] severity_from` checks `severity`, `severity_text`, and `level` in order, keeping the original fields intact. Words map via the table above or exact OTel short names, while numbers map on the OTel 1–24 ladder (`3` is `trace`) unless the source configures `dialect = "syslog"`. Events with no mappable source omit `_severity`.

`level` remains an ordinary sender field: `{"service":"game","level":"gold"}` stores `gold` in `level`, and `level=error` compares against the stored `level` string.

#### Reading any field as a severity: `sev()`

`sev(x[, dialect])` applies severity parsing at query time to any field:

```
# the ordered rule: >= 17
| where sev(level) >= "error"
# the equality rule: the 17-20 band
| where sev(level) == "error"
# a foreign syslog numeral
| where sev(syslog_severity, "syslog") == "error"
```

- Accepts band tokens, aliases, exact OTel short names, and strict integers. Any other value (`1.5`, `1e1`, `0x10`, `gold`, booleans) returns `null` rather than failing.
- `sev()` types its output as `SEVERITY`, so severity comparison rules apply, the pin propagates through `| let s = sev(level) | stats count() by s`, and CLI tables, the TUI, and the web UI render severity names.
- Quote severity literals in pipe stages (`"error"`), because bare `error` parses as a field reference.
- The comparison subject must be `sev(<field>)` directly. Wrapping an expression such as `sev(lower(x))` computes the reading, but comparisons against it fall back to literal comparison (raising `Conversion Error` in batch or never matching in live tail). Bind it in a `let` stage first: `| let s = sev(lower(level)) | where s == "error"`.
- `dialect` affects numbers only (words always use the standard table). `sev(x, "syslog")` maps syslog 0–7 inverted (`3` becomes `17` / `err`). Invalid dialects fail with an error listing `otel` and `syslog`.
- `sev()` works in embedded `--data` mode even without a field catalog.

#### Putting the field itself on the ladder

To permanently convert a field to `SEVERITY`, repin it with `trawl schema repin level --to severity`. See the [CLI reference](/reference/cli/#repin) for flags and dry runs.

- After repinning, `level` behaves identically to `_severity` across historical data and newly ingested events in every lane.
- `--dialect` applies only to the historical rewrite. New events always conform under the OTel ladder (so with `--dialect syslog`, historical `3` becomes `17`, whereas new `3` stores as OTel `3`). Text tokens have no ambiguity.
- `[ingest] severity_from` with `dialect = "syslog"` derives `_severity` without modifying the source column. For ongoing numeric syslog senders, query `_severity` or `sev(field, "syslog")`.
- `_severity` cannot be repinned because its type is fixed by the event contract.

### `timestamp` and `@timestamp`

`timestamp` and `@timestamp` are ordinary sender fields. By default, `[ingest] time_from` checks `_time`, `timestamp`, and `@timestamp` in order, using the first present field to derive `_time`. `trawld` keeps `timestamp` and `@timestamp` under their own names and catalog pins, and stores the original input in `_raw` up to the value cap. Only `_time` is consumed and canonicalized.

`| sort -timestamp` sorts by the sender's column. Use `_time` to filter, sort, or display the canonical event timestamp.

### Text search

```
# substring match, case-insensitive
error
# negated, excludes matches
-debug
# exact phrase
"connection refused"
```

Bare words and double-quoted phrases perform case-insensitive substring matching against `message` and `_raw`. Case folding uses the query engine's 1-to-1 lowercase table so batch and live queries always agree (`İ` matches `i`, and `ẞ` matches `ß`, not `ss`). `_`, `%`, and `\` are literal (`user_42` does not match `userX42`). Negation excludes events matching in either column. Containment is two-valued, so missing, null, or non-string `message` or `_raw` columns never match, and `-debug`, `NOT debug`, and `NOT "debug"` agree even when one or both columns are absent.

A leading `-` is always a text search, even when it resembles a field filter. `-service=coredns` excludes events whose `message` or `_raw` contains the literal text `service=coredns` and triggers [query advice](#query-advice). Use one of these forms instead:

| Query | Events without `service` | Meaning |
| --- | --- | --- |
| `service!=coredns` | Match. | Field filter: `service` is not `coredns` or is missing. |
| `NOT service=coredns` | Do not match. | Field filter: `service` is present and not `coredns`. |
| `NOT "service=coredns"` | Match unless `message` or `_raw` contains the text. | Equivalent text search without triggering advice. |

Other comparison operators follow the same rule: `-status>=500` is a text search, while `NOT status>=500` is a field filter.

Because text search inspects `_raw`, matches depend on how `_raw` was populated:

- **Sender-supplied string `_raw`.** Searches the raw pre-parse text line.
- **Server-generated `_raw` JSON.** Searches all incoming field names and values, so `nginx` matches `service=nginx` even if `message` omits it, and `debug` matches a field named `debug_mode` (so `-debug` excludes it).

Field filters never inspect `_raw`:

```
# regex, message only
message=/debug/
# glob, message only, case-sensitive
message=*debug*
```

### Time filters

```
# a relative window; units are s, m, h, d, w
last=2h
# an absolute lower bound, quoted
earliest="2026-03-14T03:00:00Z"
# an absolute upper bound, quoted
latest="2026-03-14T03:15:00Z"
```

| Keyword | Argument | Bound |
| --- | --- | --- |
| `last=` | Unquoted positive integer plus unit (`s`, `m`, `h`, `d`, `w`). | `_time >= now() - duration` (no upper bound). |
| `earliest=` | Quoted timestamp. | `_time >=` bound (inclusive). |
| `latest=` | Quoted timestamp. | `_time <` bound (exclusive). |

Time keywords parse before field filters and apply globally to the entire search stage, including across all `OR` branches (`error last=1h OR warn` matches either term within the last hour). Placing a time keyword inside parentheses or under `NOT` fails with `a time clause cannot sit inside parentheses or under NOT` and hint `time clauses apply to the whole search; write it outside the group`, so `(error last=1h)` and `NOT last=1h` are parse errors. Use backticks to filter fields with those names (`` `last`=5 ``).

- **Accepted bounds.** Dates (`"2026-03-14"`), timestamps (`"2026-03-14T09:00:00"`, `"2026-03-14 09:00:00"`, `"2026-03-14T09:00:00.123457"`, `"2026-03-14T09:00:00Z"`), or sentinels (`"epoch"`, `"infinity"`, `"-infinity"`).
- **Wall-clock parsing.** Any offset in a bound is ignored (`earliest="2026-03-14T09:00:00+05:30"` starts at `09:00`) in both batch and live tail.
- **Validation.** Every `earliest=` and `latest=` clause is validated even if overridden by a later clause. Invalid or out-of-range bounds (years > 9999, such as `earliest="yesterday"` or `latest="10000-01-01"`) fail with `cannot read this time bound as a timestamp`.
- **Mutual exclusion.** Combining `last=` with `earliest=` or `latest=` fails with `cannot combine 'last=' with 'earliest='/'latest='` and hint `use last= alone, or earliest= and latest= without it` (pointing to the second clause, such as `earliest="2026-03-14"` in `last=1h earliest="2026-03-14"`).
- **Duplicates.** When a keyword repeats, the last occurrence wins.
- **Duration range.** Durations must be > 0 and <= 100,000 years. Outside this range, `last=0s` and `last=100000000d` parse as field filters on `last` and get [query advice](#query-advice), while `span=0s` in `timechart` fails to parse.
- **Half-open tiling.** `[earliest, latest)` includes `earliest` and excludes `latest` (`2026-03-14T03:00:00Z` matches `earliest="2026-03-14T03:00:00Z"` and not `latest="2026-03-14T03:00:00Z"`), so consecutive windows tile without gaps or duplicates.

### Scheduled windows

A saved query with a windowed schedule omits its own time bounds. Before each scheduled run, the scheduler prepends absolute `earliest=` and `latest=` bounds to the saved query:

```
# the saved DSL
_severity>=error | stats count() by service
# what the 03:00 run executed, for window = "since_last" and lag = 5m
earliest="2026-03-14T01:55:00.000000Z" latest="2026-03-14T02:55:00.000000Z" _severity>=error | stats count() by service
```

- Each run stores the resolved query text so you can paste it into `trawl query` to reproduce the result.
- Prepending works before a field filter, bare word, comment, or leading `|` while preserving your query text byte for byte.
- Saving a windowed query containing `last=`, `earliest=`, or `latest=` returns HTTP `400`. Backticked field filters like `` `last`=5 `` are unaffected.
- `| from saved` cannot use a schedule window because it queries stored report rows rather than raw events.
- Running a scheduled saved query interactively applies no schedule window.

See [scheduled reports](/architecture/reports-telemetry/#scheduled-reports) for configuration and execution details.

### OR grouping

```
# either filter matches
service=nginx OR service=apache
# implicit AND within groups: (a AND b) OR (c AND d)
a b OR c d
# parentheses group explicitly
(service=nginx OR service=apache) status>=400
```

`OR` can be written `OR` or `or`. `NOT` must be uppercase in the search stage (lowercase `not` is a text search term, whereas inside [expressions](#expressions), both `not` and `NOT` are operators). Whitespace (`AND`) binds tighter than `OR`. Parentheses group and nest freely, but every group must contain at least one search term or filter. `()` and `(OR)` are parse errors: `(OR)` returns `a group needs a search term or filter, not only OR` with hint `put a search term or filter inside the group, or remove it`. Time keywords are disallowed inside parentheses (see [Time filters](#time-filters)).

## Pipe stages

The parser supports 18 pipe stages (`head`, `fields`, `eval`, and `rex` are aliases, not separate stages):

| Stage | Purpose |
| --- | --- |
| [stats](#stats) | Aggregate rows, optionally grouped by fields. |
| [where](#where) | Filter rows using a boolean expression. |
| [sort](#sort) | Sort rows by one or more fields. |
| [limit / head](#limit--head) | Keep the first `n` rows. |
| [tail](#tail) | Keep the last `n` rows. |
| [table / fields](#table--fields) | Project selected columns in order. |
| [top](#top) | Count the most frequent field values. |
| [rare](#rare) | Count the least frequent field values. |
| [drop](#drop) | Remove specified columns. |
| [let / eval](#let--eval) | Compute new columns or overwrite existing ones. |
| [extract / rex](#extract--rex) | Extract fields via regex capture groups or key-value pairs. |
| [rename](#rename) | Rename columns. |
| [dedup](#dedup) | Remove duplicate rows or duplicate key values. |
| [timechart](#timechart) | Aggregate rows into fixed time buckets. |
| [pivot](#pivot) | Pivot distinct field values into aggregate columns. |
| [sample](#sample) | Sample a percentage or fixed count of rows. |
| [eventstats](#eventstats) | Attach grouped aggregates to every input row. |
| [from saved](#from-saved) | Read stored results from a saved query run. |

### stats

```text
stats <agg>[ as <name>][, <agg> ...] [by <field>[, <field> ...]]
```

| Argument | Required | Meaning |
| --- | --- | --- |
| `<agg>` | Yes | An [aggregation function](#aggregation-functions) call. |
| `as <name>` | No | Output column alias. |
| `by <field>` | No | Grouping keys. |

```
# one row, one column
stats count()
# one row per host
stats count() by host
# several aggregates, several keys
stats count(), avg(duration) by service, host
```

`stats` collapses each group into one output row containing the group keys and one column per aggregate. Group keys retain their catalog pins, while aggregate outputs are unpinned.

### where

```text
where <expression>
```

```
# combine conditions
where status == 200 and count > 5
# regex and membership
where host matches /prod-.*/ and x in (1, 2, 3)
```

Filters rows by evaluating an [expression](#expressions). Bare field-to-literal comparisons are pin-aware. Unlike the search stage, `!=` does not match missing fields, so rows missing the referenced field are excluded.

### sort

```text
sort [-]<field>[, [-]<field> ...]
```

```
# ascending
sort count
# descending, then a second key
sort -count, status
```

Prefix a field with `-` to sort descending (`+` is not supported). `NULL` and missing fields always sort last in both ascending and descending order. A single `sort` stage accepts at most 64 fields, counting duplicates (see [Query limits](#query-limits)).

### limit / head

```text
limit <n>
head <n>
```

```
# keep the first 20 rows
limit 20
# the same stage
head 20
```

`<n>` must be a non-negative integer.

### tail

```text
tail <n>
```

```
# the last 5 rows
tail 5
```

If no earlier `sort` stage exists, `tail` orders by `_time` descending before taking `n` rows. Otherwise, it preserves the existing sort order and limits. `tail` is rejected after `extract kv`. Use `sort` and `head` instead.

### table / fields

```text
table <field>[, <field> ...]
fields <field>[, <field> ...]
```

```
# select two columns
table host, status
# the same stage
fields host, status
```

Outputs only the listed columns, in the exact order written.

### top

```text
top <n> <field> [by <field>[, <field> ...]]
```

| Argument | Required | Meaning |
| --- | --- | --- |
| `<n>` | Yes | Number of top values to keep. |
| `<field>` | Yes | Field whose values are counted. |
| `by <field>` | No | Grouping keys. |

```
# the 10 most frequent hosts
top 10 host
# the 5 most frequent statuses per service
top 5 status by service
```

`top` always creates a `count` column and does not support `as`.

### rare

```text
rare <n> <field> [by <field>[, <field> ...]]
```

```
# the 5 rarest status codes
rare 5 status
# the 3 rarest hosts per service
rare 3 host by service
```

Accepts the same arguments and creates the same `count` column as [top](#top).

### drop

```text
drop <field>[, <field> ...]
```

```
# remove one column
drop message
# remove several
drop host, raw
```

Unknown or absent field names are silently ignored, so dropping a misspelled field leaves all existing columns intact.

### let / eval

```text
let <name> = <expression>[, <name> = <expression> ...]
eval <name> = <expression>[, <name> = <expression> ...]
```

```
# a computed column
let duration_ms = duration * 1000
# the same stage
eval status_class = floor(status / 100)
```

Assigning to an existing column name replaces it. Target names in the `_` namespace and duplicate target names (after ASCII case folding) within one stage are parse errors. See [Pin-aware `| where` and `| let`](#pin-aware--where-and--let) for sibling reference rules.

#### Arithmetic

`/` performs true floating-point division returning `DOUBLE` regardless of operand types (`status / 100` on `404` returns `4.04`). Use `floor()` for integer truncation (`floor(status / 100)` returns `4.0`, also `DOUBLE`).

`+`, `-`, and `*` remain integral on integer operands. Integer overflow fails the query in batch SQL and yields `null` in the streaming lane.

#### Infinities and NaN

Floating-point division never errors: `1.0 / 0` is `inf`, `-1.0 / 0` is `-inf`, and `0.0 / 0` is `NaN`. Modulo (`%`) follows float semantics when either operand is float (`5 % 0.0` is `NaN`), while integer `5 % 0` returns `null`.

These values pass between stages using DuckDB's total order rather than IEEE 754 order:

- Every `NaN` equals every other `NaN` and sorts above every finite value, so `| let x = 0.0 / 0 | where x == x` keeps the row and `max(x)` returns `NaN`.
- `-0.0` and `0.0` compare equal and group together.
- Because JSON cannot represent `inf`, `-inf`, or `NaN`, the HTTP API, `-f json`, and SSE serialize them as `null`. Embedded `--data` mode prints `inf`, `-inf`, and `NaN` in table and CSV output because it bypasses JSON serialization.

### extract / rex

```text
extract "<regex>" [from <field>]
extract kv [sep="<char>"] [from <field>]
```

| Argument | Required | Meaning |
| --- | --- | --- |
| `"<regex>"` | One of these two | Literal regex whose named capture groups become new columns. Backslashes do not need doubling. |
| `kv` | One of these two | Parse key-value pairs from the source text. |
| `sep="<char>"` | No | Key-value separator (default `=`). Values longer than one character fall back to `=`. |
| `from <field>` | No | Source field (default `message`). |

```
# named capture groups become columns
extract "(?P<ip>\d+\.\d+\.\d+\.\d+)" from message
# the same stage, spelled rex
rex "(?P<code>[A-Z]+)" from raw
# key-value pairs, with a different separator and source
extract kv sep=":" from raw
```

- Regex bodies must be literal strings and follow [Pattern limits](#pattern-limits), charging one pattern per named capture group (or one if there are none).
- Capture group names in the `_` namespace or duplicate names (after ASCII case folding) fail before execution in every lane.
- `extract kv` keys match ASCII alphanumerics, `_`, and `.`, starting with an alphanumeric or `_`. Values are either double-quoted strings or unquoted runs ending at whitespace or `,`.
- `extract kv` drops keys starting with `_` (their text stays in the source field and `_raw`).
- `extract kv` moves all subsequent stages into the `extract kv` batch tail. See [Batch and streaming differences](#batch-and-streaming-differences).

### rename

```text
rename <field> as <name>[, <field> as <name> ...]
```

```
# one column
rename service as svc
# several columns
rename service as svc, host as hostname
```

The new name inherits the original field's catalog pin. Target names in the `_` namespace and duplicate target names (after ASCII case folding) within one stage are parse errors.

### dedup

```text
dedup [<field>[, <field> ...]]
```

```
# exact duplicate rows
dedup
# one row per host and service
dedup host, service
```

Without fields, `dedup` keeps distinct whole rows. With fields, it keeps the row with the latest `_time` for each distinct key combination. A single `dedup` stage accepts at most 64 fields, counting duplicates (see [Query limits](#query-limits)).

In the `extract kv` batch tail, `dedup` buffers all input rows and deduplicates accurately across unlimited keys:

- Rows with missing, `NULL`, or unparseable `_time` rank after rows with readable timestamps.
- Ties on `_time` keep the first row in input order.
- Output rows preserve their input order.
- Bare `dedup` keeps the first occurrence of each identical row.

In live streaming mode, `dedup` keeps the first row seen per key up to 10,000 keys. The 10,001st distinct key clears the table, allowing previously seen keys through again.

### timechart

```text
timechart [on <field>] [span=<duration>] <agg>[ as <name>][, <agg> ...] [by <field>[, <field> ...]]
```

```
# five-minute buckets
timechart span=5m count()
# one series per service
timechart span=1h count() by service
# buckets cut from each run's start time
| from saved daily_errors run=all | timechart on _run_time span=1h sum(count)
```

Outputs rows ordered by the `_time` bucket column. Buckets are computed from `_time` unless `on` specifies another `TIMESTAMP` column. Each bucket starts a whole number of spans after Monday 2000-01-03 00:00 UTC, as DuckDB's `time_bucket` counts, so a `span=1w` bucket starts on a Monday in live tail and stored search alike. Non-`TIMESTAMP` columns (including `DATE`) are rejected. Cast `DATE` to `TIMESTAMP` or bucket `_time` with `span=1d`. Using `on` with a column other than `_time` works in batch SQL only and fails in live streaming and after `extract kv`.

When `span=` is omitted, the bucket width derives from the `last=` window:

| `last=` window | Default bucket span |
| --- | --- |
| Up to 1 hour, or no `last=` | 1 minute |
| Up to 6 hours | 5 minutes |
| Up to 24 hours | 15 minutes |
| Up to 7 days | 1 hour |
| Up to 30 days | 6 hours |
| Longer than 30 days | 1 day |

### pivot

```text
pivot <agg> on <field> [by <field>[, <field> ...]]
```

```
# one column per distinct status
pivot count() on status
# one column per service, one row per host
pivot avg(duration) on service by host
```

`pivot` accepts exactly one aggregate function.

### sample

```text
sample <n>%
sample <n>
```

| Form | Range | Method |
| --- | --- | --- |
| `sample <n>%` | 1 to 100 | Bernoulli sampling. Each row is included independently, so the output count is approximate. |
| `sample <n>` | 1 or more | Reservoir sampling for a fixed target count, capped by available rows. |

```
# about a tenth of the rows
sample 10%
# up to 1000 rows
sample 1000
```

`sample` has no seed parameter and no guaranteed ordering, so repeated runs can return different rows. Stage order matters: filtering before sampling and sampling before filtering produce different populations. Place `sort` after `sample` if you need deterministic ordering.

### eventstats

```text
eventstats <agg> as <name>[, <agg> as <name> ...] [by <field>[, <field> ...]]
```

```
# a total on every row
* | eventstats count() as total
# compare a row against its group
* | eventstats max(duration) as host_max by host | where duration > host_max / 2
```

`eventstats` preserves all input rows and attaches aggregate columns computed over the whole result set (without `by`) or per group (with `by`).

- Every aggregate requires an explicit `as <name>` alias.
- Aliases cannot collide with each other or with `by` keys (after ASCII case folding). An alias matching a non-key input column overwrites it.
- `dc`, `distinct_count`, `values`, and `list` are not supported in `eventstats`.

### from saved

```text
from saved <name> [run=latest|all|<id>]
```

| Argument | Required | Meaning |
| --- | --- | --- |
| `<name>` | Yes | Bare name or double-quoted string (never backtick-quoted). |
| `run=latest` | No | Most recent successful run (default). |
| `run=all` | No | All successful runs that have a stored Parquet result. |
| `run=<id>` | No | Specific successful run ID owned by the caller. |

```
# the newest run
| from saved daily_errors
# every run, tagged by run
| from saved daily_errors run=all | stats sum(count) by _run_id
```

`from saved` must be the first pipe stage. It reads materialized Parquet report results without re-executing the saved query, resolving `<name>` among the caller's saved queries.

- `run=latest` does not fall back to an older run if the newest run has no Parquet result.
- `run=all` appends `_run_id` and `_run_time` (run start time), skips runs without a Parquet result, and returns not found if none qualify. Zero-row runs have Parquet results and are included (contributing zero rows).
- `run=<id>` verifies caller ownership of the run ID without requiring it to belong to `<name>`, so choose an ID from that query's run list. Missing, unowned, or failed runs are rejected.
- A zero-row run yields an empty typed table (so `stats count()` returns `0`). A run whose source matched no files yields an empty table with no columns (so `stats count()` also returns `0`).
- Runs without Parquet output (due to a `mixed` column, integers spanning negative and `> i64::MAX`, or a Parquet write failure) return a conflict error identifying the run. Fetch those runs via the report-result API instead.
- Corrupt success metadata fails with an error rather than returning empty rows.
- Downstream stages start with no catalog pins because report columns can hold computed values.

See [scheduled reports](/architecture/reports-telemetry/#scheduled-reports) for windowing and stored-result behavior.

### Output names must be unique

Aggregating stages emit a fixed column set: grouping keys, `_time` for `timechart`, `count` for `top` and `rare`, and one column per aggregate. Unaliased aggregates use default names (`count`, `avg_duration`, `dc_host`), taking the innermost field name for computed arguments (`avg(tonumber(rssi) * -1)` defaults to `avg_rssi`).

If two columns in one stage resolve to the same name (after ASCII case folding), validation fails before execution in every lane and identifies both producers:

```
# the group key `count` and the aggregate count()
| stats count() by count
# `n` and `N` are one name: names fold
| stats count() as n, sum(x) as N
# the bucket is always `_time`
| timechart span=1h count() by _time
# `top` mints its own `count` column
| top 5 count
```

Resolve collisions with `as` (for example, `| stats count() as hits by count`). Because `top` and `rare` do not accept `as`, rewrite them as `| stats count() as hits by count | sort -hits | head 5`. In-memory lanes reject unaliased aggregates over computed arguments outright.

## Expressions

Expressions are used in `where`, `let`, and aggregation arguments:

| Kind | Examples |
| --- | --- |
| Literals | `42`, `1.5`, `"string"`, `true`, `false`, `null` |
| Field references | `host`, `host.name`, `@timestamp`, `` `request id` `` |
| Arithmetic | `+`, `-`, `*`, `/`, `%`, unary `-` |
| Comparison | `==`, `!=`, `>`, `>=`, `<`, `<=` |
| Logical | `and`, `or`, `not`, also written `AND`, `OR`, `NOT` |
| Pattern | `matches`, `like`, `ilike` |
| Membership | `x in (1, 2, 3)` |
| Grouping | `(count + 1) * 2` |

Operator precedence from lowest to highest: `or`, `and`, `not`, comparisons and pattern operators, `+` and `-`, `*`, `/`, and `%`, and unary `-`.

`and`, `or`, and `not` work in all-lowercase or all-uppercase only (mixed case such as `And` is not an operator). The formatter outputs lowercase.

`matches` accepts a `/regex/` or double-quoted string on the right, while `like` and `ilike` accept a double-quoted SQL pattern (`%` for any sequence, `_` for one character). The right operand must always be literal text (so `where "x" matches f` is a parse error) and obeys [Pattern limits](#pattern-limits).

### Expression and search depth limits

- **Syntax nesting (max 16).** Parenthesized sub-expressions, function call argument lists, and `in (...)` lists each add one nesting level (`abs((a + b) * 2)` is 2 levels). Deeper nesting fails to parse.
- **Parsed tree depth (max 64).** One expression and the search stage can each reach at most 64 levels. In expressions, each operator, `not`, unary `-`, scalar function call, and `in` list adds a level (parentheses add none, and aggregate calls add none, though their arguments count as separate expressions). Thus `a == 1 or a == 2 or a == 3` is 3 levels deep. In the search stage, each `NOT` and parenthesized group adds a level, while top-level `OR` adds none. Deeper trees fail with:

```text
expression is deeper than 64 levels
search is deeper than 64 levels
```

- **Raw bracket and `NOT` cap (max 512).** Before full parsing, raw queries with more than 512 nested brackets or `NOT` tokens fail with the search depth error (even inside quotes, comments, or pipe stages). Because this pre-scan reads raw text, a bracket pair containing `"`, `/`, a backtick, or `#` stays counted as open, so 513 sibling groups like `(host="web-1" path=/api)` joined by `OR` fail while 512 succeed.

Use `field in (…)` for long equality lists (one level regardless of length) and split long `and` chains across multiple `| where` stages:

```
* | where status in (500, 502, 503, 504)
* | where status >= 500 | where host == "web-1" | where bytes > 0
```

## Aggregation functions

| Function | Result |
| --- | --- |
| `count()` | Row count. |
| `count(field)` | Non-null value count. |
| `avg(field)` | Arithmetic mean. |
| `sum(field)` | Sum of values. |
| `min(field)`, `max(field)` | Minimum and maximum values. |
| `dc(field)`, `distinct_count(field)` | Distinct non-null count. |
| `p50(field)`, `p90(field)`, `p95(field)`, `p99(field)` | Percentiles. |
| `median(field)` | Median value. |
| `stddev(field)` | Standard deviation. |
| `first(field)`, `last(field)` | First and last values. |
| `values(field)`, `list(field)` | List of distinct values. |

Aggregation functions are allowed only in aggregation slots (`stats`, `timechart`, `eventstats`, and `pivot`), enforced identically across all lanes before execution:

- Using an aggregate anywhere inside `where` or `let` fails (`| where count(x) > 1` returns `count() is an aggregation; use it in stats, timechart, eventstats or pivot`), even when wrapped in a scalar call (`| where lower(count(x)) == "a"`).
- Nesting aggregates fails (`| stats sum(count(x))` returns `count() cannot be nested inside sum()`).
- Wrapping an aggregate in a scalar function inside an aggregation slot works in batch SQL (`| stats coalesce(sum(x), 0)`), while live tail and `extract kv` reject scalar heads such as `| stats lower(x)` or `| stats coalesce(sum(x), 0)` (see [Batch and streaming differences](#batch-and-streaming-differences)).
- A bare field named `count` is not a function call (`| where count == 1` reads the column).

## Scalar functions

Scalar functions run in `let`, `eval`, and `where` expressions.

### String functions

| Function | Result |
| --- | --- |
| `lower(x)`, `upper(x)` | Lowercase or uppercase string. |
| `length(x)`, `len(x)` | String length in characters. |
| `trim(x)`, `ltrim(x)`, `rtrim(x)` | Trim whitespace from both ends, left, or right. |
| `replace(x, old, new)` | Literal substring replacement (`old` is never a regex). |
| `substr(x, start[, len])` | 1-based character substring. Negative `start` counts from the end, and negative `len` selects leftward. |
| `concat(a, b, ...)` | Concatenate one or more values. |
| `contains(x, part)` | `true` if `part` occurs in `x`. |
| `startswith(x, prefix)`, `endswith(x, suffix)` | Prefix or suffix test. |
| `split(x, delimiter, index)` | 0-indexed split element. `index` must be an integer literal. |

### Numeric functions

| Function | Result |
| --- | --- |
| `abs(x)` | Absolute value. |
| `ceil(x)`, `ceiling(x)` | Round up. Always returns `DOUBLE` (`ceil(5)` is `5.0`). |
| `floor(x)` | Round down. Always returns `DOUBLE`. |
| `round(x[, n])` | Round to `n` decimal places (`n` must be an integer literal). Integers stay integral (`round(5)` is `5`), and floats stay float (`round(1.5)` is `2.0`). |

### Conditional and type functions

| Function | Result |
| --- | --- |
| `if(cond, then, else)` | Ternary conditional. See [Conditions](#conditions). |
| `case(cond, then[, cond, then ...][, else])` | Value of the first true arm, or the trailing odd argument as default. |
| `isnull(x)`, `isnotnull(x)` | Null checks. |
| `coalesce(a, b, ...)` | First non-null argument. |
| `typeof(x)` | Type name of the evaluated value (`"BIGINT"`, `"DOUBLE"`, `"VARCHAR"`, `"TIMESTAMP"`, and others). |
| `now()` | Query timestamp as timezone-naive UTC microseconds. See [`now()` and the unit of output](#now-and-the-unit-of-output). |
| `tonumber(x)` | Cast to `DOUBLE` (`TRY_CAST AS DOUBLE`), returning `null` on failure. Booleans become `1.0` or `0.0`. |
| `tostring(x)` | Cast to string, returning `null` for null or array input. |
| `sev(x[, dialect])` | OTel `SeverityNumber`, or `null` if unmappable. `dialect` is `"otel"` or `"syslog"`. See [Reading any field as a severity](#reading-any-field-as-a-severity-sev). |

#### Conditions

`if()` and `case()` cast their condition to `BOOLEAN` using DuckDB rules rather than general truthiness:

| Condition value | Reading |
| --- | --- |
| Boolean | Used directly. |
| SQL `null` | Selects the else branch. |
| Number | `true` if non-zero (`0` and `-0.0` are `false`, and `NaN` is `true`). |
| Recognized string | Case-insensitive `true`, `t`, `yes`, `y`, `1` (`true`) or `false`, `f`, `no`, `n`, `0` (`false`). |
| Other strings | Unreadable (including `"nonempty"` and untrimmed `" true "`). |
| Timestamp or list | Unreadable (no boolean cast). |

Unreadable conditions follow the same lane split as [arithmetic overflow](#arithmetic): batch SQL fails the query (`Could not convert string 'nonempty' to BOOL` or `Unimplemented type for cast`), while the streaming lane returns `null` for the call (`if("nonempty", 1, 2)` yields `null`).

`case()` evaluates arms sequentially and short-circuits on the first match, ignoring later unreadable conditions. An unreadable condition evaluated before a match fails the entire call in that lane's manner.

By contrast, `and`, `or`, `not`, and streaming `where` predicates use permissive truthiness: `null`, `false`, `0`, `""`, and empty lists are false, and all other values are true.

#### typeof and large integers

`typeof` returns the runtime type evaluated by the expression. Incoming integers larger than `i64::MAX` read as `DOUBLE` (`typeof(request_id)` returns `"DOUBLE"`), while retaining exact digits on the wire, in `dedup` keys, and in `stats ... by` groups.

#### now() and the unit of output

`now()` samples once per unit of output rather than once per call site, so two `now()` calls in one statement always agree and `typeof(now())` is always `"TIMESTAMP"` (never `"TIMESTAMP WITH TIME ZONE"`):

| Lane | Sampling unit |
| --- | --- |
| Batch (`trawl query`, `/api/v1/query`, `/api/v1/export`) | Once per logical query invocation (shared across retries, cold-start hot fallback, and the `extract kv` batch tail). |
| Live pass-through (SSE without aggregation) | Once per processed event, advancing across successive rows (`last=`, `earliest=`, and `latest=` use the same per-event instant). |
| Aggregate streams (SSE with `stats`, `timechart`, `top`, or `rare`) | Pre-aggregation stages use per-event time, while every row in an emitted snapshot shares one snapshot instant. |

- In batch queries, `last=` uses DuckDB's statement clock independently of `now()`, so the two clocks can drift apart.
- Wall-clock reads are not monotonic, so an NTP step backward can place a later event's `now()` earlier than a prior event's.
- Reconnecting SSE starts a fresh subscription clock.
- `strftime(now(), ...)` and `tostring(now())` return strings, which are never converted to your display timezone.

### JSON functions

`trawld` serializes nested JSON objects and arrays as `VARCHAR` JSON text at ingest (never as DuckDB `STRUCT`s), so bare text searches match inside both the column and `_raw`.

| Function | Result |
| --- | --- |
| `json_extract_string(x, path)`, `json(x, path)` | Value at `path`. Strings are unquoted (`"x"` becomes `x`), JSON `null` becomes SQL `null`, and other types return compact JSON text. |
| `json_extract(x, path)` | Raw JSON text at `path` (strings keep quotes, while primitives, objects, and arrays return compact JSON). |
| `json_valid(x)` | `true` if `x` parses as valid JSON. |
| `json_keys(x)` | Object key list, or `[]` if `x` is not a JSON object. |
| `json_array_length(x)` | Array length, or `0` if `x` is not a JSON array. |

Non-JSON strings (such as plain-text lines) yield `null` in every JSON function except `json_valid`, keeping the row intact. Missing keys and out-of-bounds indices also return `null`.

Batch SQL and the streaming lane use separate JSON parsers that differ on edge-case inputs: DuckDB accepts trailing commas (`[1,2,]`), `NaN`, `Infinity`, and out-of-range numbers (`1e999`), whereas the streaming lane treats them as invalid JSON (`json_keys("[1,2,]")` returns `[]` in batch and `null` in live). Duplicate object keys can resolve differently, `json_keys` ordering can differ, and non-string inputs cast to JSON in batch while returning `null` in live.

```
# reach into a stringified object
service=kubelet | eval pod = json_extract_string(k8s, "$.pod") | where isnotnull(pod)
```

#### JSON paths

The second argument to `json`, `json_extract_string`, and `json_extract` must be a string literal so it can be validated before execution. Fields, computed expressions, `null`, and numbers are rejected.

Both lanes evaluate these path forms identically:

| Form | Example | Reads |
| --- | --- | --- |
| `$` or `""` | `$` | Root document. |
| `.key` | `$.user-agent` | Object key without `.`, `[`, `]`, `"`, `\`, `*`, whitespace, or control characters. |
| `."key"` | `$."app.kubernetes.io/name"` | Quoted object key (`\"` and `\\` escapes only, double-escaped inside query strings as `"$.\"a.b\""`). |
| `[n]` | `$.items[0]` | 0-based array element. |
| `[-n]`, `[#-n]` | `$.hops[-1]` | Array element counted from the end (`[-1]` and `[#-1]` read the last element). |
| `/token/...` | `/a~1b/0` | RFC 6901 JSON Pointer (`~1` decodes `/`, `~0` decodes `~`). Plain decimal tokens index arrays. |
| Bare key | `level` | Single top-level object key. |

Steps chain arbitrarily (`$.m[0][1]`). Key steps read objects only and index steps read arrays only (`$[0]` on `{"0":1}` returns `null`). Array indices accept up to 19 digits (including leading zeros) up to `9223372036854775807`. A bare pointer `/` reads key `""`, not the root document.

Validation rejects all other paths with a specific diagnostic:

- **Malformed syntax:** `$[`, `$.k.`, `$x`, `$['k']`, `$[1:2]`, unterminated quotes, invalid escapes, control characters, and oversized indices.
- **Wildcards and recursive descent:** `$.*`, `$[*]`, `$..k`, `$."*"`, and bare `*` (these return lists in DuckDB, so use pointer `/*` to read a literal key named `*`).
- **Zero-from-end and past-end forms:** `[-0]`, `[#-0]`, and `[#]` (write `[0]` or `[#-1]` instead).
- **Ambiguous bare keys:** Bare keys containing `.`, `[`, `]`, quotes, `*`, or whitespace (write `$.a.b` for nested keys or `$."a.b"` for a dotted key).

```
# the last hop of an array, and a key with dots in its name
* | let last_hop = json(hops, "$[-1]"), app = json(labels, "$.\"app.kubernetes.io/name\"")
# refused: a path must be a string literal
* | let v = json(message, path_field)
```

For numbers between `1e16` and `1e20` or integers wider than 64 bits, the streaming lane formats from `f64` while batch SQL preserves source text (for example, `1e20` vs `100000000000000000000`). Numbers within standard bounds render identically across lanes.

## Date and time functions

Date and time functions operate on `TIMESTAMP` values. `_time` is canonicalized to UTC at ingest and stored as a timezone-naive `TIMESTAMP` (`12:00:00+05:30` becomes `06:30:00Z`). The bare `timestamp` field is a separate sender column with its own catalog pin. See [time derivation](/reference/events/#time-derivation) and [catalog conformance](/architecture/catalog/#write-time-conformance).

| Function | Result |
| --- | --- |
| `date_part(unit, ts)` | Calendar component as integer (or float for `epoch`). |
| `date_trunc(unit, ts)` | Period start as `TIMESTAMP`. |
| `date_diff(unit, start, end)` | Calendar-unit boundaries crossed (`end - start`). |
| `strftime(ts, fmt)` | Formatted timestamp string. |
| `strptime(str, fmt)` | Parsed `TIMESTAMP`, or `null` on failure. |

`strftime` takes `(timestamp, format)` in reverse of C `strftime`. `strptime` returns `null` rather than failing the query when a value does not match `fmt` in both lanes.

### The unit allowlist

`unit` must be a string literal from this table. Computed expressions and unlisted units fail before execution in every lane:

| Function | Allowed units |
| --- | --- |
| `date_part` | `year`, `quarter`, `month`, `week`, `day`, `hour`, `minute`, `second`, `dow`, `doy`, `epoch` |
| `date_trunc` | `year`, `quarter`, `month`, `week`, `day`, `hour`, `minute`, `second` |
| `date_diff` | `year`, `quarter`, `month`, `week`, `day`, `hour`, `minute`, `second` |

`dow` runs Sunday (`0`) through Saturday (`6`). `doy` runs `1` through `366`. `epoch` returns Unix seconds as a float. `date_trunc("week", ts)` truncates to Monday midnight (ISO 8601). `date_diff` counts calendar boundary crossings for every unit except `week`, where DuckDB divides whole days by 7 (truncating toward zero).

### Comparing a timestamp against text

Comparing a `TIMESTAMP` to a string casts the string to a timestamp using wall-clock components and discarding any offset (`'...T09:00:00+05:30'` reads as `09:00`).

Unparseable text evaluates to `null` with no lexical fallback (`t < "zzz"` is unknown, and malformed offsets like `+ab:cd` match nothing). The streaming lane accepts a strict subset of what DuckDB accepts, declining timezone names beyond `UTC` and years outside chrono's calendar range.

### Infinity timestamps

`infinity` and `-infinity` parse from text, sort below and above all finite timestamps, and render as their literal names via `tostring()`:

| Function | Result on `infinity` or `-infinity` |
| --- | --- |
| `date_part(unit, ts)` | `null` for all units including `epoch`. |
| `date_trunc(unit, ts)` | Same infinity value unchanged. |
| `date_diff(unit, a, b)` | `null` whenever either operand is infinite. |
| `strftime(ts, fmt)` | `"infinity"` or `"-infinity"` regardless of `fmt`. |

### Format codes

Standard C `strftime` codes (`%Y`, `%m`, `%d`, `%H`, `%M`, `%S`) behave identically across lanes. Invalid format codes (such as `%Q` or a trailing `%`) in a string literal fail before execution in every lane.

- `%Z`, `%z`, `%c`, `%x`, and `%X` depend on timezone or locale and can differ between lanes because streaming operates on timezone-naive timestamps. Use explicit numeric codes for portable formatting.
- `%f` formats 6-digit microseconds in both lanes (`...09:00:00.5` becomes `500000`, zero becomes `000000`, and `%%f` stays literal). On `strptime` input, batch SQL accepts any fractional length (`.5` is half a second), while streaming requires exactly 6 digits and returns `null` otherwise.

`strptime` fills omitted components from `1900-01-01 00:00:00` identically in both lanes: `%Y-%m-%d` yields midnight, `%H:%M:%S` uses `1900-01-01`, `%Y` yields `2023-01-01 00:00:00`, `%Y-%m` yields `2023-11-01 00:00:00`, `%m-%d` yields `1900-11-07 00:00:00`, and `%Y-%m-%d %H` zeros minutes and seconds.

Two `strptime` differences exist in the streaming lane: a standalone `%y` yields `null` (though `%y-%m-%d` resolves via chrono's pivot and matches batch SQL), and `%Z` and `%z` keep wall-clock time instead of normalizing to UTC.

## Limits

### Pattern limits

Every pattern in a query must be literal text. The right-hand side of `matches`, `like`, and `ilike` must be a `/regex/` or double-quoted string, never a field or computed expression. Computed operands return `a pattern must be literal text in the query, not a field or a computed value`, so `where m matches f` and `where m like lower("A%")` fail to parse.

#### Per-pattern checks

Every search-stage glob or `/regex/`, `matches`, `like`, or `ilike` operand, and `extract` body runs four checks in order (quoted `matches "re"` and `extract` bodies run the same checks as `/re/`):

| Order | Check | Limit and error |
| --- | --- | --- |
| 1 | Syntax | Regex bodies must parse. Invalid syntax returns `invalid regex: <detail>`. Globs, `like`, and `ilike` skip this check. |
| 2 | Length | At most 1,024 decoded bytes without delimiters (quoted strings decode escapes first, while `extract` bodies do not). Over the cap returns `regex pattern too long (N bytes, max 1024)` (or `like pattern`, `ilike pattern`, `glob pattern`). |
| 3 | Character classes | Regexes cannot nest classes (`[a[bc]]`) or use set operators (`&&`, `--`, `~~`), which DuckDB treats as literal characters. Fails with `nested character classes and the class set operators &&, -- and ~~ are not supported`. Write flat classes (`[abc]`, `[a-df-z]`), escaped chars (`[a\&b]`), or POSIX classes (`[[:alpha:]]`). Globs, `like`, and `ilike` skip this check. |
| 4 | Repeat budget | At most 64 expanded positions. Over the cap returns `pattern repeats too much (N positions, max 64)`. |

How positions are counted for the 64-position repeat budget:

- **1 position each:** Every character, character class, `.`, anchor (`^`, `$`, `\A`, `\z`), word boundary (`\b`, `\B`, and variants), capture group (named or unnamed), and `|`. Empty alternation branches and empty repeated groups count as 1 (`a|b` is 3, and `(?:a|)` is 3).
- **Quantifiers:** Counted repeats multiply inner positions by the upper bound, while `+` and `*` multiply by lower bound plus 1. Every quantifier also adds at least 1 position (`x?`, `x*`, and `x{1}` are each 2 positions), and each nested quantifier adds 1.
- **0 positions:** Flags like `(?i)`, non-capturing `(?:…)` wrappers themselves, and `(?x)` whitespace and comments.

For example, `\w{20}` is 20 positions, `[0-9a-f]{64}` is 64, and `\w+` is 2, whereas `[A-Za-z]{1000}` and 65-character literals are rejected. Prefer `+` or `*` over large bounded repeats, use `(?:…)` for non-capturing groups, and use `contains(field, "text")` for long plain-text matches (no position cap).

Globs, `like`, and `ilike` are checked using their translated regex (with length measured on the original operand). Because the translated regex adds start and end anchors (2 positions), `like` and `ilike` hold at most 62 literal characters. Globs count bytes (so `é` is 2 positions) and treat `[…]` as 1 position regardless of size. Each `%` (or glob `*`) translates to `.*` (2 positions), reducing remaining capacity by 1 character each.

#### Query-wide and batch SQL pattern caps

After parsing succeeds, `trawld` checks three query-wide caps and one batch SQL binding cap:

| Cap | Limit | Details and error |
| --- | --- | --- |
| Pattern count | 256 patterns | Counts each search glob or regex (including list elements), `matches`, `like`, `ilike`, and each named `extract` capture group (1 if none). Exact and quoted search terms charge 0. Fails with `too many patterns (N globs and regexes, max 256)`. |
| Translation budget | 16,777,216 units | Summed across every pattern occurrence (duplicates count twice). Large Unicode classes (`\p{…}`, `\w`, `\d`), wide ranges, and `(?i)` folding cost the most, while ASCII and plain text cost little. Fails with `the query's patterns cost too much to translate (N units, max 16777216)`. |
| Compiled size (live/kv) | 1 MiB per regex | Checked against Trawl's regex engine as written (where `\w`, `\d`, and `\pL` are Unicode classes). Fails with `regex pattern too large once compiled (max 1 MiB)`. |
| Compiled size (batch) | 512 KiB per regex | Checked against DuckDB's engine with ASCII `\w`, `\d`, `\s`, `\b`, and `\B` (applies to regexes only, not globs, `like`, or `ilike`). Fails with `regex pattern too large for the batch engine once compiled (max 512 KiB)`. |
| Batch SQL bindings | 256 params / 256 KiB | Checked during SQL emission across all bound copies (same-stage aliases, `pivot` expansions, and generated SQL). Applies to `matches`, search regexes, and named `extract` groups (not globs, `like`, or `ilike`). Fails with `unsupported operation: the query binds N regex patterns of B bytes in all, counting each copy a same-stage alias or a pivot makes, over the limit of 256 patterns or 262144 bytes`. |

Counted repeats compile their character class once per count: `\w{20}` fits both compiled caps, `\w{3,30}` exceeds 1 MiB, and `\pL{12}` fits while `\pL{13}` exceeds 512 KiB. Use `\w+`, `\pL+`, or ASCII classes such as `[A-Za-z0-9_]{3,30}` instead. Once any regex exceeds either compiled cap, compilation stops immediately.

### Query limits

Three fixed, non-configurable limits are enforced before execution identically across every lane:

| Limit | Value | Counted over |
| --- | --- | --- |
| Pipeline stages | 128 | Every pipe stage, including `from saved` and stages after `extract kv`. The search stage does not count. |
| Alias expansion | 512 | Entire query. |
| Fields in one `sort` or `dedup` | 64 | Each `sort` or named `dedup` stage, counting duplicate names. |

Alias expansion measures references to an earlier output within the same stage, because SQL inlines that earlier expression at every reference site:

- Expressions that never reference an earlier same-stage output score `0`, regardless of size (including 500-item `in (...)` lists and long multi-stage pipelines).
- Each reuse of a same-stage output adds the copied expression's node count minus 1 (`base = status + 1` has 3 nodes, so each `xN = base + N` adds 2, allowing 256 such outputs at score 512).
- Generated SQL can multiply references too: `sev(x) in (1,3,5,7,9,11,13,15,17,19,21,23)` expands `sev(x)` 12 times (once per contiguous severity range).

The pipeline-stage cap checks first, followed by the first stage exceeding another cap. Refusals identify the offending stage (and output name for alias expansion):

```text
pipeline stage 1 (`let`) goes over this query's alias-expansion budget of
512 at the output `a7`: an output naming an earlier output of the same
stage is written into it once for every place it is named, so the work
multiplies — split the dependent assignments across separate `| let`
stages, so each one reads a finished column

this query has 129 pipeline stages, over the limit of 128; shorten the
pipeline, or save part of it and read it back with `from saved`

pipeline stage 2 (`dedup`) names 65 fields, over the limit of 64 for one
`sort` or `dedup` stage
```

Splitting dependent assignments across separate `| let` stages incurs zero alias expansion:

```text
| let a0 = status + status | let a1 = a0 + a0 | let a2 = a1 + a1
```

For `stats`, `timechart`, and `eventstats`, give each output an independent expression and compute combined metrics in a following `| let` stage. Splitting does not guarantee materialization, so DuckDB can still evaluate an expression more than once.

## Batch and streaming differences

Four execution lanes run queries: batch SQL, live stream (SSE), the `extract kv` batch tail, and embedded `--data`. Comparison semantics are identical across all four, while stage support differs:

| Stage | Live stream | `extract kv` batch tail |
| --- | --- | --- |
| `where`, `let`, `table`, `fields`, `drop`, `rename`, `limit`, `head`, `extract` | Supported | Supported |
| `dedup` | Supported (keeps first row per key, up to 10,000 keys). | Supported in written order (exact, keeps latest `_time` per key). |
| `tail` | Supported | Rejected: `tail is not supported after extract kv; use sort and head instead` |
| `stats`, `top`, `rare` | One aggregation stage per query. | One aggregation stage after `extract kv`. |
| `timechart` | One aggregation stage per query (`on` non-`_time` rejected). | One aggregation stage after `extract kv` (`on` non-`_time` rejected). |
| `sort` | Rejected: `contradicts real-time arrival order` | Supported in written order. |
| `pivot` | Rejected: `dynamic column structure breaks progressive rendering` | Rejected |
| `sample` | Rejected: `statistical sampling requires the full dataset` | Rejected |
| `eventstats` | Rejected: `window functions require the full dataset` | Rejected |
| `from saved` | Rejected: `saved query sources are not supported in streaming mode` | Rejected |

Lane-specific behavior:

- **Ordered `extract kv` tail.** Stages after `extract kv` execute in written order. `sort` and `dedup` buffer all input before emitting rows, so `extract kv | sort -bytes | head 2` returns the two largest rows.
- **Single aggregation cap.** Live streams and stages after `extract kv` allow at most one aggregation stage. A second fails with `only one aggregation stage is supported in streaming mode`, even with a `sort` in between.
- **No scalar heads in aggregation slots.** Live streams and `extract kv` reject scalar expressions as aggregation heads: `stats lower(x)` fails with `lower() is not an aggregate; a scalar head in an aggregation slot runs only in SQL`, and `stats coalesce(sum(x), 0)` is rejected there as well (both run in batch SQL).
- **Empty `\B` matches on multi-byte UTF-8.** Regexes that match empty strings on `\B` (such as `/\B/` or `/x*\B/`) can differ when a multi-byte character appears between ASCII word characters (`xéy`): batch SQL matches between UTF-8 bytes, while live tail and `extract kv` skip internal byte positions and search forward (so `"(?:\B|(?P<n>y))"` can capture `y` in live tail while capturing nothing in batch).
- **Per-value errors.** Where batch SQL fails on per-value errors (integer overflow or unreadable `if()` or `case()` conditions), live tail returns `null` so a single event never terminates the stream.
- **Embedded `--data`.** Without a field catalog, comparisons are literal-driven except that the `extract kv` tail compares `TIMESTAMP` columns as instants. `sev()` still types its output as `SEVERITY`.

## Examples

```
# errors in the last hour, by service
_severity>=error last=1h | stats count() by service | sort -count
# slow requests by endpoint
status=200 last=24h | where duration > 1000 | stats avg(duration) by uri | sort -avg_duration | head 10
# 4xx and 5xx rates by host
status>=400 last=2h | stats count() by host, status | where count > 10
# extract IP addresses and count them
"connection from" | rex "(?P<ip>\d+\.\d+\.\d+\.\d+)" from message | stats count() by ip | sort -count
# a time series of the error rate
_severity>=error | timechart span=5m count() by service
# collapse flapping alerts
service=monitoring | dedup host, alert_name
# status codes as columns, hosts as rows
last=1h | pivot count() on status by host
# a computed field with null handling
* | eval msg_len = if(isnotnull(message), length(message), 0) | fields host, msg_len | head 10
# distinct values per group
* | stats values(_severity), first(message) by service | head 10
```
