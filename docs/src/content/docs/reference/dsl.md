---
title: Query Language (DSL)
description: Look up the exact syntax and evaluation rules of trawl's pipeline query language.
---

A trawl query is a search stage followed by pipe stages. The search stage selects events. Each `|` passes rows to the next stage.

The [event reference](/reference/events/) defines the input fields. [Query execution](/architecture/query-execution/) describes how the lanes run a query.

## Query structure

```text
[search stage] | [pipe stage] | [pipe stage] ...
```

The search stage is optional, so a query may start with its first pipe stage. Whitespace between search tokens is an implicit AND.

- A query may be 65536 bytes long. A longer one returns `query too long (N bytes, max 65536)`.
- One parse reports at most 8 errors, and the last message carries `(N earlier errors omitted)`.
- A `/pattern/` filter value holds at least one character and cannot contain `/`.
- Globs, regexes, `like` and `ilike` patterns have the limits in [Pattern limits](#pattern-limits).

### Pattern limits

A pattern is literal text in the query. The right side of `matches`, `like` and `ilike` is a `/regex/` or a quoted string, never a field, a function call or any other computed value. A computed operand returns `a pattern must be literal text in the query, not a field or a computed value`, so `where m matches f` and `where m like lower("A%")` are parse errors.

Each pattern is checked where it is written: a search-stage glob or `/regex/`, a `matches`, `like` or `ilike` operand, and an `extract` body. A quoted `matches "re"` body and an `extract` body take the same checks as a `/re/` body. The checks run in this order, and the first one that fails is the error:

1. Syntax. A regex body that does not parse returns `invalid regex: <detail>`. A glob, `like` or `ilike` operand has no syntax check of its own.
2. Length. The pattern may be 1024 bytes long, counted after the DSL decodes it and without its delimiters. A quoted string decodes its escapes first, and an `extract` string decodes nothing. A longer pattern returns `regex pattern too long (N bytes, max 1024)`, and `like pattern`, `ilike pattern` or `glob pattern` for those kinds.
3. The class rule. A regex body may not nest a class in a class, as in `[a[bc]]`, or use the class set operators `&&`, `--` and `~~`. The batch engine reads each of them as plain characters, so the same body would match different text there. Either returns `nested character classes and the class set operators &&, -- and ~~ are not supported`. Write the class flat, as `[abc]` or `[a-df-z]`. An escaped `[`, `]`, `&`, `-` or `~`, as in `[a\&b]`, and a POSIX class such as `[[:alpha:]]` are allowed. A glob, `like` or `ilike` operand has no class rule, because the batch engine never reads one as a regex.
4. The repeat budget. One pattern may expand to 64 positions. Each character, class or `.` is one position. So is each anchor (`^`, `$`, `\A`, `\z`), each word boundary (`\b`, `\B` and their other forms), each capture group, named or not, and each `|`. An alternation branch or a repeated group that holds no position counts one, so `a|b` is three positions and `(?:a|)` is three. A counted repeat multiplies the positions inside it by its upper bound, and `+` and `*` multiply them by their lower bound plus one. Every repeat also counts at least one more than it holds, so `x?`, `x*` and `x{1}` are two positions, and each repeat nested around another adds one. Flags such as `(?i)`, a `(?:…)` group itself, and `(?x)` whitespace and comments count nothing. So `\w{20}` is 20 positions, `[0-9a-f]{64}` is 64 and `\w+` is 2, and `[A-Za-z]{1000}` and a 65-character literal are refused. Over the budget returns `pattern repeats too much (N positions, max 64)`. Write `+` or `*` for a long run, and `(?:…)` for a group you do not need to capture. To match long plain text, use `contains(field, "text")`, which has no position limit.

A glob, `like` or `ilike` pattern takes the repeat budget and the checks below on the regex it stands for. Its length is the operand's. That regex is anchored at both ends, and the two anchors are positions. Every character of a `like` or `ilike` operand is a position too, so one holds at most 62 characters. A glob counts bytes, not characters: each byte it matches as itself is a position, so `é` is two. A `%`, or a glob's `*`, stands for `.*`, which is two positions, so an operand holds one character fewer for each. A glob's `[…]` class is one position however many characters it lists.

Once the whole query parses, three checks cover the query:

1. The pattern cap. A query may charge 256 patterns. Each search-stage glob or regex charges one, and so does each list element that is one. Each `matches`, `like` and `ilike` charges one. An `extract` charges one for each named group, and one when it names none. Exact and quoted search values charge nothing. More returns `too many patterns (N globs and regexes, max 256)`.
2. The translation budget. Turning the query's patterns into matchers may cost 16777216 units, summed over every pattern in the query. A pattern written twice is charged twice. Large Unicode classes such as `\p{…}`, `\w` and `\d`, wide ranges, and case folding under `(?i)` cost the most, and ASCII classes and plain text cost little. Over the budget returns `the query's patterns cost too much to translate (N units, max 16777216)` at the first pattern that crosses it.
3. The compiled size. Each regex may compile to 1 MiB in trawl's own engine, which runs live queries and the `extract kv` tail. A larger one returns `regex pattern too large once compiled (max 1 MiB)`. A regex body is also compiled as the batch engine reads it, and that program may take 512 KiB. A larger one returns `regex pattern too large for the batch engine once compiled (max 512 KiB)`. A glob, `like` or `ilike` operand never reaches the batch engine's regex, so only the first limit applies to it. A counted repeat compiles its class once per count. The 1 MiB check reads the body as written, where `\w`, `\d` and `\pL` are large Unicode classes. Every lane runs `\w`, `\d`, `\s`, `\b` and `\B` as ASCII, so the 512 KiB check reads them that way, and `\pL` is large in both. So `\w{20}` fits both limits, `\w{3,30}` is over 1 MiB, and `\pL{12}` fits while `\pL{13}` is over 512 KiB. Write `\w+` or `\pL+`, or an ASCII class such as `[A-Za-z0-9_]{3,30}`. After the first regex that compiles too large for either limit, the rest of the query's regexes are not built.

The batch lane has one more limit, checked as the SQL is written. One statement may bind 256 regex parameters and 256 KiB of regex text. The count includes every copy the database binds. A reference to an earlier output of the same stage copies that output's expression with its regexes. A `pivot` binds its aggregate once for each pivot value, and once more when a later stage reads a column the pivot may not make, such as one of its value columns. Trawl's generated SQL can repeat an expression too (see [Query limits](#query-limits)). `matches`, search-stage regexes and each named `extract` group bind a regex parameter. Globs, `like` and `ilike` do not. Over the limit returns `unsupported operation: the query binds N regex patterns of B bytes in all, counting each copy a same-stage alias or a pivot makes, over the limit of 256 patterns or 262144 bytes`.

### Quoted strings

A double-quoted string decodes five escapes:

| Escape | Decodes to |
| --- | --- |
| `\\` | One backslash. |
| `\"` | A double quote. |
| `\n` | A line feed. |
| `\t` | A tab. |
| `\r` | A carriage return. |

Any other backslash pair is a parse error over the backslash and the character after it. `\s` returns `unknown escape \s: a quoted string decodes only \\, \", \n, \t and \r`. Its hint names the three fixes: double the backslash, use a `/…/` regex in a regex position, or leave an `extract` or `rex` body as it is. A backslash at the end of the input returns `unterminated string literal`.

This holds for every ordinary quoted string: a quoted search term, a filter value or list element, an `earliest=` or `latest=` bound, a saved-query name, and a string in an expression or a function argument, including the right side of `matches`, `like` and `ilike`. Three positions decode nothing and take a backslash as written: a `/…/` regex, an `extract` or `rex` body, and the `sep=` value of `extract kv`.

So `* | where m matches "^\s+at "` is a parse error at `\s`. Write the pattern as a regex, or double the backslash:

```
# a regex takes backslashes as written
* | where m matches /^\s+at /
# a quoted pattern doubles them
* | where m matches "^\\s+at "
```

### Query advice

Advice is a note on a query that parses. It says that the text probably asks a different question than its author meant, and names the query that asks the other one. trawl-core computes it from the query text alone. Advice never makes a query invalid, never stops it from running, and never changes its results or exit code. A text with any parse error shows only its errors.

Two shapes in the search stage get advice:

- A negated term shaped like a field filter, such as `-service=coredns`. It is a text search. See [Text search](#text-search).
- A field name, then `in`, `not in` or `NOT in`, then a bracketed group, such as `event_type in (a, b)`. The search stage has no `in (…)`. See [Field filters](#field-filters).

A note names the field and prints the value as `…`. A query gets at most 8 notes, in source order. When there are more, each surface says how many it left out.

| Surface | Where advice shows |
| --- | --- |
| Web editor | A mark on the text, with a gutter marker named Query advice, and the first note on the line under the editor. The rest are behind that line's disclosure. |
| Terminal UI | A region under the draft, when the draft has no errors. |
| `trawl validate` and `trawl query` | Stderr, as `advice:` with a caret line and a `hint:` line. Stdout, the `valid` line, the exit code and exported files do not change. |
| MCP validate and execute | One hint line per note, `<message>; <hint>`, ahead of the other hints. A reply that is over its budget drops advice first. |

## Comments

`#` starts a comment that runs to the end of the line. `#` is the only comment character.

A comment opens at the start of the input, or directly after a space, tab, carriage return, or newline. Other Unicode whitespace separates two tokens without opening a comment, so `foo`, a no-break space and `# note` is one token carrying a `#`.

```
# find the noisy services
_severity>=error last=1h    # only the last hour
| stats count() by service
| where count > 10
```

Format removes comments. It rewrites the query from its parsed form, which holds no comments, and prints the time keywords first. This applies to the web editor's **Format** button, to Ctrl+F in the terminal UI, which also formats before every run, and to the `formatted` text that `/api/v1/validate` returns. When Format cannot write text that reads back as the same query, it refuses with the reason and leaves your text as typed.

To carry a `#` in a value or a name, quote it. A double-quoted value, a backtick-quoted name and a regex body all carry it verbatim. `//` is not a comment opener, so a value carries it unquoted.

| Query | Result |
| --- | --- |
| `a=1 # note` | The filter `a=1`, plus a comment. |
| `a=1# note` | Parse error: `'#' inside an unquoted value` |
| `color=#ff0000` | Parse error: `'#' inside an unquoted value` |
| `foo#bar` | Parse error: `'#' inside an unquoted token` |
| `count(),# x` | Parse error: `'#' inside an unquoted token` |
| `-foo#bar` | Parse error: `'#' inside a negated search term` |
| `co#unt()` as a stage name | Parse error: `'#' inside a pipe stage name` |
| `//cdn.example.com` | Parse error: ``'//' does not start a comment — '#' is the comment character`` |
| `-//cdn.example.com` | An ordinary negated search term. |
| `host="a#b"` | The value `a#b`. |
| `` `a#b`=1 `` | A filter on the field `a#b`. |
| `message=/a#b/` | A regex containing `#`. |
| `url=https://example.com/x` | The value `https://example.com/x`. |
| `path=/api//v1` | The value `/api//v1`. |

Each error carries a hint, and the hint spells a concrete rewrite only where the production that failed held the exact text. Every hint ends with `put whitespace before the '#' to start a comment`.

- Unquoted search term: `quote it ("foo#bar") to search for it, or ...`
- Unquoted value: `quote the value ("#ff0000"), or ...`. A value holding `*` or `?` adds `to carry the '#' (a quoted value is never a pattern)`.
- Negated search term: `write it as NOT "foo#bar", or ...`
- Any other position, including a stage name: the whitespace advice alone, or ``put whitespace before the '#' to start a comment, or carry the '#' inside a quoted value ("…") or a backticked field name (`…`)``
- A bare term starting with `//`: `write '#' to start a comment, or quote the term to search for the slashes`

## Search stage

The search stage filters events before they enter the pipeline. Tokens separated by whitespace are AND-joined.

### Field filters

```text
<field><operator><value>
```

| Operator | Meaning |
| --- | --- |
| `=` | Equal, or membership when the value is a comma list. A glob or regex value matches the pattern. |
| `!=` | Not equal, or non-membership when the value is a comma list. A glob or regex value excludes the pattern: `host!=web*`, `msg!=/timeout/`. |
| `>` `>=` `<` `<=` | Ordered comparison. A glob or regex value is a parse error, so quote the value to compare it as text: `host<"a*"`. |

The value carries its kind, and the operator stays what you typed. An unquoted value holding `*` or `?` is a glob, a `/pattern/` value is a regex, and any other value is exact.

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

A quoted value is never a pattern, so `host="a*"` matches the text `a*`. Globs and regexes take `=` and `!=` only, and are case-sensitive.

A glob matches the whole value. It reads the value byte by byte, as the batch engine's `GLOB` does:

- `*` matches any run of bytes, including an empty run and line breaks.
- `?` matches one byte. A character outside ASCII is two to four bytes, so `é` needs `??` and `€` needs `???`.
- `[…]` matches one byte from a set. `[abc]` lists bytes and `[a-z]` is a range. A `]` right after the `[` is a member, so `[]a]` holds `]` and `a`. A character outside ASCII adds each of its bytes to the set, so `[é]` does not match `é`. Keep range ends ASCII: a range with an end outside ASCII compares bytes as the batch engine's platform does.
- `[!…]` matches one byte that is not in the set. `^` is a plain member, so `[^4]` matches `^` or `4`.
- Outside a class, `\` makes the next byte plain, so `\*` matches `*`. Inside a class, `\` is a plain member.
- A malformed glob matches no value. That is a class that does not close, as in `a[b*`, an empty `[]`, a class that holds no byte, as in `[z-a]*`, or a trailing `\`. So `host!=a[b*` matches every event.

A class alone does not make a value a glob. The value needs `*` or `?`, so `host=[ab]` is exact and matches the text `[ab]`.

A glob has no quoted form, so it cannot hold a character that ends or breaks a bare value: ASCII whitespace, `|`, `,`, `(`, `)`, a backtick, `#`, or a `"` at the start. Write the match as a `where` stage instead. `like` uses `%` for any run and `_` for one character, not one byte:

```
# a glob that would need a space
* | where host like "a b%"
```

A regex works too: `* | where host matches /^a b/`.

A value that opens with `"` must be a complete quoted string. `host="*` returns `a value that opens with '"' must be a complete quoted string`, with the hint `close the quote`. The same holds for a list element, as in `f=a,"b`.

A `/pattern/` value is a regex when its closing `/` is followed by ASCII whitespace, `|`, `)`, `(`, a backtick, `,`, or the end of the query. `(` and a backtick begin the next token, and `,` begins the next list element. A `"` right after the closing `/` is a parse error, and a `#` is the comment-opener error. After any other byte the whole run is an ordinary value, so `path=/api/*` is a glob and `path=/var/log` is exact. A regex body may hold spaces, `,` and `|`, but not `/` and not the two cuts below. A regex that fails a [pattern limit](#pattern-limits) is a parse error. Regexes take no flags: `/err.*/i` is a glob on that text. Write `(?i)` at the start of the body for a case-insensitive match. Case folding is what the translation budget prices most: `(?i)` over a large Unicode class such as `\p{…}` costs far more than over plain text or an ASCII class. `\d`, `\w`, `\s`, `\b` and `\B` use their ASCII definitions in every lane, and under `(?i)` a class folds as RE2 folds it, so `(?i)\w` matches the Kelvin sign (U+212A). `\p{Nd}` and `\pL` match Unicode decimal digits and letters.

```
# a regex that a group closes
(service=api OR message=/timeout|refused/)
# case-insensitive regex
message=/(?i)timeout/
# a regex body holding a space
message=/connection refused/
```

Two things cut a regex body, in a filter and after `matches` alike: a raw line break (`\n` or `\r`), and ASCII whitespace followed by `|`. Whitespace then `|` starts a new pipe stage wherever it appears, so a body cannot hold it. `msg=/err|warn/` is a regex, and so is `msg=/err| warn/`, because no whitespace comes before the `|`.

- A filter value whose body holds whitespace then `|` is not a regex. It is an ordinary value that ends at the whitespace, and the `|` starts the next stage, on one line or after a line break. So `path=/tmp* | where x / 2 == 1` is the glob `/tmp*` and then a `where` stage.
- If what follows that `|` does not parse as a stage, the query fails, and beside the first error it reports `a regex cannot hold '|' after whitespace, which starts a new pipe stage`, with the hint `drop the spaces or write \s`. `msg=/err | warn/` fails this way, because `warn/` is not a stage.
- A raw line break inside a body returns `a regex cannot hold a raw line break`, with the hint `write \n`. To match a line break, write `\n` in the body.
- After `matches`, either cut is a parse error with its own message and hint, so `| where m matches /a | b/` returns the `'|'` message.

```
# a glob, then a pipe stage
path=/tmp* | where x / 2 == 1
```

Comma lists take `=` and `!=` only, so an ordered spelling such as `f>=a,b` is a parse error. Each element keeps its own kind: `f=a,b*,/c/` is `f=a OR f=b* OR f=/c/`. `f!=a,b*,/c/` is `f!=a AND f!=b* AND f!=/c/` with the search-stage null rule on each term, so an event without `f` matches it. Quote an element to compare it as exact text: `f="b*",c`. The regex is read before the list is split, so `f=/a,b/` is one regex, not two elements.

The search stage has no `in (…)`. `event_type in (a, b)` parses, but as the text searches `event_type` and `in`, then a bracketed search group, and it gets [advice](#query-advice). `event_type NOT in (a, b)` reads the same way. Write a list as a comma list: `event_type=a,b` matches either value, and `event_type!=a,b` excludes both. `in (…)` is expression syntax, as in `| where event_type in ("a", "b")`. The expression grammar has no `not in` operator, so `not` goes before the comparison: `| where not event_type in ("a", "b")`.

A bare `*` term matches everything and emits no filter. A bare field name is `[A-Za-z_][A-Za-z0-9_]*` with `.` separating segments; `@name` and a backtick-quoted name are field names too.

#### Quoted list elements

Any element of a comma list may be quoted, in any position. The quotes are quoting, not data.

```
# the three values 200, 301, 404
status=200,"301",404
# a value with a space, beside a bare one
host="db host",web-01
# a value carrying a comment opener
tag="a#b",plain
```

Quoting is how a value the bare production cannot spell reaches a list: a space, a backtick, or a `#`. A list whose first element is quoted and whose rest is bare stays one list, so `a="x",y` is `a IN ("x","y")`.

#### Pinned comparison semantics

On a server, every stored field carries a type pin in the field catalog. The envelope columns pin on install, and a custom field pins at first typed sight. `host`, `service`, `env`, `message` and `_raw` hold VARCHAR pins. `_severity` holds a SEVERITY pin.

What is stored is the value's reading under the pin, when that reading is value-preserving. A cast that would alter the value shelves it instead: the column holds NULL, `trawl schema conflicts` records the disagreement, and the original text stays in `_raw`. Spelling drift is not alteration, so `"0404"` under a BIGINT pin stores as `404` while `"1.5"` shelves rather than rounding to `2`.

What matches is decided by the pin, not by the shape of the query literal. Batch SQL, live tail and the kv batch tail apply the same comparison and pattern rules. [Batch and streaming differences](#batch-and-streaming-differences) lists the per-value differences. The hot buffer conforms through the same expression compaction writes with. Embedded `--data` has no catalog and no pins, so every comparison there is literal-driven, except that the kv batch tail compares a TIMESTAMP column as an instant.

##### The numeric reading

Both VARCHAR-pinned numeric rules read the column and the literal through one `DECIMAL(38,6)` cast, which is exact for every 64-bit integer and out to 10^32.

| Text | Reading |
| --- | --- |
| `" 200"` | 200. ASCII whitespace at both ends is ignored. |
| `"200_000"` | 200000. `_` separates two digits. |
| `"0404"` | 404. |
| `"+5"`, `"1."`, `".5"`, `"1e3"`, `"1E-3"` | The number they spell. |
| `"nan"`, `"inf"`, `"infinity"` | No reading. |
| `"0x10"`, and any radix prefix | No reading. |
| `"1,000"`, and any grouped digits | No reading. |
| Empty or blank text | No reading. |
| A magnitude at or above 10^32 | No reading. |
| A fraction below 10^-6 | Quantized, rounded half away from zero, so two values a nanosecond apart compare equal. |

No reading means unknown, never a false match, and `NOT` cannot invert an unknown into a match.

##### The rules, per pin

The pattern target is what a glob or regex matches against.

| Pin | `=`, `!=`, `in` | Ordered comparison | Pattern target |
| --- | --- | --- | --- |
| None | Literal-driven. | Literal-driven. | The column. |
| VARCHAR | The exact text, or any spelling of the same number when the literal is numeric. | Numeric for a numeric literal, lexical otherwise. | The column. |
| BIGINT | The stored integer. | The stored integer. | The integer's text, such as `404`. |
| DOUBLE | The stored double. | The stored double. | DuckDB's double text, which always carries a fraction and takes a signed two-digit exponent outside 1e-4 to 1e16: `200.0`, `0.0`, `-3.0`, `1e-07`, `1.2345678901234568e+17`. |
| BOOLEAN | The stored boolean. | Not applicable. | `true` or `false`, lowercase. |
| TIMESTAMP | The stored instant. | The stored instant. | RFC 3339 UTC microseconds, with a `T` separator, six fractional digits and a trailing `Z`: `2026-01-15T09:00:00.000000Z`. |
| SEVERITY | The band containing the token. | The token's exact number. | The canonical OTel short name, such as `error2`. |

- On a VARCHAR pin, `status=200` finds `"200"`, `"0200"` and `"200.0"`, and not `"accepted"` or `"404"`; `status!=200` returns `"accepted"` and every other non-200 value. A literal the numeric space cannot read, such as `status=nan` or `id=1e40`, falls back to the text comparison alone.
- On a VARCHAR pin, `status>=400` matches `"404"` and `"500"`, while `"accepted"` is unknown, so `NOT status>=400` does not match it either. A literal with no reading matches nothing on either side.
- A BIGINT pin stores `"0404"`, `"4.0"`, `" 200"`, `"200_000"` and `"1e3"` as their integer, so `status=4*` finds 404 and `status=0*` does not. `"1.5"`, `"0x10"` and `"accepted"` shelve.
- A BOOLEAN pin keeps only the values the wire spelled `true` or `false`. `"TRUE"`, `"t"`, `"yes"` and `"1"` are inside DuckDB's cast but do not survive the round trip, so they shelve. `flag=/^true$/` matches a stored `true`, and `flag=TRUE*` matches nothing.
- A DOUBLE pin stores anything its cast reads, so it is the one pin with no round-trip guard. `dur=/^200$/` matches nothing while `dur=/^200\.0$/` matches.
- A TIMESTAMP pin applies an offset in the wire text, so `2026-01-15T09:00:00+05:30` stores and matches as `2026-01-15T03:30:00.000000Z`. Text without an offset reads as UTC, a bare date is midnight, and fractions truncate at six digits. The envelope's `_time` and `_ingested` are canonicalized at ingest, so this rule reaches only a custom timestamp-pinned field.
- A typed pin compares the conformed value, so a wire `1.5` under a BIGINT pin is shelved: `duration>1` does not match it, `NOT duration>1` does not either, and `duration!=2` does.
- A literal under a typed pin binds as it does on an unpinned field, and DuckDB reads it against the column's type. `flag=TRUE` and `flag=yes` both match a stored `true`, and an offset inside a timestamp literal is ignored where the same offset in a stored value is applied.
- A shelved value is a NULL column, which is unknown, not false.

#### Missing fields and nulls

A field an event does not carry is a NULL column, and a comparison against NULL is unknown: neither true nor false. Only a true row is returned. This holds in every lane, on pinned and unpinned fields alike.

| Spelling | Events missing the field | Emitted shape |
| --- | --- | --- |
| `f!=x` in the search stage | Match. | `("f" != ? OR "f" IS NULL)` |
| `f!=a*` in the search stage | Match. | `NOT COALESCE(<target> GLOB ?, FALSE)` |
| `f!=/re/` in the search stage | Match. | `NOT COALESCE(regexp_matches(<target>, ?), FALSE)` |
| `NOT f=x` in the search stage | Do not match. | `NOT ("f" = ?)` |
| `where f != x` in a pipe stage | Do not match. | `("f" != ?)` |

`<target>` is the pin's pattern target. `f!=a*` and `f!=/re/` are the complement of `f=a*` and `f=/re/`: every event matches exactly one of the pair, including an event missing `f` and an event whose value its pin shelved. So `f!=*` selects the events missing `f`. `NOT` keeps three-valued logic, so `NOT f=a,b*` does not match an event missing `f`, and `f!=a,b*` does.

A field the current stage's input does not carry reads as NULL. This holds when no source in the searched range carries the field, and when an earlier stage removed it: `table`, `fields`, `drop`, `stats`, `top`, `rare`, `timechart`, `pivot`, or the source of a `rename`. Every rule for a NULL value then applies:

- In the search stage, `f!=x`, `f!=*`, `f!=a*`, `f!=/re/` and `f!=a,b` match every event. Every other comparison on `f` is unknown, so it matches nothing.
- `OR` and `AND` keep three-valued logic, so an absent field never removes a sibling's matches: `host=web1 OR nosuch=x` returns the `web1` events.
- `where` stays strict: `where f != "x"` matches nothing, and `where isnull(f)` matches every row.
- `count(f)` and `dc(f)` are 0. `sum(f)`, `avg(f)`, `min(f)` and `max(f)` are NULL. A zero from `dc` does not tell an absent field from a field with no non-null values.
- `stats ... by f`, `top 10 f`, `rare 10 f`, `timechart ... by f` and `dedup f` put absent and explicit null in one null group. That group is apart from the empty string and from the text `null`.

A misspelled name reads as absent too: `levle=debug` returns nothing, and `levle!=debug` returns every event. No notice reports an absent name.

Reading a field never adds a column by itself. The output shape follows the stage:

| Stage | Output when the input lacks `f` |
| --- | --- |
| A filter or expression that reads `f` | No `f` column. `*` output is unchanged. |
| `table f`, `fields f` | An `f` column in the requested position, NULL in every row. |
| `let y = f`, `rename f as y` | A `y` column, NULL in every row. |
| `let y = <expr of f>`, regex `extract`, `eventstats` | The target is written, NULL where its source is absent. An expression result keeps its own type, so `sum(f)` is HUGEINT. |

An all-NULL column that copies an absent field is VARCHAR when the field is unpinned, and the pin's type when it is pinned. Query results, saved results and export agree on that type.

Four cases differ from the rule:

- Inside one `let`, an input column binds first and an earlier sibling target second. So when the input lacks `a`, `let a = 1, b = a` gives `b = 1`. When the input carries a null `a`, `b` is null. A field that recent events in the hot buffer have only ever sent as JSON `null`, with no pin and no stored column of that name, counts as absent in a query, so `b = 1` there, while live tail sees the null and gives `b` null.
- After `pivot`, a value column that a later stage reads and no event produced is an all-NULL column of the type the pivot's aggregate gives, such as BIGINT for `count()`, not VARCHAR. A pivot's columns come from the data. So in a `let` after `pivot`, a read of a name before the `let` assigns it reads the pivot's column of that name, or NULL when no event made one: `let web1 = web1 + 1` adds 1 to the `web1` count. A `let` there that reads a name both before and after assigning it is refused. Split it into two `let`s, ending the first with the assignment.
- `timechart on f count()` over an absent unpinned field is refused, because a NULL is not a timestamp. With a TIMESTAMP pin on `f`, the query runs and every event lands in the null bucket.
- `_time` and `_ingested` missing from a source is an error, never NULL. Every Trawl event carries both, so a source without them is foreign or broken. A stage that replaced the columns, such as `stats`, leaves `_time` absent like any other field.

On live tail, `f!=x` over a sparse custom field streams nearly everything, so pair it with `f=*` to require the field. To match events missing `f` plus events whose `f` is not `x`, write `f!=x`. The same holds for `NOT _severity=...` when an event has no derived severity. A repin does not change missing-field semantics.

Numeric-literal detection reads content, not quoting: `status>"400"` and `status>400` are the same query, and `where status == "400"` binds as `where status == 400`.

#### Pin-aware `| where` and `| let`

A bare field-vs-literal comparison inside `| where` or `| let` reads the same catalog pin the search stage reads, and applies the same rule table.

```
# DECIMAL(38,6) comparison on a VARCHAR pin
| where status > 400
# the stored text or its numeric reading
| where status == 200
# each element routes through the equality rule
| where status in (200, "accepted")
```

Three shapes are pin-aware: `where field <op> literal`, the reversed `where literal <op> field` (`400 < status` is `status > 400`), and `where field matches|like|ilike <pattern>`, where only the left operand is a subject.

Everything else stays literal-driven: field against field (`where a == b`), a function around the field (`where lower(status) == "a"`), arithmetic on the field (`where status * 2 > 400`), `where f == null`, and every comparison on an unpinned field.

Which pin applies follows the pipeline, not a flat name lookup.

| Stage | Effect on pins |
| --- | --- |
| `rename status as st` | `st` carries the pin, and `status` no longer resolves it. |
| `let s2 = status` | A bare alias copies the pin. |
| `let status = <expr>` | A computed value has no pin. |
| `stats ... by status` | Group keys keep their pins. Aggregate outputs, aliases and the `timechart` bucket are never pinned. |
| `extract <regex>` | Capture-group names lose their pins. |
| `extract kv` | Passes the scope through. A kv key that shadows a pinned field name is read under that pin. |
| `from saved` | No pins apply. |

Inside one `let`, a reference to a sibling target resolves the way the SQL does: an existing column of that name wins, so `let a = 1, b = a` gives `b` the original `a`, and only a name the row does not carry reads the sibling's fresh value, so `let ms = 1000, total = ms * 2` gives `total = 2000`. Pins stay pre-stage, so `let a = status, b = a` gives `b` no pin.

Timestamps in the kv batch tail compare as stored instants, in every mode. A column that the SQL step returns as a TIMESTAMP compares as an instant unless a pin for its name says otherwise. The result carries them in UTC, and the client shows every `timestamp` column in your display zone. `rename _time as t`, the bare alias `let t2 = _time`, and a function that returns a timestamp, such as `let d = date_trunc("day", _time)`, give `timestamp` columns, so they show in your zone. The tail reads a timestamp as UTC text with no offset, such as `2026-01-01 05:30:00`. An expression that passes that value through, such as `let t = coalesce(_time, x)`, gives a `string` column, and the client shows that text unchanged.

### The two namespaces

Bare names identify sender fields, with ASCII case folding and catalog conformance applied at ingest and storage. `env`, `service`, `host` and `message` have declared envelope roles. Other bare names, such as `level` and `timestamp`, are ordinary sender fields, and there are no field-name aliases: use `_time` for the event instant and `_severity` for derived severity.

The underscore namespace belongs to trawl. Its declared slots are `_time`, `_ingested`, `_raw`, `_repairs`, `_severity` and `_producer`, with presence rules in the [event reference](/reference/events/#declared-fields).

- An incoming reserved name loses its leading underscore run. See [name handling](/reference/events/#names-and-original-values) for proposal exceptions and collisions.
- `let _foo = 1` and `rename x as _foo` are parse errors naming the reserved namespace, and an `_foo` regex capture in `extract` is refused before the query runs.
- A kv key starting with `_` is dropped. Its text stays findable in the source field and `_raw`.
- The stage aliases `head`, `fields`, `eval` and `rex` remain valid.

### Backtick-quoted names

Any field name can be written between backticks, and a backticked name is always a field reference.

```
# a name the bare form cannot spell
`http-status`=500
# the field last, beside the time keyword
`last`=5 last=2h
# a doubled backtick escapes one: the name a`b
| table `a``b`
```

Backticks change how a name is lexed, never what a name may be. Content is any character except a backtick, and a doubled backtick escapes one. A dot inside the quotes is a literal character, not a segment separator. The ASCII fold still applies, so `` `Dur` `` is `dur`, and the `_` namespace is still sealed, so ``let `_foo` = 1`` is the same error as the bare spelling.

- An empty name is a parse error: ``` empty field name: `` names no column ```
- A control, line or paragraph separator, bidi or zero-width format character, or the soft hyphen, is a parse error: `field name contains a control, separator or invisible format character (U+XXXX); such characters are not part of any column name`

Backticks are accepted in every field position: search-stage filters, expressions, aggregation arguments, `by` keys, `table`, `fields`, `sort`, `drop`, `dedup`, both sides of `rename`, `let` targets and `as` aliases. They are not accepted for a function name, a stage name, or a saved-query name, so `` `lower`(x) `` is a field reference rather than a call.

A backtick also ends an unquoted value and an unquoted word, so text containing one is written double-quoted, as in `` host="a`b" `` and `` "er`ror" ``. Backticks are not value quotes, so `` service=`nginx` `` is a parse error, and `-` cannot negate a quoted name, so write ``NOT `http-status`=500``. `NOT-` directly before a backtick is a parse error too, also with non-ASCII whitespace such as a no-break space between `NOT` and `-`: ``NOT-`http-status`=500`` returns `'NOT-' cannot sit directly before a backticked name`, with the hint `put a space after NOT to negate the field, or quote "NOT-" to search for the text`.

The search stage reads `last=`, `earliest=` and `latest=` before anything else, and backticks reach fields with those names. Inside `| where`, `| let` and aggregation arguments, the words an expression is made of are read before a field reference is tried: `true`, `false` and `null` are literals, and `and`, `or`, `not`, `in`, `matches`, `like` and `ilike` are operators. ``| where `true` == 1`` filters on the column named `true`. `and`, `or` and `not` may also be written `AND`, `OR` and `NOT`. Only all lowercase or all capitals is an operator, so `Or` is not. `NOT` is read where an expression operand starts. There, a field named `NOT`, or one whose first dot segment is `NOT`, needs backticks: `` `NOT` `` or `` `NOT.x` ``. The formatter also backticks a field named `AND` or `OR`.

A `#` inside backticks is part of the name. See [Comments](#comments).

### Severity: `_severity`

`_severity` is the derived OTel SeverityNumber, 1 to 24, pinned to the `SEVERITY` type on every install.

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

- Equality and `in` match the whole band containing the token, so `notice` falls inside the INFO band. An ordered comparison uses the token's exact number.
- A comma list is one set over the ladder, emitted as the minimal contiguous ranges covering it: `warn,17` is 13 to 17, and all six base bands are one `BETWEEN 1 AND 24`. The merge changes speed, not which rows match.
- A negated comma list composes scalar `!=`, so `_severity!=warn,error` matches severities outside 13 to 20, and events with no `_severity`.
- The exact OTel short names, such as `trace2`, `warn3` and `error2`, name one number under every operator.
- Globs and regexes match the canonical OTel short name of the stored number, which is what results display: a `_severity` cell reads `error`, not `17`. `-f json`, `-f csv` and SSE carry the number.
- An unrecognized value is a query error: ``unknown severity value 'x' — a severity field takes a band token (trace, debug, info, notice, warn, error, fatal, alert, emerg), an exact OTel short name (error2, warn3), or a number on the 1-24 ladder``
- Embedded `--data` has no `SEVERITY` pin, so compare the ladder number there, as in `_severity>=17`.

Band tokens are case-insensitive.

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

trawl derives `_severity` at ingest and never accepts it from a sender. The packaged `[ingest] severity_from` reads `severity`, then `severity_text`, then `level`, and the first mappable source wins. trawl retains those source fields under their own names. A word maps through the token table or the exact names, and a number maps as OTel 1 to 24, so `3` is `trace` unless the source sets `dialect = "syslog"`. An event with no mappable source has no `_severity`.

`level` is an ordinary sender field, so `level=error` compares its stored value. An event carrying `{"service":"game","level":"gold"}` has a queryable `level` column holding `gold`.

#### Reading any field as a severity: `sev()`

`sev(x)` applies the same reading at query time, to any field you name.

```
# the ordered rule: >= 17
| where sev(level) >= "error"
# the equality rule: the 17-20 band
| where sev(level) == "error"
# a foreign syslog numeral
| where sev(syslog_severity, "syslog") == "error"
```

- The vocabulary is the band tokens with their aliases, the OTel exact short names, then a strict integer. Anything else, including `1.5`, `1e1`, `0x10`, `gold` and a boolean, has no reading, which is `null` rather than an error.
- `sev()` declares its result as `SEVERITY`, so comparisons against it bind through the severity rules, the pin travels through `| let s = sev(level) | stats count() by s`, and the column displays tokens in the CLI table, the TUI and the web UI.
- Literals must be quoted. A bare `error` in a pipe stage is a field reference.
- The subject must be `sev(<field>)` directly. `sev(lower(x))` still computes the reading, but the comparison around it falls back to the literal-driven path, so `sev(lower(x)) == "error"` compares against the string: a `Conversion Error` in batch, and a filter that never matches on live tail. Bind it first with `| let s = sev(lower(level)) | where s == "error"`.
- `dialect` governs numbers only. Words always read the one token table. `sev(x, "syslog")` inverts 0 to 7, so `3` is `err`, which is 17. An unknown dialect is a query error naming `otel` and `syslog`.
- `sev()` works in embedded `--data`, where there is no field catalog. The function declares the type.

#### Putting the field itself on the ladder

To make a field be a severity rather than read one at query time, an operator repins the column once with `trawl schema repin level --to severity`. See the [CLI reference](/reference/cli/#repin) for the command and its dry run.

- After the repin, `level` behaves as `_severity` does in every lane, for stored history and for events ingested after the cutover.
- The repin dialect applies to the historical rewrite only, and new values conform under the OTel interpretation. With `--dialect syslog`, a historical raw `3` becomes 17 while a new raw `3` reads as OTel 3. Text severity tokens carry no such ambiguity.
- `severity_from` with a syslog dialect derives `_severity` without rewriting the bare source field. For a continuing syslog-number sender, query `_severity` or `sev(field, "syslog")`.
- `_severity` cannot be repinned. Its type is part of the event contract.

### `timestamp` and `@timestamp`

Ordinary sender fields. trawl reads them as sources for the `_time` derivation, in the packaged `[ingest] time_from` order `_time`, then `timestamp`, then `@timestamp`, first present wins. trawl retains them under their own names and their own catalog pins, and the original representation stays in `_raw`, subject to its cap. Only `_time` is consumed and canonicalized.

`| sort -timestamp` sorts the sender's column. Sort, filter and project `_time` when you mean the event's instant.

### Text search

```
# substring match, case-insensitive
error
# negated, excludes matches
-debug
# exact phrase
"connection refused"
```

Bare words and phrases match `message` and `_raw`, case-insensitively. The match folds case with the query engine's own lowercase table, one character to one, so a live query and a stored query agree on every character: `İ` matches `i`, and `ẞ` matches `ß` but not `ss`. The characters `_`, `%` and `\` in a search term are literal, so `user_42` does not match `userX42`. Negation excludes an event when either column matches. Containment is two-valued, so a missing, null or non-text `message` or `_raw` does not contain the term, and `-debug`, `NOT debug` and `NOT "debug"` agree even on foreign data that lacks one or both columns.

A `-` term is always a text search, also when it looks like a field filter. `-service=coredns` drops the events whose `message` or `_raw` contains the text `service=coredns`. It does not read the field `service`, and it gets [advice](#query-advice). To filter the field, write one of these:

| Query | Events without `service` | Meaning |
| --- | --- | --- |
| `service!=coredns` | Match. | A field filter: `service` is not `coredns`. |
| `NOT service=coredns` | Do not match. | A field filter: `service` is present and not `coredns`. |
| `NOT "service=coredns"` | Match, unless `message` or `_raw` holds the text. | The same text search as `-service=coredns`, written so that it gets no advice. |

The other operators work the same way: `-status>=500` is a text search, and `NOT status>=500` is the field filter.

Searching `_raw` is whole-event search. `_raw` holds the most original form of the event, so what a term reaches depends on who filled it.

- A collector that sent its own string `_raw`: the pre-parse line, matched as text.
- Everything else: the server's JSON serialization of the event as it arrived. A term matches another field's value, so `nginx` finds an event with `service=nginx` even when `message` never says it, and a term matches a field name, so `debug` finds an event carrying `debug_mode` and `-debug` excludes it.

A field filter never consults `_raw`.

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
| `last=` | An unquoted duration: a positive integer and one of `s`, `m`, `h`, `d`, `w`. | `_time >= now() - duration`, with no upper bound. |
| `earliest=` | A quoted timestamp. | `_time >=` the bound, inclusive. |
| `latest=` | A quoted timestamp. | `_time <` the bound, exclusive. |

The three keywords are read before any field filter and apply to the whole search. They belong at the top level of the search stage, beside other tokens and `OR`, and bound every `OR` group: `error last=1h OR warn` finds either term in the last hour. Inside parentheses or under `NOT` a keyword is a parse error, `a time clause cannot sit inside parentheses or under NOT`, with the hint `time clauses apply to the whole search; write it outside the group`. So `(error last=1h)` and `NOT last=1h` are refused. Fields of those names are reachable with backticks, as in `` `last`=5 ``.

- A bound is a date such as `"2026-03-14"`, a time such as `"2026-03-14T09:00:00"`, `"2026-03-14 09:00:00"`, `"2026-03-14T09:00:00.123457"` or `"2026-03-14T09:00:00Z"`, or one of `"epoch"`, `"infinity"` and `"-infinity"`.
- A bound reads as wall clock. A written offset is discarded, so `earliest="2026-03-14T09:00:00+05:30"` starts at 09:00. Live tail and batch read a bound the same way.
- Every `earliest=` and `latest=` clause is checked, even one that a later clause of the same kind overrides. A bound that cannot be read, or that names an instant the query engine cannot hold, is a parse error over that clause: `cannot read this time bound as a timestamp`. So `earliest="yesterday"` and `latest="10000-01-01"` are refused. Years run up to 9999.
- `last=` with `earliest=` or `latest=` is a parse error, `cannot combine 'last=' with 'earliest='/'latest='`, with the hint `use last= alone, or earliest= and latest= without it`. The error covers the clause that completes the pair: in `last=1h earliest="2026-03-14"` it covers `earliest="2026-03-14"`.
- A repeated keyword takes its last spelling in the text.
- A duration is more than zero and at most 100,000 years. Outside that range the text is not a duration: `last=0s` and `last=100000000d` read as a field filter on a field named `last`, and `span=0s` in `timechart` is a parse error.
- The pair is half-open, `[earliest, latest)`, so an event at `2026-03-14T03:00:00Z` matches `earliest="2026-03-14T03:00:00Z"` and does not match `latest="2026-03-14T03:00:00Z"`. Consecutive windows tile.

### Scheduled windows

A saved query with a windowed schedule does not spell its own interval. The schedule owns the window, and each run gets absolute bounds spliced onto the front of the saved text before it executes.

```
# the saved DSL
_severity>=error | stats count() by service
# what the 03:00 run executed, for window = "since_last" and lag = 5m
earliest="2026-03-14T01:55:00.000000Z" latest="2026-03-14T02:55:00.000000Z" _severity>=error | stats count() by service
```

- The stored `query` on a run row is that resolved text, so pasting it into `trawl query` reproduces the report.
- The splice is valid ahead of a field filter, a bare word, a comment or a leading stage separator, and leaves your text byte for byte.
- `last=`, `earliest=` or `latest=` in a windowed saved query is a 400 naming both, in both directions. A backticked `` `last`=5 `` is an ordinary field filter and is unaffected.
- `| from saved` may not have a window. It reads stored report rows, not ingest events.
- An interactive run of a scheduled saved query carries no window. The bounds exist only on the runs the scheduler made.

Setup and mechanism are in [scheduled reports](/architecture/reports-telemetry/#scheduled-reports).

### OR grouping

```
# either filter matches
service=nginx OR service=apache
# implicit AND within groups: (a AND b) OR (c AND d)
a b OR c d
# parentheses group explicitly
(service=nginx OR service=apache) status>=400
```

`OR` may be spelled `OR` or `or`. `NOT` is uppercase only, and a lowercase `not` in the search stage is a bare search term. Inside an [expression](#expressions), `not` and `NOT` are both the operator. Whitespace binds tighter than `OR`. Parentheses group tokens and may nest. A group holds at least one search term or filter, so `()` and `(OR)` are parse errors. `(OR)` returns `a group needs a search term or filter, not only OR`, with the hint `put a search term or filter inside the group, or remove it`. A time keyword inside a group is a parse error; see [Time filters](#time-filters).

## Pipe stages

The parser defines 18 stage variants. `head`, `fields`, `eval` and `rex` are alternate spellings, not additional variants.

| Stage | Purpose |
| --- | --- |
| [stats](#stats) | Aggregate rows, optionally by fields. |
| [where](#where) | Filter rows by an expression. |
| [sort](#sort) | Order rows by fields. |
| [limit / head](#limit--head) | Keep the first rows. |
| [tail](#tail) | Keep the last rows. |
| [table / fields](#table--fields) | Select columns. |
| [top](#top) | Count the most common values. |
| [rare](#rare) | Count the least common values. |
| [drop](#drop) | Remove columns. |
| [let / eval](#let--eval) | Compute or replace values. |
| [extract / rex](#extract--rex) | Extract regex captures or key-value fields. |
| [rename](#rename) | Rename fields. |
| [dedup](#dedup) | Remove duplicate rows or keys. |
| [timechart](#timechart) | Aggregate into time buckets. |
| [pivot](#pivot) | Turn distinct values into aggregate columns. |
| [sample](#sample) | Sample a percentage or a row count. |
| [eventstats](#eventstats) | Add grouped aggregate values to each row. |
| [from saved](#from-saved) | Read stored report runs. |

### stats

```text
stats <agg>[ as <name>][, <agg> ...] [by <field>[, <field> ...]]
```

| Argument | Required | Meaning |
| --- | --- | --- |
| `<agg>` | Yes | An [aggregation function](#aggregation-functions) call. |
| `as <name>` | No | The output column name. |
| `by <field>` | No | Group keys. |

```
# one row, one column
stats count()
# one row per host
stats count() by host
# several aggregates, several keys
stats count(), avg(duration) by service, host
```

`stats` reduces each group to one output row, and projects the group keys plus one column per aggregate. Group keys keep their catalog pins; aggregate outputs do not.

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

The condition is an [expression](#expressions). A bare field-vs-literal comparison is pin-aware. `!=` carries no null widening here, so a row whose field is missing is filtered out.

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

A leading `-` sorts descending. There is no `+` prefix.

NULL and a missing field sort last, in both directions.

One `sort` names at most 64 fields. A repeated name counts each time. See [Query limits](#query-limits).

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

`<n>` is a non-negative integer.

### tail

```text
tail <n>
```

```
# the last 5 rows
tail 5
```

Without an earlier `sort`, `tail` orders by `_time` descending first. With one, it keeps that order and limits.

After `extract kv`, `tail` is refused. Use `sort` and `head` instead.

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

Columns appear in the order you name them.

### top

```text
top <n> <field> [by <field>[, <field> ...]]
```

| Argument | Required | Meaning |
| --- | --- | --- |
| `<n>` | Yes | How many values to keep. |
| `<field>` | Yes | The field whose values are counted. |
| `by <field>` | No | Group keys. |

```
# the 10 most frequent hosts
top 10 host
# the 5 most frequent statuses per service
top 5 status by service
```

`top` mints its own `count` column and cannot spell `as`.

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

The arguments and the minted `count` column match [top](#top).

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

A field that no event carries is ignored, so `drop` of a misspelled name returns every column.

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

A target naming an existing column replaces it. A target in the `_` namespace is a parse error, and two targets that fold to one name in a single stage are a parse error. See [Pin-aware where and let](#pin-aware--where-and--let) for how a sibling reference resolves.

#### Arithmetic

`/` is true division, so `status / 100` over a `404` is `4.04`, and the result is a DOUBLE whatever the operands were. Wrap it in `floor()` for the integer part: `floor(status / 100)` answers `4.0`, also a DOUBLE.

`+`, `-` and `*` stay integral over two integers. An integer overflow raises an error in batch SQL and yields `null` in the streaming lane.

#### Infinities and NaN

Division never fails: `1.0 / 0` is `inf`, `-1.0 / 0` is `-inf`, and `0.0 / 0` is `NaN`. `%` follows `/` whenever either side is a float, so `5 % 0.0` is `NaN`, while integer `5 % 0` is `null`.

These values flow between stages like any other number and compare in DuckDB's total order, not IEEE's.

- Every NaN equals every other NaN and outranks every finite value, so `| let x = 0.0 / 0 | where x == x` keeps the row and `max(x)` over a column holding one answers `NaN`.
- The two zeros compare equal, so `-0.0` groups with `0.0`.
- JSON has no spelling for any of them, so the API wire, `-f json` and the SSE stream render `null`. The table and CSV renderers print `inf`, `-inf` and `NaN` under embedded `--data`, the one path that does not cross the JSON wire.

### extract / rex

```text
extract "<regex>" [from <field>]
extract kv [sep="<char>"] [from <field>]
```

| Argument | Required | Meaning |
| --- | --- | --- |
| `"<regex>"` | One of these two | A literal pattern whose named capture groups become columns. Backslashes need no doubling. |
| `kv` | One of these two | Key-value parsing of the source text. |
| `sep="<char>"` | No | The key-value separator. Default `=`. A value longer than one character falls back to `=`. |
| `from <field>` | No | The source field. Default `message`. |

```
# named capture groups become columns
extract "(?P<ip>\d+\.\d+\.\d+\.\d+)" from message
# the same stage, spelled rex
rex "(?P<code>[A-Z]+)" from raw
# key-value pairs, with a different separator and source
extract kv sep=":" from raw
```

- The regex is literal text in the query and takes the [pattern limits](#pattern-limits). It charges one pattern for each named group, and one when it names none.
- A capture group in the `_` namespace is refused before the query runs, in every lane, and so are two capture groups that fold to one name.
- A kv key is alphanumerics, `_` and `.`, starting with an alphanumeric or `_`. A kv value is a double-quoted string, or a run ending at whitespace or a comma.
- A kv key starting with `_` is dropped, and its text stays findable in the source field and `_raw`.
- `extract kv` moves the rest of the pipeline into the kv batch tail. See [Batch and streaming differences](#batch-and-streaming-differences).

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

The new name carries the old name's catalog pin. A new name in the `_` namespace is a parse error, and two new names that fold to one name in a single stage are a parse error.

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

Bare `dedup` keeps distinct whole rows. With fields, `dedup` keeps the row with the latest `_time` in each key group. One `dedup` names at most 64 fields, and a repeated name counts each time. See [Query limits](#query-limits).

In the kv batch tail behind `extract kv`, `dedup` is exact: it reads every row first and keeps one row per key, however many keys there are.

- A row whose `_time` is missing, NULL, or not readable as a timestamp ranks after every row with a readable `_time`.
- Of rows with the same `_time`, the first one in the stage's input is kept.
- The kept rows stay in their input order.
- Bare `dedup` keeps the first of each set of identical rows.

The live stream keeps the first row it sees for each key. It holds up to 10,000 keys. The next new key clears them, so a key seen before can pass again.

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

The bucket column is always named `_time`, and rows come back in bucket order. The buckets are cut from `_time` unless `on` names another column. That column must already be a `TIMESTAMP`, because trawl buckets it as stored and refuses a column of any other type. A `DATE` column is refused too: cast it to a timestamp first, or bucket the event time with `span=1d` instead. `on` with a column other than `_time` is a batch-lane feature: the live stream and the `extract kv` tail refuse it, naming the column. Without `span=`, trawl derives the bucket from the `last=` window.

| `last=` window | Bucket |
| --- | --- |
| Up to 1 hour, or no `last=` | 1 minute |
| Up to 6 hours | 5 minutes |
| Up to 24 hours | 15 minutes |
| Up to 7 days | 1 hour |
| Up to 30 days | 6 hours |
| Longer | 1 day |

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

`pivot` takes exactly one aggregate.

### sample

```text
sample <n>%
sample <n>
```

| Form | Range | Method |
| --- | --- | --- |
| `sample <n>%` | 1 to 100 | Bernoulli. Each row is independently eligible, so the row count is approximate. |
| `sample <n>` | 1 or more | Reservoir, for a fixed-size sample, limited by the available rows. |

```
# about a tenth of the rows
sample 10%
# up to 1000 rows
sample 1000
```

There is no seed argument and no stable ordering, so a repeated query can return different rows. Stage order matters: sampling a filtered relation and filtering a sample answer different questions. To order a sample, put `sort` after `sample`.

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

`eventstats` returns the input rows and adds the aggregate values. Without `by`, each aggregate covers all input rows. With `by`, each row receives its group's aggregate.

- Every aggregate needs an explicit `as`.
- Aliases must not collide with each other or with the grouping keys, under ASCII case folding. An alias naming an existing column replaces it, unless that column is a grouping key.
- `dc`, `distinct_count`, `values` and `list` are refused. Use an accepted aggregate such as `count`, `avg` or `max`.

### from saved

```text
from saved <name> [run=latest|all|<id>]
```

| Argument | Required | Meaning |
| --- | --- | --- |
| `<name>` | Yes | A bare name or a quoted string, never a backtick-quoted name. |
| `run=latest` | No | The newest successful run. The default. |
| `run=all` | No | Every successful run that has a Parquet result. |
| `run=<id>` | No | One successful run ID owned by the caller. |

```
# the newest run
| from saved daily_errors
# every run, tagged by run
| from saved daily_errors run=all | stats sum(count) by _run_id
```

`from saved` must be the query's first pipe stage, and the rest of the pipeline follows it. The source is a materialized report result, so trawl does not execute the saved query again. The name must resolve among the caller's saved queries.

- `run=latest` never substitutes an older run when the latest has no Parquet result.
- `run=all` adds `_run_id` and `_run_time`, the run's start time. It omits runs without a Parquet result, and resolution returns not found when no run qualifies. A zero-row run has a Parquet result and is included. It contributes no rows.
- `run=<id>` checks ownership of that run, and does not require the run to belong to the named saved query, so use an ID from that query's run list. A missing, foreign-owned or unsuccessful run has no readable result.
- A zero-row run reads as an empty relation with the run's typed columns, so `stats count()` returns zero.
- A run whose source matched no file recorded no columns. It reads as an empty relation with no fields, so `stats count()` returns zero.
- Any other run without a Parquet result returns a conflict that names the run. Such a run has a `mixed` column, an integer column that needs both negative values and values above the signed 64-bit range, or a failed Parquet write. Fetch that run through the report-result API.
- Corrupt success metadata is an error, not an empty result.
- The remaining pipeline starts with no pins. Report columns can be computed values.

Read [scheduled reports](/architecture/reports-telemetry/#scheduled-reports) for window and stored-result behavior.

### Output names must be unique

Every aggregating stage projects a fixed set of columns: its group keys, `timechart`'s `_time` bucket, the `count` column `top` and `rare` mint, and one column per aggregate. An aggregate takes its `as` alias, otherwise a default name such as `count`, `avg_duration` or `dc_host`. An un-aliased aggregate over a computed argument takes its innermost field name, so `avg(tonumber(rssi) * -1)` is `avg_rssi`.

Two producers naming one column is refused before the query runs, in every lane, with both producers named.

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

The remedy is usually `as`, as in `| stats count() as hits by count`. `top` and `rare` cannot spell `as`, so write them out: `| stats count() as hits by count | sort -hits | head 5`. The in-memory lanes refuse an un-aliased aggregate over a computed argument outright.

### Query limits

Three fixed limits, checked before anything runs and identical in every lane. None is configurable.

| Limit | Value | Counted over |
| --- | --- | --- |
| Pipeline stages | 128 | Every stage, including `from saved` and the stages after `extract kv`. The search stage is not a pipeline stage. |
| Alias expansion | 512 | The whole query. |
| Fields in one sort or dedup | 64 | Each sort or named dedup stage, counting repeated names. |

Alias expansion scores one thing: an output of a stage naming an earlier output of the same stage. The database writes that earlier expression into the new one, once for every place the name appears.

- An expression that names no earlier output of its own stage scores zero, however large it is. Independent assignments, a 500-element `in (...)` list and a long pipeline of separate stages all score zero.
- Naming the same earlier output many times is charged for the whole expression copied at each use, minus the one reference it replaces. `base = status + 1` has three nodes, so each later `xN = base + N` adds two, and 256 such outputs score 512, exactly the admitted limit.
- trawl's generated SQL multiplies too. `sev(x) in (1,3,5,7,9,11,13,15,17,19,21,23)` writes its subject twelve times, once per contiguous range of the ladder.

Over any limit, trawl refuses the query before it reaches the database. The refusal names the stage. An alias-expansion refusal also names the output that crossed the line. The pipeline-stage limit is checked first. After it, the first stage over a limit is the one refused.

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

One `| let` per dependent step carries no alias expansion, however deep it goes.

```text
| let a0 = status + status | let a1 = a0 + a0 | let a2 = a1 + a1
```

`stats`, `timechart` and `eventstats` take the same fix from the other end: give each output an expression of its own, then derive combined values in a later `| let`. Splitting carries no materialization guarantee, so a stage's expression may still be evaluated more than once.

## Expressions

Expressions appear in `where`, `let` and aggregation arguments.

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

Precedence runs from lowest to highest: `or`, `and`, `not`, the comparison and pattern operators, `+` and `-`, `*` and `/` and `%`, then unary `-`.

`and`, `or` and `not` mean the same in all lowercase and in all capitals. A mixed spelling such as `And` is not an operator. The formatter prints them in lowercase.

`matches` takes a `/regex/` or a quoted string on its right. `like` and `ilike` take a quoted SQL pattern, where `%` matches any run and `_` matches one character. The right side is always literal text in the query: a field or a computed value there is a parse error, so `where "x" matches f` is refused. Each pattern takes the [pattern limits](#pattern-limits).

Expressions may nest 16 levels deep. A nesting level is a parenthesised sub-expression, a function call's arguments, or an `in (...)` list, so `abs((a + b) * 2)` is two levels. Deeper is a parse error naming the limit.

A second, separate limit applies to the parsed tree: one expression, and the search, may each be at most 64 levels deep. In an expression, each operator, `not`, minus sign, scalar function call and `in` list is a level. Parentheses add no level. In the search, each `NOT` and each pair of brackets is a level. The `OR` between top-level search filters adds none. An aggregation call such as `sum(…)` is not a level, but its argument is counted as an expression of its own. So `a == 1 or a == 2 or a == 3` is three levels deep: two `or` operators, then the `==` under them. Deeper is a parse error:

```text
expression is deeper than 64 levels
search is deeper than 64 levels
```

Brackets or `NOT`s nested more than 512 deep are refused with the search error before the query is read, even inside quotes, comments or the pipeline. This check reads the raw text, so a bracket pair that holds a `"`, a `/`, a backtick or a `#` counts as still open. A query with more than 512 such pairs is refused the same way, even when the brackets sit side by side. For example, 513 groups like `(host="web-1" path=/api)` joined by `OR` are refused. 512 run.

Write equality tests on one field as `field in (…)`, which is one level however long the list is. Split a long `and` across several `| where` stages. In the search, use fewer nested brackets or negations.

```
* | where status in (500, 502, 503, 504)
* | where status >= 500 | where host == "web-1" | where bytes > 0
```

## Aggregation functions

| Function | Result |
| --- | --- |
| `count()` | Row count. |
| `count(field)` | Non-null count. |
| `avg(field)` | Mean. |
| `sum(field)` | Total. |
| `min(field)`, `max(field)` | Minimum, maximum. |
| `dc(field)`, `distinct_count(field)` | Distinct count. |
| `p50(field)`, `p90(field)`, `p95(field)`, `p99(field)` | Percentiles. |
| `median(field)` | Median value. |
| `stddev(field)` | Standard deviation. |
| `first(field)`, `last(field)` | First, last value. |
| `values(field)`, `list(field)` | List of distinct values. |

An aggregation function runs only in an aggregation slot: the aggregate list of `stats`, `timechart`, `eventstats` or `pivot`. Both lanes check this before the query runs, and both return the same sentence.

- In `where` or `let`, at any depth, an aggregate is refused. `| where count(x) > 1` returns `count() is an aggregation; use it in stats, timechart, eventstats or pivot`.
- An aggregate inside another aggregate is refused. `| stats sum(count(x))` returns `count() cannot be nested inside sum()`.
- A scalar function around an aggregate in a slot is legal in batch, so `| stats coalesce(sum(x), 0)` runs. In `where` or `let`, a scalar call around an aggregate is still refused, as in `| where lower(count(x)) == "a"`.
- A field named `count` is not a call. `| where count == 1` reads the field.

A scalar head in an aggregation slot, such as `| stats lower(x)` or `| stats coalesce(sum(x), 0)`, runs only in batch SQL. Live tail and the kv batch tail refuse it; see [Batch and streaming differences](#batch-and-streaming-differences).

## Scalar functions

Scalar functions are available in `let`, `eval` and `where` expressions.

### String functions

| Function | Result |
| --- | --- |
| `lower(x)`, `upper(x)` | Lowercase, uppercase. |
| `length(x)`, `len(x)` | String length. |
| `trim(x)`, `ltrim(x)`, `rtrim(x)` | Whitespace trimming. |
| `replace(x, old, new)` | Literal string replacement: `old` is text, never a pattern. |
| `substr(x, start[, len])` | Substring, 1-based and character-based. A negative `start` counts from the end, and a negative `len` is a leftward window. |
| `concat(a, b, ...)` | Concatenation of one or more arguments. |
| `contains(x, part)` | Whether `part` occurs in `x`. |
| `startswith(x, prefix)`, `endswith(x, suffix)` | Prefix and suffix tests. |
| `split(x, delimiter, index)` | One part of a split, 0-indexed. `index` must be an integer literal. |

### Numeric functions

| Function | Result |
| --- | --- |
| `abs(x)` | Absolute value. |
| `ceil(x)`, `ceiling(x)` | Round up. Always a DOUBLE, even over an integer, so `ceil(5)` is `5.0`. |
| `floor(x)` | Round down. Always a DOUBLE, like `ceil`. |
| `round(x[, n])` | Round to `n` decimal places. An integer argument stays integral, so `round(5)` is `5`, and a float stays a float, so `round(1.5)` is `2.0`. `n` must be an integer literal. |

### Conditional and type functions

| Function | Result |
| --- | --- |
| `if(cond, then, else)` | Ternary conditional. See [Conditions](#conditions). |
| `case(cond, then[, cond, then ...][, else])` | The first true arm's value. A trailing odd argument is the else value. |
| `isnull(x)`, `isnotnull(x)` | Null checks. |
| `coalesce(a, b, ...)` | First non-null value. |
| `typeof(x)` | The type name of the value the expression read: `"BIGINT"`, `"DOUBLE"`, `"VARCHAR"`, `"TIMESTAMP"` and the rest. |
| `now()` | The query's instant, timezone-naive UTC at microsecond resolution. See [now() and the unit of output](#now-and-the-unit-of-output). |
| `tonumber(x)` | Cast to float, mirroring `TRY_CAST AS DOUBLE`, and `null` on a parse failure. A boolean reads as `1.0` or `0.0`. |
| `tostring(x)` | Cast to string, and `null` for null or array input. |
| `sev(x[, dialect])` | The value's OTel SeverityNumber, or `null` when it has no reading. `dialect` is `"otel"` or `"syslog"`. See [Reading any field as a severity](#reading-any-field-as-a-severity-sev). |

#### Conditions

`if()` and `case()` read their condition the way DuckDB casts one to BOOLEAN, not as truthiness.

| Condition value | Reading |
| --- | --- |
| A boolean | Itself. |
| SQL `null` | The else branch. |
| A number | True when non-zero. Both zeros are false, and `NaN` is true. |
| A string | DuckDB's closed, case-insensitive vocabulary: `true`, `t`, `yes`, `y`, `1`, `false`, `f`, `no`, `n`, `0`. |
| Any other string | No reading, for `"nonempty"` and for `" true "` alike. The cast does not trim. |
| A timestamp or a list | No reading. Neither has a boolean cast. |

A condition with no reading has no answer, and the lanes part as they do for an [arithmetic overflow](#arithmetic). Batch SQL raises a conversion error and the query returns no rows, reporting `Could not convert string 'nonempty' to BOOL`, or `Unimplemented type for cast` for a timestamp or a list. The streaming lane yields `null` for the whole call, so `if("nonempty", 1, 2)` is `null` there.

`case()` reads its arms in order and stops at the first true one, so an unreadable condition after a match is never looked at. An unreadable condition reached before any match takes down the whole call in its lane's way, rather than skipping that arm.

`and`, `or`, `not` and the streaming `where` gate use a permissive predicate instead: `null`, `false`, zero, an empty string and an empty list are false, and every other value is true.

#### typeof and large integers

`typeof` returns the type name of the value the expression read. A wire integer above `i64::MAX` reads as a `DOUBLE`, so `typeof(request_id)` says `"DOUBLE"` for one. The value keeps its digits where identity matters: on the wire, in a `dedup` key, and in a `stats ... by` group.

#### now() and the unit of output

`now()` is read once per unit of output, not once per call site. Two `now()` reads in one statement are always equal, and `typeof(now())` is `"TIMESTAMP"`, never `"TIMESTAMP WITH TIME ZONE"`.

| Lane | Unit of output |
| --- | --- |
| Batch: `trawl query`, `/api/v1/query`, `/api/v1/export` | One instant per logical query invocation. A retried statement, the hot-only cold-start fallback and the kv batch tail all read the instant the first attempt read. |
| Live pass-through: SSE with no aggregation | Processing time, sampled once per event. Each row is frozen internally, and successive rows advance. `last=`, `earliest=` and `latest=` read that same per-event instant. |
| Aggregate streams: SSE over `stats`, `timechart`, `top` or `rare` | Stages before the aggregation read the source event's per-event instant. Every row of one emitted snapshot shares one instant, and the next snapshot advances. |

- The `last=` window in a batch query evaluates on DuckDB's statement clock, a separate clock from `now()`, and the gap between the two reads is unbounded.
- Wall-clock sampling carries no monotonic guarantee, so an NTP step backward can put a later event's instant before an earlier one's.
- An SSE reconnect is a new subscription with a fresh clock, and nothing carries across it.
- `strftime(now(), ...)` and `tostring(now())` return text. The display zone applies to `timestamp` result cells only, so text stays as the function wrote it.

### JSON functions

Nested objects and arrays are stringified at ingest, so a field such as `k8s: {"pod": "x", "ns": "default"}` is stored as JSON text in a `VARCHAR` column, never as a `STRUCT`. Bare text search matches inside that text, which is part of both the column and `_raw`.

| Function | Result |
| --- | --- |
| `json_extract_string(x, path)`, `json(x, path)` | The value at `path`. A string is unquoted, so `"x"` becomes `x`. A JSON `null` is `null`. Other values are their JSON text. |
| `json_extract(x, path)` | The value's JSON text at `path`. A string keeps its quotes, a number, boolean or `null` is its own text, and an array or object is compact JSON. |
| `json_valid(x)` | Whether `x` parses as JSON. |
| `json_keys(x)` | The object's keys. A document that is not an object gives an empty list. |
| `json_array_length(x)` | The array's length. A document that is not an array gives `0`. |

A document that is not JSON, such as a plain-text line in a JSON log, reads as `null` in every JSON function except `json_valid`. The query keeps the row. A path that selects nothing, such as an absent key or an index past the end, is `null` too.

Each lane decides what is JSON with its own parser, and the two disagree at the edges. The query engine accepts a trailing comma (`[1,2,]`), `NaN`, `Infinity` and an out-of-range number such as `1e999`. The streaming lane reads those documents as not JSON, so `json_keys("[1,2,]")` is `[]` in a batch query and `null` in live. On an object with duplicate keys, the lanes can select different occurrences. `json_keys` can list keys in a different order. A document that is not text, such as a number, is cast to JSON in batch and reads as `null` in live.

```
# reach into a stringified object
service=kubelet | eval pod = json_extract_string(k8s, "$.pod") | where isnotnull(pod)
```

#### JSON paths

The second argument of `json`, `json_extract_string` and `json_extract` is a JSON path. It must be a string literal in the query. A field, an expression, `null` or a number there is refused before the query runs, because a computed path cannot be checked.

Both lanes read a path the same way. The forms are:

| Form | Example | Reads |
| --- | --- | --- |
| `$` or `""` | `$` | The whole document. |
| `.key` | `$.user-agent` | An object key. The key may hold any character except `.` `[` `]` `"` `\` `*`, whitespace and control characters. |
| `."key"` | `$."app.kubernetes.io/name"` | An object key, quoted. Only `\"` and `\\` are escapes. In a query, the quotes are escaped too: `"$.\"a.b\""`. |
| `[n]` | `$.items[0]` | An array element, counted from 0. |
| `[-n]`, `[#-n]` | `$.hops[-1]` | An array element, counted from the end: `[-1]` and `[#-1]` are the last. |
| `/token/...` | `/a~1b/0` | An RFC 6901 pointer. `~1` is `/` and `~0` is `~`. A token reads an object key, or an array element when it is a plain decimal such as `0` or `12`. |
| A bare key | `level` | One top-level key. |

Steps chain in any order, as in `$.m[0][1]`. A key step reads objects only and an index step reads arrays only, so `$[0]` on `{"0":1}` is `null`. An index has at most 19 digits, leading zeros included, and is at most `9223372036854775807`. A pointer `/` alone reads the key `""`, not the whole document.

The check refuses every other path, with a message that names the fault:

- A malformed path has no reading: `$[`, `$.k.`, `$x`, `$['k']`, `$[1:2]`, an unterminated quote, another escape, a control character, or an index that is too long or too large.
- Wildcards and recursive descent: `$.*`, `$[*]`, `$..k`, `$."*"` and a bare `*`. The query engine answers them with a list, which changes the result type. To read a key named `*`, use the pointer `/*`.
- `[-0]`, `[#-0]` and `[#]`. The query engine reads the zero forms as the first element, and `[#]` is one past the last. Write `[0]` or `[#-1]`.
- A bare key holding `.`, `[`, `]`, a quote, `*` or whitespace. The query engine reads `a.b` as one key named `a.b`, where a reader expects nesting. Write `$.a.b` to read nested keys, or `$."a.b"` for one key.

```
# the last hop of an array, and a key with dots in its name
* | let last_hop = json(hops, "$[-1]"), app = json(labels, "$.\"app.kubernetes.io/name\"")
# refused: a path must be a string literal
* | let v = json(message, path_field)
```

On numbers of exotic magnitude, the streaming lane re-renders a number from its `f64` where the query engine renders the source spelling. A value written `1e16` through `1e20`, or an integer with more digits than a 64-bit one holds, can come back spelled differently, as `1e20` against `100000000000000000000`. Values inside those bounds render identically in both lanes.

## Date and time functions

Date and time functions operate on timestamp values. `_time` is canonicalized to UTC at ingest and stored as a timezone-naive `TIMESTAMP`, so an input `12:00:00+05:30` becomes `06:30:00Z`. The bare sender field `timestamp` is a separate field with its own catalog pin. See [time derivation](/reference/events/#time-derivation) for accepted event-time encodings and [catalog conformance](/architecture/catalog/#write-time-conformance) for custom TIMESTAMP fields.

| Function | Result |
| --- | --- |
| `date_part(unit, ts)` | A calendar component, as an integer, or a float for `epoch`. |
| `date_trunc(unit, ts)` | The start of the period, as a timestamp. |
| `date_diff(unit, start, end)` | Calendar-unit boundaries crossed, as `end - start`. |
| `strftime(ts, fmt)` | The timestamp formatted as a string. |
| `strptime(str, fmt)` | The string parsed as a timestamp, or `null` on failure. |

The argument order for `strftime` is `(timestamp, format)`, the opposite of C `strftime`. `strptime` returns `null` for a value that does not parse against the format, in both lanes, so one unparseable value is not a query error.

### The unit allowlist

The `unit` argument must be a string literal from the allowed set. A non-literal expression and an unlisted unit are refused before execution, in both lanes.

| Function | Allowed units |
| --- | --- |
| `date_part` | `year`, `quarter`, `month`, `week`, `day`, `hour`, `minute`, `second`, `dow`, `doy`, `epoch` |
| `date_trunc` | `year`, `quarter`, `month`, `week`, `day`, `hour`, `minute`, `second` |
| `date_diff` | `year`, `quarter`, `month`, `week`, `day`, `hour`, `minute`, `second` |

`dow` is the day of the week, Sunday 0 through Saturday 6. `doy` is the day of the year, 1 through 366. `epoch` is seconds since the Unix epoch, as a float. `date_trunc("week", ts)` truncates to Monday midnight, the ISO 8601 week start.

`date_diff` counts boundary crossings for every unit except `week`. For `week`, DuckDB computes the whole number of days between the dates divided by 7, with integer division toward zero.

### Comparing a timestamp against text

A timestamp compares against a string by reading the string as a timestamp. That cast takes the wall-clock components and discards any offset, so `'...T09:00:00+05:30'` is 09:00.

Text with no reading makes the comparison `null`. There is no fallback to string ordering, so `t < "zzz"` is unknown rather than true, and a malformed offset such as `+ab:cd` matches nothing. The streaming lane reads less than the query engine, never more: it declines zone names beyond `UTC`, and years outside chrono's calendar.

### Infinity timestamps

`infinity` and `-infinity` are values a timestamp can hold, and they read from text like any other instant. They order below and above every date, and render as their own words through `tostring()`.

| Function | Answer for an infinity |
| --- | --- |
| `date_part(unit, ts)` | `null`, for every unit including `epoch`. |
| `date_trunc(unit, ts)` | The infinity, unchanged, for every unit. |
| `date_diff(unit, a, b)` | `null` whenever either side is infinite. |
| `strftime(ts, fmt)` | `infinity` or `-infinity`, whatever the format asks for. |

### Format codes

Standard C `strftime` codes such as `%Y`, `%m`, `%d`, `%H`, `%M` and `%S` produce identical output in both lanes. An invalid code, such as `%Q` or a trailing `%`, is refused before execution in both lanes when the format is a string literal.

- `%Z`, `%z`, `%c`, `%x` and `%X` depend on timezone or locale. The streaming lane operates on a timezone-naive timestamp, so these render empty or fixed and can differ from batch SQL. Use explicit numeric codes for portable output.
- `%f` is a six-digit microsecond field in both lanes, so `strftime(ts, "%f")` over `...09:00:00.5` gives `500000`, and a zero fraction gives `000000`. The streaming lane translates a bare `%f` to chrono's `%6f` and leaves an escaped `%%f` as the literal it is.
- On input, batch SQL reads a fraction of any length, so `.5` is half a second, while the streaming lane reads exactly six digits and yields `null` for anything else.

`strptime` fills the components a format omits from a `1900-01-01 00:00:00` base, identically in both lanes. A date-only format such as `%Y-%m-%d` yields midnight, and a time-only format such as `%H:%M:%S` yields the base date. A partial date fills the rest: `%Y` gives `2023-01-01 00:00:00`, `%Y-%m` gives `2023-11-01 00:00:00`, `%m-%d` gives `1900-11-07 00:00:00`, and `%Y-%m-%d %H` gives the named hour with zero minutes and seconds.

Two codes follow chrono in the streaming lane and can differ from batch SQL. A bare two-digit year, `%y`, yields `null` where batch SQL fills the base year, though `%y-%m-%d` resolves through chrono's pivot and matches. `%Z` and `%z` keep chrono's wall-clock time rather than normalizing to UTC.

## Batch and streaming differences

Four lanes answer a query: batch SQL, the live stream (SSE), the kv batch tail behind `extract kv`, and embedded `--data`. The comparison rules are identical in all of them. Stage support is not.

| Stage | Live stream | kv batch tail |
| --- | --- | --- |
| `where`, `let`, `table`, `fields`, `drop`, `rename`, `limit`, `head`, `extract` | Supported | Supported |
| `dedup` | Supported. Keeps the first row seen for each key, up to 10,000 keys. | Supported, in written order. Exact, and keeps the row with the latest `_time` for each key. |
| `tail` | Supported | Refused: `tail is not supported after extract kv; use sort and head instead` |
| `stats`, `top`, `rare` | One aggregation stage per query | One aggregation stage after `extract kv` |
| `timechart` | One aggregation stage per query. `on` a column other than `_time` is refused. | One aggregation stage after `extract kv`. `on` a column other than `_time` is refused. |
| `sort` | Refused: `contradicts real-time arrival order` | Supported, in written order |
| `pivot` | Refused: `dynamic column structure breaks progressive rendering` | Refused |
| `sample` | Refused: `statistical sampling requires the full dataset` | Refused |
| `eventstats` | Refused: `window functions require the full dataset` | Refused |
| `from saved` | Refused: `saved query sources are not supported in streaming mode` | Refused |

- The kv batch tail runs its stages in the order the query writes them. A `sort` or a `dedup` there reads all its input before the next stage sees a row, so `extract kv | sort -bytes | head 2` returns the two largest rows.
- A live stream admits one aggregation stage, and so do the stages after `extract kv`. A second one is refused with `only one aggregation stage is supported in streaming mode`, even with a `sort` between the two.
- A live stream and the kv batch tail run only aggregates in an aggregation slot. A scalar head, such as `stats lower(x)`, is refused with `lower() is not an aggregate; a scalar head in an aggregation slot runs only in SQL`. A scalar around an aggregate is a scalar head too, so `stats coalesce(sum(x), 0)` is refused there and runs in batch SQL.
- A regex that can match empty on `\B`, such as `/\B/` or `/x*\B/`, can answer differently on text where a multi-byte character sits between ASCII word characters, such as `xéy`. Batch SQL matches between the bytes of the character. The live tail and the kv batch tail do not, and look for a later match instead. So a `where` can keep a row in one lane only, and an `extract` such as `"(?:\B|(?P<n>y))"` can capture `y` in a live tail where batch SQL captures nothing.
- Where batch SQL raises a per-value error, the streaming lane yields `null` instead. This covers an integer overflow and an unreadable `if()` or `case()` condition. A live tail cannot raise a per-event error without ending the subscription.
- Embedded `--data` has no field catalog, so every comparison there is literal-driven, except that the kv batch tail compares a TIMESTAMP column as an instant. `sev()` still declares its own type.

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
