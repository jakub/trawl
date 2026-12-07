// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Property tests: [`CompiledFilter::matches_at`] must agree with `DuckDB` SQL
//! for every `(search_stage, event)` pair.

use std::io::Write;

use duckdb::Connection;
use serde_json::{Map, Value};

use trawl_core::ast::PipeStage;
use trawl_core::emitter::{self, EmittedQuery, SqlValue};
use trawl_core::filter::CompiledFilter;
use trawl_core::parser;
use trawl_core::schema::{CanonicalType, FieldTypes};

struct Rng {
    state: u64,
}

impl Rng {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    #[expect(trawl_probe_157, clippy::cast_possible_truncation)]
    fn range(&mut self, n: usize) -> usize {
        (self.next_u64() as usize) % n
    }

    fn bool(&mut self) -> bool {
        self.next_u64().is_multiple_of(2)
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.range(items.len())]
    }
}

/// Fields the source carries: the schema witness row holds each one, and
/// a generated event may still omit any of them.
const FIELDS: &[&str] = &["service", "status", "host", "path", "severity"];

/// Used when the filter value is a string to avoid `DuckDB` conversion errors.
const STRING_FIELDS: &[&str] = &["service", "host", "path"];

/// Fields no event and no witness row carries.
const ABSENT_FIELDS: &[&str] = &["ghost", "nosuch"];

fn string_field(rng: &mut Rng) -> &'static str {
    if rng.range(4) == 0 {
        rng.pick(ABSENT_FIELDS)
    } else {
        rng.pick(STRING_FIELDS)
    }
}

fn numeric_field(rng: &mut Rng) -> &'static str {
    if rng.range(4) == 0 {
        rng.pick(ABSENT_FIELDS)
    } else {
        "status"
    }
}

const STRING_VALS: &[&str] = &[
    "nginx", "apache", "postgres", "redis", "error", "warn", "info", "debug", "web-1", "web-2",
    "db-01",
];

/// Text values holding a character of two, three and four bytes, which a
/// byte-reading glob meets one byte at a time.
const MULTIBYTE_VALS: &[&str] = &["café", "é-1", "€uro", "😀ok"];

const PATH_VALS: &[&str] = &["/api/users", "/api/health", "/web/index"];

const INT_VALS: &[i64] = &[200, 301, 404, 500, 0, 42, 100];

const MESSAGE_WORDS: &[&str] = &[
    "error",
    "warning",
    "connection",
    "refused",
    "timeout",
    "success",
    "started",
    "stopped",
    "failed",
    "retry",
];

fn random_dsl(rng: &mut Rng) -> String {
    let num_groups = if rng.range(4) == 0 { 2 } else { 1 };
    let mut groups = Vec::new();

    for _ in 0..num_groups {
        let num_tokens = rng.range(3) + 1;
        let mut tokens = Vec::new();
        for _ in 0..num_tokens {
            tokens.push(random_token(rng));
        }
        groups.push(tokens.join(" "));
    }

    groups.join(" OR ")
}

fn random_token(rng: &mut Rng) -> String {
    match rng.range(10) {
        0 => random_field_eq(rng),
        1 => random_field_compare(rng),
        2 => random_field_list(rng),
        3 => random_text_search(rng),
        4 => random_quoted_search(rng),
        5 => random_field_glob(rng),
        6 => format!("NOT {}", rng.pick(MESSAGE_WORDS)),
        7 => {
            let w1 = rng.pick(MESSAGE_WORDS);
            let w2 = rng.pick(MESSAGE_WORDS);
            format!(r#"NOT "{w1} {w2}""#)
        }
        8 => {
            let included = rng.pick(MESSAGE_WORDS);
            let excluded = rng.pick(MESSAGE_WORDS);
            format!("{included} OR NOT {excluded}")
        }
        9 => random_field_pattern(rng),
        _ => unreachable!(),
    }
}

fn random_field_eq(rng: &mut Rng) -> String {
    // Keep filter value type consistent with event field type to avoid
    // DuckDB conversion errors that abort the entire query.
    if rng.bool() {
        let field = string_field(rng);
        let value = rng.pick(STRING_VALS);
        format!("{field}={value}")
    } else {
        let field = numeric_field(rng);
        let value = rng.pick(INT_VALS);
        format!("{field}={value}")
    }
}

fn random_field_compare(rng: &mut Rng) -> String {
    // Compare a numeric field with positive ints to avoid type
    // conversion ambiguity.
    let field = numeric_field(rng);
    let op = rng.pick(&[">", ">=", "<", "<=", "!="]);
    let value = rng.pick(INT_VALS).unsigned_abs();
    format!("{field}{op}{value}")
}

fn random_field_list(rng: &mut Rng) -> String {
    let count = rng.range(3) + 2;
    if rng.bool() {
        let field = string_field(rng);
        let values: Vec<String> = (0..count)
            .map(|_| (*rng.pick(STRING_VALS)).to_string())
            .collect();
        format!("{}={}", field, values.join(","))
    } else {
        let field = numeric_field(rng);
        let values: Vec<String> = (0..count).map(|_| rng.pick(INT_VALS).to_string()).collect();
        format!("{field}={}", values.join(","))
    }
}

fn random_text_search(rng: &mut Rng) -> String {
    let word = rng.pick(MESSAGE_WORDS);
    if rng.range(4) == 0 {
        format!("-{word}")
    } else {
        word.to_string()
    }
}

fn random_quoted_search(rng: &mut Rng) -> String {
    let w1 = rng.pick(MESSAGE_WORDS);
    let w2 = rng.pick(MESSAGE_WORDS);
    format!(r#""{w1} {w2}""#)
}

fn random_field_glob(rng: &mut Rng) -> String {
    // GLOB is a string operation — only target VARCHAR fields to avoid
    // DuckDB conversion errors on BIGINT columns.
    let field = string_field(rng);
    let base = rng.pick(STRING_VALS);
    let (c, d) = (&base[..1], &base[1..2]);
    // Every shape holds `*` or `?`, so the parser reads it as a glob.
    let glob = match rng.range(8) {
        0 => format!("{base}*"),
        1 => format!("{c}?{}*", &base[2..]),
        2 => "?*".to_owned(),
        3 => "??*".to_owned(),
        4 => format!("[{c}{d}]*"),
        5 => format!("[!{c}]*"),
        6 => format!("[^{c}]*"),
        _ => byte_wildcards(rng.pick(MULTIBYTE_VALS)),
    };
    format!("{field}={glob}")
}

/// `value` with its first non-ASCII character spelled as one `?` per byte,
/// which matches `value` only when a glob reads bytes.
fn byte_wildcards(value: &str) -> String {
    let (at, ch) = value
        .char_indices()
        .find(|(_, ch)| !ch.is_ascii())
        .expect("a multi-byte value");
    let after = at + ch.len_utf8();
    format!(
        "{}{}{}",
        &value[..at],
        "?".repeat(ch.len_utf8()),
        &value[after..]
    )
}

/// The pattern sometimes ends a group, so `)` closes tight after a regex as
/// after any value.
fn random_field_pattern(rng: &mut Rng) -> String {
    let field = string_field(rng);
    let op = if rng.bool() { "=" } else { "!=" };
    let base = rng.pick(STRING_VALS);
    let other = rng.pick(STRING_VALS);
    let value = match rng.range(5) {
        0 => format!("{base}*"),
        1 => format!("/^{base}/"),
        2 => format!("{other},{base}*"),
        3 => format!("{other},{}?*,/{base}$/", &base[..1]),
        _ => format!("/^{base}/,{other}"),
    };
    let filter = format!("{field}{op}{value}");
    if rng.range(3) == 0 {
        let word = rng.pick(MESSAGE_WORDS);
        format!("({word} OR {filter})")
    } else {
        filter
    }
}

fn random_event(rng: &mut Rng) -> Map<String, Value> {
    let mut event = Map::new();

    // Exercise carried, null, and omitted text columns. The SQL harness adds
    // a schema witness row that carries both, so an omitted key is a NULL
    // cell beside it. A name no row carries is the absent case: the
    // `ABSENT_FIELDS` terms read those.
    match rng.range(6) {
        0 => {}
        1 => {
            event.insert("message".to_string(), Value::Null);
        }
        _ => {
            event.insert("message".to_string(), Value::String(random_message(rng)));
        }
    }

    match rng.range(6) {
        0 => {}
        1 => {
            event.insert("_raw".to_string(), Value::Null);
        }
        _ => {
            event.insert("_raw".to_string(), Value::String(random_message(rng)));
        }
    }

    for &field in FIELDS {
        if rng.range(6) != 0 {
            event.insert(field.to_string(), random_event_value(rng, field));
        }
    }

    event
}

fn random_message(rng: &mut Rng) -> String {
    let count = rng.range(4) + 1;
    let words: Vec<&str> = (0..count).map(|_| *rng.pick(MESSAGE_WORDS)).collect();
    words.join(" ")
}

fn random_event_value(rng: &mut Rng, field: &str) -> Value {
    match field {
        "severity" => {
            // OTel SeverityNumber 1-24, or null ~20% of the time to
            // exercise the `!=` NULL-inclusion semantics.
            if rng.range(5) == 0 {
                Value::Null
            } else {
                #[expect(trawl_probe_158, clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
                Value::Number(((rng.range(24) + 1) as i64).into())
            }
        }
        "status" => {
            // Status is typically numeric — always use a number to avoid
            // DuckDB conversion errors on comparison operators.
            Value::Number((*rng.pick(INT_VALS)).into())
        }
        "path" => Value::String((*rng.pick(PATH_VALS)).to_string()),
        _ if rng.range(5) == 0 => Value::String((*rng.pick(MULTIBYTE_VALS)).to_string()),
        _ => Value::String((*rng.pick(STRING_VALS)).to_string()),
    }
}

fn bind_params(params: &[SqlValue]) -> Vec<Box<dyn duckdb::ToSql>> {
    params
        .iter()
        .map(|v| -> Box<dyn duckdb::ToSql> {
            match v {
                SqlValue::String(s) => Box::new(s.clone()),
                SqlValue::Int(i) => Box::new(*i),
                SqlValue::Float(f) => Box::new(*f),
                SqlValue::Bool(b) => Box::new(*b),
                SqlValue::Timestamp(at) => Box::new(duckdb::types::Value::Timestamp(
                    duckdb::types::TimeUnit::Microsecond,
                    at.and_utc().timestamp_micros(),
                )),
            }
        })
        .collect()
}

fn sql_matches(conn: &Connection, emitted: &EmittedQuery) -> bool {
    sql_matches_strict(conn, emitted)
}

/// Emit `query` over the ndjson file at `path` with the columns a
/// `DESCRIBE` of its reader reports, as the executor's schema probe does
/// (ADR-0062), so a name the file lacks reads as NULL.
fn emit_described(
    conn: &Connection,
    query: &trawl_core::ast::Query,
    path: &str,
    anchor: trawl_core::context::EvalContext,
) -> Result<EmittedQuery, emitter::EmitError> {
    let reader = emitter::source_reader(path)?;
    let mut stmt = conn
        .prepare(&format!("DESCRIBE SELECT * FROM {reader}"))
        .expect("the source describes");
    let described: Vec<(String, String)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("the description reads")
        .collect::<Result<_, _>>()
        .expect("each column reads");
    let columns = emitter::InputColumns {
        cold: emitter::ColdColumns::described(described),
        hot: None,
    };
    emitter::emit_with_pins(query, path, &FieldTypes::new(), &columns, anchor)
}

fn schema_witness_event() -> Map<String, Value> {
    let mut event = Map::new();
    event.insert("message".into(), Value::String("schema witness".into()));
    event.insert("_raw".into(), Value::String("schema witness".into()));
    event.insert("service".into(), Value::String("schema-witness".into()));
    event.insert("status".into(), Value::from(-1));
    event.insert("host".into(), Value::String("schema-witness".into()));
    event.insert("path".into(), Value::String("/schema-witness".into()));
    event.insert("severity".into(), Value::from(1));
    event.insert("_parity_target".into(), Value::Bool(false));
    event
}

fn non_text_schema_witness_event() -> Map<String, Value> {
    let mut event = schema_witness_event();
    event.insert("message".into(), Value::from(123));
    event.insert("_raw".into(), Value::Bool(false));
    event.insert("service".into(), Value::String("non-text-witness".into()));
    event
}

#[test]
fn filter_matches_sql_parity() {
    let conn = Connection::open_in_memory().unwrap();
    let mut rng = Rng::new(0xDEAD_BEEF);
    let mut passed = 0u32;
    let mut skipped = 0u32;
    let mut read_absent = 0u32;
    let mut met_multibyte = 0u32;

    for i in 0..1000 {
        let dsl = random_dsl(&mut rng);
        let event = random_event(&mut rng);

        let Ok(query) = parser::parse(&dsl) else {
            skipped += 1;
            continue;
        };

        // A refusal must be both lanes' answer: a compile error mirrors an
        // emit error, and nothing else is skipped.
        let Ok(filter) = CompiledFilter::compile(&query.search, &FieldTypes::new()) else {
            let anchor = trawl_core::context::EvalContext::capture();
            assert!(
                emitter::emit(&query, "parity.ndjson", anchor).is_err(),
                "the live filter refused {dsl:?} and the emitter did not"
            );
            skipped += 1;
            continue;
        };
        // One anchor for both lanes: `last=` is clock-relative.
        let anchor = trawl_core::context::EvalContext::capture();
        let filter_result = filter
            .matches_at(&event, &anchor)
            .expect("a never stop never cancels");

        // Write event as ndjson (suffix required for emitter dispatch).
        let mut tmp = tempfile::Builder::new()
            .suffix(".ndjson")
            .tempfile()
            .unwrap();
        let mut target = event.clone();
        target.insert("_parity_target".into(), Value::Bool(true));
        let event_value = Value::Object(target);
        writeln!(tmp, "{event_value}").unwrap();
        writeln!(tmp, "{}", Value::Object(schema_witness_event())).unwrap();
        tmp.flush().unwrap();
        let tmp_path = tmp.path().to_str().expect("temp path is valid UTF-8");

        let emitted = emit_described(&conn, &query, tmp_path, anchor).unwrap_or_else(|e| {
            panic!("the live filter compiled {dsl:?} and the emitter refused it: {e}")
        });

        let sql_result = sql_matches_strict_row(&conn, &emitted, r#""_parity_target" = TRUE"#);

        assert_eq!(
            filter_result, sql_result,
            "PARITY MISMATCH (iteration {i})\n\
             dsl: {dsl:?}\n\
             event: {event:?}\n\
             filter: {filter_result}\n\
             sql: {sql_result}\n\
             emitted: {}\n\
             params: {:?}",
            emitted.sql, emitted.params
        );

        if ABSENT_FIELDS.iter().any(|name| dsl.contains(name)) {
            read_absent += 1;
        }
        // A glob beside a field holding a multi-byte value: the bytes a
        // `?` or a class reads differ from the characters.
        let multibyte = event
            .values()
            .any(|v| v.as_str().is_some_and(|s| !s.is_ascii()));
        if multibyte && (dsl.contains('?') || dsl.contains('[')) {
            met_multibyte += 1;
        }
        passed += 1;
    }

    eprintln!(
        "filter parity: {passed} passed, {skipped} skipped, {read_absent} read an absent field, \
         {met_multibyte} put a byte glob beside a multi-byte value"
    );
    assert!(
        met_multibyte >= 30,
        "too few iterations put a byte glob beside a multi-byte value: {met_multibyte}"
    );
    assert!(
        read_absent >= 100,
        "too few iterations read an absent field: {read_absent}"
    );
    assert!(
        passed >= 800,
        "too many skipped iterations: {skipped} skipped, {passed} passed"
    );
}

fn assert_parity(conn: &Connection, dsl: &str, event: &Map<String, Value>) {
    let query = parser::parse(dsl).expect("dsl parses");
    let filter =
        CompiledFilter::compile(&query.search, &FieldTypes::new()).expect("filter compiles");
    let anchor = trawl_core::context::EvalContext::capture();
    let filter_result = filter
        .matches_at(event, &anchor)
        .expect("a never stop never cancels");

    let mut tmp = tempfile::Builder::new()
        .suffix(".ndjson")
        .tempfile()
        .unwrap();
    writeln!(tmp, "{}", Value::Object(event.clone())).unwrap();
    tmp.flush().unwrap();
    let emitted =
        emitter::emit(&query, tmp.path().to_str().unwrap(), anchor).expect("emit succeeds");
    let sql_result = sql_matches(conn, &emitted);

    assert_eq!(
        filter_result, sql_result,
        "parity mismatch
dsl: {dsl:?}
event: {:?}
sql: {}",
        event, emitted.sql
    );
}

/// Assert text-search parity against a sparse target row while a second row
/// supplies `read_json_auto` with both text columns. The outer target filter
/// prevents the schema witness from affecting the answer under test.
fn assert_sparse_text_parity(
    conn: &Connection,
    dsl: &str,
    event: &Map<String, Value>,
    expected: bool,
) {
    let query = parser::parse(dsl).expect("dsl parses");
    let filter =
        CompiledFilter::compile(&query.search, &FieldTypes::new()).expect("filter compiles");
    let anchor = trawl_core::context::EvalContext::capture();
    let filter_result = filter
        .matches_at(event, &anchor)
        .expect("a never stop never cancels");

    let mut target = event.clone();
    target.insert("_parity_target".into(), Value::Bool(true));
    let mut tmp = tempfile::Builder::new()
        .suffix(".ndjson")
        .tempfile()
        .unwrap();
    writeln!(tmp, "{}", Value::Object(target)).unwrap();
    writeln!(tmp, "{}", Value::Object(schema_witness_event())).unwrap();
    // Force `read_json_auto` to infer heterogeneous text columns as JSON. The
    // target row can then prove both genuine JSON strings and non-string cells.
    writeln!(tmp, "{}", Value::Object(non_text_schema_witness_event())).unwrap();
    tmp.flush().unwrap();

    let emitted =
        emitter::emit(&query, tmp.path().to_str().unwrap(), anchor).expect("emit succeeds");
    let sql_result = sql_matches_strict_row(conn, &emitted, r#""_parity_target" = TRUE"#);
    assert_eq!(
        filter_result, sql_result,
        "sparse text parity mismatch\ndsl: {dsl:?}\nevent: {event:?}\nsql: {}",
        emitted.sql
    );
    assert_eq!(
        filter_result, expected,
        "wrong outcome for {dsl:?} on {event:?}"
    );
}

fn envelope_event(severity: Option<i64>, message: &str, raw: Option<&str>) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("_time".into(), Value::String("2026-01-01T12:00:00Z".into()));
    m.insert("service".into(), Value::String("nginx".into()));
    m.insert("host".into(), Value::String("web-1".into()));
    m.insert("message".into(), Value::String(message.into()));
    m.insert(
        "_raw".into(),
        raw.map_or(Value::Null, |r| Value::String(r.into())),
    );
    m.insert(
        "_severity".into(),
        severity.map_or(Value::Null, |n| Value::Number(n.into())),
    );
    m
}

fn assert_severity_parity(conn: &Connection, dsl: &str, stored: Option<i64>) -> bool {
    let ft = pinned(&[("_severity", CanonicalType::Severity)]);
    let query = parser::parse(dsl).expect("dsl parses");
    let filter = CompiledFilter::compile(&query.search, &ft).expect("filter compiles");

    let mut event = Map::new();
    event.insert("message".into(), Value::String("hello".into()));
    if let Some(n) = stored {
        event.insert("_severity".into(), Value::from(n));
    }
    let anchor = trawl_core::context::EvalContext::capture();
    let filter_result = filter
        .matches_at(&event, &anchor)
        .expect("a never stop never cancels");

    let tmp = tempfile::Builder::new()
        .suffix(".parquet")
        .tempfile()
        .unwrap();
    let source = tmp.path().to_str().unwrap().to_owned();
    let stored_sql = stored.map_or_else(
        || "CAST(NULL AS BIGINT)".to_owned(),
        |n| format!("CAST({n} AS BIGINT)"),
    );
    conn.execute_batch(&format!(
        "COPY (SELECT {stored_sql} AS \"_severity\", 'hello' AS message) \
         TO '{source}' (FORMAT PARQUET)"
    ))
    .expect("write typed parquet");

    let emitted = emitter::emit_with_pins(
        &query,
        &source,
        &ft,
        &emitter::InputColumns::unprobed(),
        anchor,
    )
    .expect("emit succeeds");
    let sql_result = sql_matches_strict(conn, &emitted);
    assert_eq!(
        filter_result, sql_result,
        "severity parity mismatch\ndsl: {dsl:?}\nstored: {stored:?}\nsql: {}\nparams: {:?}",
        emitted.sql, emitted.params
    );
    filter_result
}

#[test]
fn severity_band_parity_exhaustive() {
    let conn = Connection::open_in_memory().unwrap();
    let dsls = [
        "_severity=error",
        "_severity>=warn",
        "_severity>warn",
        "_severity<info",
        "_severity<=info",
        "_severity!=info",
        "_severity=error,fatal",
        "_severity=trace,notice",
        // The whole list collapses into one membership test over ladder
        // points, so a list naming the same band twice, or a band beside
        // a point inside it, must still be exactly that set.
        "_severity=warn,17",
        "_severity=error,err,error2",
        "_severity=warn,99",
        "_severity!=warn,error",
        // Out-of-ladder points collapse to one representative in the
        // render, because a SEVERITY subject is 1-24 or NULL. These cells
        // run over every stored number and the NULL, which is where a
        // naive constant-FALSE collapse would diverge from the live
        // matcher (NULL must stay UNKNOWN).
        "_severity=99,101,250",
        "_severity=-5,99",
        "_severity=error,99,101,250",
        "_severity!=99,101,250",
        "_severity=error2",
        "_severity=17",
        "_severity=warn*",
        "_severity=/^fatal/",
    ];
    for dsl in dsls {
        for sev in (1..=24).map(Some).chain([None]) {
            assert_severity_parity(&conn, dsl, sev);
        }
    }
}

#[test]
fn search_stage_ne_over_a_list_is_compositional_in_both_lanes() {
    let conn = Connection::open_in_memory().unwrap();
    for sev in (1..=24).map(Some).chain([None]) {
        let matched = assert_severity_parity(&conn, "_severity!=warn,error", sev);
        let expected = sev.is_none_or(|n| !(13..=20).contains(&n));
        assert_eq!(
            matched, expected,
            "WARN and ERROR bands are excluded; outside/NULL matches (stored {sev:?})"
        );
    }

    let ft = pinned(&[("status", CanonicalType::Varchar)]);
    for (event, expected) in [
        (status_event(&Value::from("200")), false),
        (status_event(&Value::from("0200")), false),
        (status_event(&Value::from("200.0")), false),
        (status_event(&Value::from("301")), false),
        (status_event(&Value::from("404")), true),
        (absent_status_event(), true),
    ] {
        assert_eq!(
            assert_pinned_parity(&conn, "status!=200,301", &event, &ft),
            expected,
            "event {event:?}"
        );
    }
}

#[test]
fn bare_search_raw_parity() {
    let conn = Connection::open_in_memory().unwrap();
    let cases: &[(&str, Option<i64>, &str, Option<&str>)] = &[
        ("connection", None, "clean text", Some("connection refused")),
        ("connection", None, "connection ok", Some("other")),
        ("connection", None, "clean", Some("other")),
        ("connection", None, "clean", None),
        ("connection", None, "connection", None),
        ("-connection", None, "clean", Some("connection refused")),
        ("-connection", None, "clean", Some("other")),
        ("-connection", None, "clean", None),
        (
            "\"connection refused\"",
            None,
            "clean",
            Some("xx connection refused yy"),
        ),
    ];
    for &(dsl, sev, message, raw) in cases {
        let event = envelope_event(sev, message, raw);
        assert_parity(&conn, dsl, &event);
    }
}

#[test]
fn sparse_text_containment_is_total_in_both_lanes() {
    let conn = Connection::open_in_memory().unwrap();
    let cases = [
        serde_json::json!({}),
        serde_json::json!({"message": null}),
        serde_json::json!({"_raw": null}),
        serde_json::json!({"message": "clean"}),
        serde_json::json!({"_raw": "clean"}),
        serde_json::json!({"message": "needle multi word alpha", "_raw": null}),
        serde_json::json!({"message": null, "_raw": "needle multi word beta"}),
        serde_json::json!({"message": "clean", "_raw": "also clean"}),
        serde_json::json!({"message": "beta", "_raw": "clean"}),
        serde_json::json!({"message": 123, "_raw": false}),
        serde_json::json!({"message": true, "_raw": 123}),
        serde_json::json!({"message": "123 true", "_raw": false}),
        serde_json::json!({"message": true, "_raw": "123 true"}),
    ];

    for value in cases {
        let Value::Object(event) = value else {
            unreachable!("fixtures are objects")
        };
        let contains = |needle: &str| {
            ["message", "_raw"].iter().any(|field| {
                event
                    .get(*field)
                    .and_then(Value::as_str)
                    .is_some_and(|text| text.to_ascii_lowercase().contains(needle))
            })
        };
        for (dsl, expected) in [
            ("needle", contains("needle")),
            ("-needle", !contains("needle")),
            ("NOT needle", !contains("needle")),
            (r#"NOT "multi word""#, !contains("multi word")),
            ("alpha OR NOT beta", contains("alpha") || !contains("beta")),
            ("123", contains("123")),
            ("NOT 123", !contains("123")),
            ("true", contains("true")),
            ("NOT true", !contains("true")),
        ] {
            assert_sparse_text_parity(&conn, dsl, &event, expected);
        }
    }
}

fn rows_selected_by_both_lanes(
    conn: &Connection,
    path: &str,
    rows: &[&'static str],
    dsl: &str,
) -> (Vec<&'static str>, Vec<&'static str>) {
    let query = parser::parse(dsl).expect("dsl parses");
    let filter =
        CompiledFilter::compile(&query.search, &FieldTypes::new()).expect("filter compiles");
    let anchor = trawl_core::context::EvalContext::capture();
    let filter_hits: Vec<&str> = rows
        .iter()
        .copied()
        .filter(|row| {
            let Value::Object(event) = serde_json::json!({"message": row}) else {
                unreachable!("fixtures are objects")
            };
            filter
                .matches_at(&event, &anchor)
                .expect("a never stop never cancels")
        })
        .collect();

    let emitted = emitter::emit(&query, path, anchor).expect("emit succeeds");
    let sql = format!(
        "SELECT \"message\" FROM ({}) AS _sub WHERE \"_parity_target\" = TRUE",
        emitted.sql
    );
    let params = bind_params(&emitted.params);
    let param_refs: Vec<&dyn duckdb::ToSql> = params.iter().map(AsRef::as_ref).collect();
    let mut stmt = conn.prepare(&sql).unwrap();
    let sql_rows: Vec<String> = stmt
        .query_map(param_refs.as_slice(), |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let sql_hits: Vec<&str> = rows
        .iter()
        .copied()
        .filter(|row| sql_rows.iter().any(|hit| hit == row))
        .collect();
    (filter_hits, sql_hits)
}

fn message_rows_file(rows: &[&str]) -> tempfile::NamedTempFile {
    let mut tmp = tempfile::Builder::new()
        .suffix(".ndjson")
        .tempfile()
        .unwrap();
    for row in rows {
        writeln!(
            tmp,
            "{}",
            serde_json::json!({"message": row, "_parity_target": true})
        )
        .unwrap();
    }
    writeln!(tmp, "{}", Value::Object(schema_witness_event())).unwrap();
    tmp.flush().unwrap();
    tmp
}

#[test]
fn text_search_metacharacters_are_literal_in_both_lanes() {
    const ROWS: [&str; 6] = ["user_42", "userX42", "100%", "100x", r"a\b", "axb"];
    let conn = Connection::open_in_memory().unwrap();
    let tmp = message_rows_file(&ROWS);
    let path = tmp.path().to_str().unwrap();

    let only = |hits: &[&'static str]| hits.to_vec();
    let all_but = |hits: &[&str]| -> Vec<&'static str> {
        ROWS.into_iter().filter(|row| !hits.contains(row)).collect()
    };
    let cases: Vec<(&str, Vec<&str>)> = vec![
        ("user_42", only(&["user_42"])),
        ("r_4", only(&["user_42"])),
        ("100%", only(&["100%"])),
        ("0%", only(&["100%"])),
        (r"a\b", only(&[r"a\b"])),
        (r"x_%\", only(&[])),
        (r#""user_42""#, only(&["user_42"])),
        (r#""a\\b""#, only(&[r"a\b"])),
        ("-user_42", all_but(&["user_42"])),
        ("NOT 0%", all_but(&["100%"])),
        (r"-a\b", all_but(&[r"a\b"])),
        (r#"NOT "r_4""#, all_but(&["user_42"])),
    ];

    for (dsl, expected) in cases {
        let (filter_hits, sql_hits) = rows_selected_by_both_lanes(&conn, path, &ROWS, dsl);
        assert_eq!(sql_hits, expected, "SQL lane for {dsl:?}");
        assert_eq!(filter_hits, expected, "in-memory lane for {dsl:?}");
    }
}

#[test]
fn regex_perl_classes_are_ascii_in_both_lanes() {
    const ROWS: [&str; 4] = ["\u{663}", "3", "\u{e9}", "e"];
    let conn = Connection::open_in_memory().unwrap();
    let tmp = message_rows_file(&ROWS);
    let path = tmp.path().to_str().unwrap();
    for (dsl, expected) in [
        (r"message=/\d+/", vec!["3"]),
        (r"message=/\w/", vec!["3", "e"]),
    ] {
        let (filter_hits, sql_hits) = rows_selected_by_both_lanes(&conn, path, &ROWS, dsl);
        assert_eq!(sql_hits, expected, "SQL lane for {dsl:?}");
        assert_eq!(filter_hits, expected, "in-memory lane for {dsl:?}");
    }
}

#[test]
fn text_search_folds_unicode_case_in_both_lanes() {
    const ROWS: [&str; 8] = ["É", "e", "ä", "a", "STRASSE", "STRASE", r"É_\%", r"ÉX\%"];
    let conn = Connection::open_in_memory().unwrap();
    let tmp = message_rows_file(&ROWS);
    let path = tmp.path().to_str().unwrap();

    let terms: [(&str, &[&str]); 4] = [
        ("é", &["e", "a", "STRASSE", "STRASE"]),
        ("Ä", &["a", "e", "STRASSE", "STRASE", r"ÉX\%"]),
        ("straße", &["STRASE", "É", "ä"]),
        (r"é_\%", &[r"ÉX\%", "É", "e"]),
    ];

    for (term, never) in terms {
        let quoted = format!("\"{}\"", term.replace('\\', r"\\"));
        let positives = [term.to_owned(), quoted.clone()];
        let negations = [
            format!("-{term}"),
            format!("NOT {term}"),
            format!("NOT {quoted}"),
        ];
        for dsl in positives.iter().chain(&negations) {
            let (filter_hits, sql_hits) = rows_selected_by_both_lanes(&conn, path, &ROWS, dsl);
            assert_eq!(filter_hits, sql_hits, "lanes disagree on {dsl:?}");
            let negated = negations.contains(dsl);
            for row in never {
                assert_eq!(
                    sql_hits.contains(row),
                    negated,
                    "{dsl:?} over {row:?}: the row must never contain {term:?}"
                );
            }
        }
    }
}

#[test]
fn text_search_folds_with_duckdbs_lowercase_table_in_both_lanes() {
    const ROWS: [&str; 14] = [
        "Ɤ", "ɤ", "i", "I", "İ", "ı", "i\u{307}", "\u{1C89}", "\u{1C8A}", "ß", "ẞ", "Σ", "σ", "ς",
    ];
    const TERMS: [&str; 12] = [
        "ɤ", "Ɤ", "İ", "i\u{307}", "i", "\u{1C89}", "\u{1C8A}", "ß", "ẞ", "Σ", "σ", "ς",
    ];
    let conn = Connection::open_in_memory().unwrap();
    let tmp = message_rows_file(&ROWS);
    let path = tmp.path().to_str().unwrap();

    for term in TERMS {
        let quoted = format!("\"{term}\"");
        let negations = [
            format!("-{term}"),
            format!("NOT {term}"),
            format!("NOT {quoted}"),
        ];
        let mut selected = None;
        for dsl in [term.to_owned(), quoted.clone()].iter().chain(&negations) {
            let (filter_hits, sql_hits) = rows_selected_by_both_lanes(&conn, path, &ROWS, dsl);
            assert_eq!(filter_hits, sql_hits, "lanes disagree on {dsl:?}");
            let positive: Vec<&str> = if negations.contains(dsl) {
                ROWS.into_iter()
                    .filter(|row| !sql_hits.contains(row))
                    .collect()
            } else {
                sql_hits
            };
            assert_eq!(
                *selected.get_or_insert_with(|| positive.clone()),
                positive,
                "{dsl:?} selects other rows than its spellings"
            );
        }
        let selected = selected.expect("five spellings ran");
        assert!(
            !selected.is_empty() && selected.len() < ROWS.len(),
            "{term:?} selects {selected:?}, so the case proves nothing"
        );
    }

    for (term, raw) in [("ɤ", "Ɤ"), ("İ", "i"), ("i\u{307}", "İ")] {
        let event = envelope_event(None, "clean", Some(raw));
        for dsl in [
            term.to_owned(),
            format!("\"{term}\""),
            format!("-{term}"),
            format!("NOT {term}"),
            format!("NOT \"{term}\""),
        ] {
            assert_parity(&conn, &dsl, &event);
        }
    }
}

#[test]
fn where_severity_band_parity_exhaustive() {
    let conn = Connection::open_in_memory().unwrap();
    let ft = pinned(&[
        ("_severity", CanonicalType::Severity),
        ("status", CanonicalType::BigInt),
    ]);
    let dsls = [
        "* | where _severity == \"error\"",
        "* | where _severity != \"info\"",
        "* | where _severity >= \"warn\"",
        "* | where _severity > \"warn\"",
        "* | where _severity < \"info\"",
        "* | where _severity <= \"info\"",
        "* | where _severity == \"notice\"",
        "* | where _severity == \"error2\"",
        "* | where _severity == 17",
        "* | where _severity == \"error\" and status == 500",
        "* | where not (_severity == \"error\")",
        "* | where _severity in (\"warn\", \"error\")",
        // The strict lane, where `!=` really negates: an all-out-of-ladder
        // set must answer FALSE for every stored number and UNKNOWN for
        // the absent one, and its negation TRUE / UNKNOWN respectively —
        // which is what makes the one representative (rather than dropping
        // the points) necessary.
        "* | where _severity in (99, 101, 250)",
        "* | where _severity in (\"error\", 99, 101, 250)",
        "* | where _severity != 99",
        "* | where not (_severity in (99, 101))",
        // The out-of-ladder 0 sits beside the TRACE band, so the render
        // widens to `BETWEEN 0 AND 4` rather than emitting 0 separately.
        // That is sound only because no stored severity is ever 0, and the
        // negation is where an unsound widening would show.
        "* | where _severity in (0, \"trace\")",
        "* | where not (_severity in (0, \"trace\"))",
        "* | where not (_severity in (0, 25))",
    ];
    for dsl in dsls {
        for sev in (1..=24).map(Some).chain([None]) {
            let mut event = envelope_event(sev, "hello", None);
            event.insert("status".into(), Value::Number(500.into()));
            assert_where_parity_over_severity(&conn, dsl, &event, &ft, sev);
        }
    }
}

fn assert_where_parity_over_severity(
    conn: &Connection,
    dsl: &str,
    event: &Map<String, Value>,
    ft: &FieldTypes,
    stored: Option<i64>,
) {
    let (query, condition) = where_condition(dsl);
    let scope = trawl_core::pin_scope::PinScope::root(ft);
    let eval_result = eval_truth(&live_eval(
        &condition,
        &trawl_core::row::from_json(event),
        &scope,
        &trawl_core::context::EvalContext::capture(),
    ));

    let tmp = tempfile::Builder::new()
        .suffix(".parquet")
        .tempfile()
        .unwrap();
    let source = tmp.path().to_str().unwrap().to_owned();
    let stored_sql = stored.map_or_else(
        || "CAST(NULL AS BIGINT)".to_owned(),
        |n| format!("CAST({n} AS BIGINT)"),
    );
    conn.execute_batch(&format!(
        "COPY (SELECT {stored_sql} AS \"_severity\", CAST(500 AS BIGINT) AS status, \
         'hello' AS message) TO '{source}' (FORMAT PARQUET)"
    ))
    .expect("write typed parquet");

    let emitted = emitter::emit_with_pins(
        &query,
        &source,
        ft,
        &emitter::InputColumns::unprobed(),
        trawl_core::context::EvalContext::capture(),
    )
    .expect("emit succeeds");
    let sql_result = sql_matches_strict(conn, &emitted);
    assert_eq!(
        eval_result == Some(true),
        sql_result,
        "where severity parity mismatch\ndsl: {dsl:?}\nstored: {stored:?}\nsql: {}",
        emitted.sql
    );
}

/// `last=` windows evaluate against `_time` identically in SQL and the
/// in-memory filter (times chosen far from the boundary — no race).
#[test]
fn time_filter_parity_on_time_column() {
    let conn = Connection::open_in_memory().unwrap();
    for (age_secs, dsl) in [(10, "last=1h"), (10 * 3600, "last=1h"), (30, "last=2m")] {
        let ts = (chrono::Utc::now() - chrono::Duration::seconds(age_secs))
            .to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
        let mut event = envelope_event(Some(9), "hello", None);
        event.insert("_time".into(), Value::String(ts));
        assert_parity(&conn, dsl, &event);
    }
}

const BOUND_EVENTS: &[(&str, Option<&str>)] = &[
    ("pre-epoch", Some("1969-12-31T23:59:59.999999Z")),
    ("epoch", Some("1970-01-01T00:00:00.000000Z")),
    ("eve", Some("2026-03-13T23:59:59.999999Z")),
    ("midnight", Some("2026-03-14T00:00:00.000000Z")),
    ("midnight+1us", Some("2026-03-14T00:00:00.000001Z")),
    ("nine-1us", Some("2026-03-14T08:59:59.999999Z")),
    ("nine", Some("2026-03-14T09:00:00.000000Z")),
    ("nine+1us", Some("2026-03-14T09:00:00.000001Z")),
    ("frac", Some("2026-03-14T09:00:00.123456Z")),
    ("frac+1us", Some("2026-03-14T09:00:00.123457Z")),
    ("next-day", Some("2026-03-15T00:00:00.000000Z")),
    ("no-time", None),
];

#[test]
#[expect(trawl_probe_159, clippy::too_many_lines)]
fn search_time_bound_parity() {
    const FROM_MIDNIGHT: &[&str] = &[
        "midnight",
        "midnight+1us",
        "nine-1us",
        "nine",
        "nine+1us",
        "frac",
        "frac+1us",
        "next-day",
    ];
    const BEFORE_MIDNIGHT: &[&str] = &["pre-epoch", "epoch", "eve"];
    const FROM_NINE: &[&str] = &["nine", "nine+1us", "frac", "frac+1us", "next-day"];
    const BEFORE_NINE: &[&str] = &[
        "pre-epoch",
        "epoch",
        "eve",
        "midnight",
        "midnight+1us",
        "nine-1us",
    ];
    const ALL_TIMED: &[&str] = &[
        "pre-epoch",
        "epoch",
        "eve",
        "midnight",
        "midnight+1us",
        "nine-1us",
        "nine",
        "nine+1us",
        "frac",
        "frac+1us",
        "next-day",
    ];
    let cases: &[(&str, &[&str])] = &[
        (r#"earliest="2026-03-14""#, FROM_MIDNIGHT),
        (r#"latest="2026-03-14""#, BEFORE_MIDNIGHT),
        (r#"earliest="2026-03-14T09:00:00""#, FROM_NINE),
        (r#"latest="2026-03-14 09:00:00""#, BEFORE_NINE),
        (
            r#"earliest="2026-03-14T09:00:00.123457""#,
            &["frac+1us", "next-day"],
        ),
        (
            r#"latest="2026-03-14T09:00:00.123457""#,
            &[
                "pre-epoch",
                "epoch",
                "eve",
                "midnight",
                "midnight+1us",
                "nine-1us",
                "nine",
                "nine+1us",
                "frac",
            ],
        ),
        (r#"earliest="2026-03-14T09:00:00Z""#, FROM_NINE),
        (r#"earliest="2026-03-14T09:00:00+05:30""#, FROM_NINE),
        (r#"latest="2026-03-14T09:00:00-08:00""#, BEFORE_NINE),
        (
            r#"earliest="epoch""#,
            &[
                "epoch",
                "eve",
                "midnight",
                "midnight+1us",
                "nine-1us",
                "nine",
                "nine+1us",
                "frac",
                "frac+1us",
                "next-day",
            ],
        ),
        (r#"latest="epoch""#, &["pre-epoch"]),
        (r#"latest="infinity""#, ALL_TIMED),
        (r#"earliest="infinity""#, &[]),
        (r#"earliest="-infinity""#, ALL_TIMED),
        (r#"latest="-infinity""#, &[]),
        (
            r#"earliest="2026-03-14T00:00:00.000001" latest="2026-03-14T09:00:00.000001""#,
            &["midnight+1us", "nine-1us", "nine"],
        ),
        (
            r#"earliest="2026-03-14" latest="2026-03-15""#,
            &[
                "midnight",
                "midnight+1us",
                "nine-1us",
                "nine",
                "nine+1us",
                "frac",
                "frac+1us",
            ],
        ),
        (r#"earliest="2026-03-15" latest="2026-03-14""#, &[]),
        (
            r#"earliest="2026-03-15" earliest="2026-03-14T09:00:00""#,
            FROM_NINE,
        ),
    ];

    let events: Vec<(&str, Map<String, Value>)> = BOUND_EVENTS
        .iter()
        .map(|(id, time)| {
            let mut event = Map::new();
            event.insert("id".into(), Value::String((*id).to_owned()));
            if let Some(time) = time {
                event.insert("_time".into(), Value::String((*time).to_owned()));
            }
            (*id, event)
        })
        .collect();
    let mut file = tempfile::Builder::new()
        .suffix(".ndjson")
        .tempfile()
        .unwrap();
    for (_, event) in &events {
        writeln!(file, "{}", Value::Object(event.clone())).unwrap();
    }
    file.flush().unwrap();
    let path = file.path().to_str().unwrap();

    // The session zone every engine connection pins, so a zoned `_time`
    // column reads as UTC whatever this machine's zone is.
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(trawl_core::conform::SESSION_TIME_ZONE_SQL)
        .unwrap();
    let anchor = trawl_core::context::EvalContext::capture();
    for (dsl, want) in cases {
        let query = parser::parse(dsl).unwrap_or_else(|e| panic!("{dsl} parses: {e:?}"));

        let filter =
            CompiledFilter::compile(&query.search, &FieldTypes::new()).expect("filter compiles");
        let live: Vec<&str> = events
            .iter()
            .filter(|(_, event)| {
                filter
                    .matches_at(event, &anchor)
                    .expect("a never stop never cancels")
            })
            .map(|(id, _)| *id)
            .collect();

        let emitted = emitter::emit(&query, path, anchor).expect("emit succeeds");
        let sql = format!("SELECT \"id\" FROM ({}) AS _sub", emitted.sql);
        let params = bind_params(&emitted.params);
        let param_refs: Vec<&dyn duckdb::ToSql> = params.iter().map(AsRef::as_ref).collect();
        let mut stmt = conn.prepare(&sql).unwrap();
        let rows: Vec<String> = stmt
            .query_map(param_refs.as_slice(), |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let batch: Vec<&str> = events
            .iter()
            .map(|(id, _)| *id)
            .filter(|id| rows.iter().any(|row| row == id))
            .collect();

        assert_eq!(live, *want, "live lane, {dsl}");
        assert_eq!(batch, *want, "batch lane, {dsl}\nsql: {}", emitted.sql);
    }
}

fn sql_matches_strict(conn: &Connection, emitted: &EmittedQuery) -> bool {
    sql_matches_strict_row(conn, emitted, "TRUE")
}

fn sql_matches_strict_row(conn: &Connection, emitted: &EmittedQuery, row_filter: &str) -> bool {
    let count_sql = format!(
        "SELECT count(*)::BIGINT FROM ({}) AS _sub WHERE {row_filter}",
        emitted.sql
    );
    let params = bind_params(&emitted.params);
    let param_refs: Vec<&dyn duckdb::ToSql> = params.iter().map(AsRef::as_ref).collect();
    let count: i64 = conn
        .query_row(&count_sql, param_refs.as_slice(), |row| row.get(0))
        .unwrap_or_else(|e| {
            panic!(
                "unexpected DuckDB error: {e}\nsql: {count_sql}\nparams: {:?}",
                emitted.params
            )
        });
    count > 0
}

fn pinned(entries: &[(&str, CanonicalType)]) -> FieldTypes {
    let mut ft = FieldTypes::new();
    for (field, ty) in entries {
        ft.insert(field, *ty);
    }
    ft
}

/// Non-null events ride ndjson (`read_json` infers VARCHAR for JSON
/// strings, BIGINT for JSON ints). An all-null event would infer a JSON
/// column instead, so the null case goes through a parquet COPY harness
/// that types the column explicitly. An absent key takes that same parquet
/// path, because in batch it is the null case.
fn assert_pinned_parity(
    conn: &Connection,
    dsl: &str,
    event: &Map<String, Value>,
    ft: &FieldTypes,
) -> bool {
    let query = parser::parse(dsl).expect("dsl parses");
    let filter = CompiledFilter::compile(&query.search, ft).expect("filter compiles");
    let anchor = trawl_core::context::EvalContext::capture();
    let filter_result = filter
        .matches_at(event, &anchor)
        .expect("a never stop never cancels");

    // Keep the temp files alive for the duration of the SQL run.
    let _guard: Box<dyn std::any::Any>;
    let source = if matches!(event.get("status"), None | Some(&Value::Null)) {
        let tmp = tempfile::Builder::new()
            .suffix(".parquet")
            .tempfile()
            .unwrap();
        let path = tmp.path().to_str().unwrap().to_owned();
        let ty = match ft.get("status") {
            Some(t) => t.as_duckdb(),
            None => "VARCHAR",
        };
        conn.execute_batch(&format!(
            "COPY (SELECT CAST(NULL AS {ty}) AS status, 'hello' AS message) \
             TO '{path}' (FORMAT PARQUET)"
        ))
        .expect("write typed-null parquet");
        _guard = Box::new(tmp);
        path
    } else {
        let mut tmp = tempfile::Builder::new()
            .suffix(".ndjson")
            .tempfile()
            .unwrap();
        writeln!(tmp, "{}", Value::Object(event.clone())).unwrap();
        tmp.flush().unwrap();
        let path = tmp.path().to_str().unwrap().to_owned();
        _guard = Box::new(tmp);
        path
    };
    let emitted = emitter::emit_with_pins(
        &query,
        &source,
        ft,
        &emitter::InputColumns::unprobed(),
        anchor,
    )
    .expect("emit succeeds");
    let sql_result = sql_matches_strict(conn, &emitted);

    assert_eq!(
        filter_result, sql_result,
        "pinned parity mismatch\ndsl: {dsl:?}\nevent: {event:?}\nsql: {}\nparams: {:?}",
        emitted.sql, emitted.params
    );
    filter_result
}

/// The wire shape and the stored shape are not the same thing once a pin
/// exists: a wire `200` and a wire `"200"` both conform to the DOUBLE
/// `200.0`, and no `read_json` inference reproduces that.
fn assert_pinned_parity_over_column(
    conn: &Connection,
    dsl: &str,
    event: &Map<String, Value>,
    ft: &FieldTypes,
    stored_sql: &str,
) -> bool {
    let lanes = lanes_over_column(conn, dsl, event, ft, stored_sql);
    assert_eq!(
        lanes.live, lanes.sql,
        "pinned parity mismatch\ndsl: {dsl:?}\nevent: {event:?}\nstored: {stored_sql}\nsql: {}\nparams: {:?}",
        lanes.emitted.sql, lanes.emitted.params
    );
    lanes.live
}

struct Lanes {
    live: bool,
    sql: bool,
    emitted: EmittedQuery,
}

fn lanes_over_column(
    conn: &Connection,
    dsl: &str,
    event: &Map<String, Value>,
    ft: &FieldTypes,
    stored_sql: &str,
) -> Lanes {
    let query = parser::parse(dsl).expect("dsl parses");
    let filter = CompiledFilter::compile(&query.search, ft).expect("filter compiles");
    let anchor = trawl_core::context::EvalContext::capture();
    let live = filter
        .matches_at(event, &anchor)
        .expect("a never stop never cancels");

    let tmp = tempfile::Builder::new()
        .suffix(".parquet")
        .tempfile()
        .unwrap();
    let source = tmp.path().to_str().unwrap().to_owned();
    conn.execute_batch(&format!(
        "COPY (SELECT {stored_sql} AS status, 'hello' AS message) \
         TO '{source}' (FORMAT PARQUET)"
    ))
    .expect("write typed parquet");

    let emitted = emitter::emit_with_pins(
        &query,
        &source,
        ft,
        &emitter::InputColumns::unprobed(),
        anchor,
    )
    .expect("emit succeeds");
    let sql = sql_matches_strict(conn, &emitted);
    Lanes { live, sql, emitted }
}

fn status_event(value: &Value) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("status".into(), value.clone());
    m.insert("message".into(), Value::String("hello".into()));
    m
}

fn absent_status_event() -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("message".into(), Value::String("hello".into()));
    m
}

/// `status` rather than `_severity` on purpose: the harness's one pinned
/// column is what makes the stored value spellable, and the rule table
/// binds by the pin, never by the name.
#[test]
fn pinned_severity_matrix_parity() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(trawl_core::conform::SESSION_TIME_ZONE_SQL)
        .unwrap();
    let ft = pinned(&[("status", CanonicalType::Severity)]);

    let cases: &[(&str, i64, bool)] = &[
        ("status=error", 17, true),
        ("status=error", 20, true),
        ("status=error", 16, false),
        ("status=error", 21, false),
        ("status=err", 18, true),
        ("status=WARN", 13, true),
        ("status=warning", 16, true),
        ("status=error2", 18, true),
        ("status=error2", 17, false),
        ("status=warn4", 16, true),
        ("status=17", 17, true),
        ("status=17", 18, false),
        ("status>=warn", 13, true),
        ("status>=warn", 12, false),
        ("status>error", 18, true),
        ("status<info", 8, true),
        ("status<=fatal", 21, true),
        ("status!=error", 9, true),
        ("status!=error", 17, false),
        ("status=warn,error", 14, true),
        ("status=warn,error", 21, false),
        // Glob and regex match the canonical token text, so a band's
        // prefix glob is exactly its four rungs.
        ("status=warn*", 13, true),
        ("status=warn*", 16, true),
        ("status=warn*", 17, false),
        ("status=/^error2$/", 18, true),
        ("status=/^error2$/", 17, false),
    ];

    for (dsl, stored, expected) in cases {
        let event = status_event(&Value::from(*stored));
        let got = assert_pinned_parity_over_column(
            &conn,
            dsl,
            &event,
            &ft,
            &format!("CAST({stored} AS BIGINT)"),
        );
        assert_eq!(got, *expected, "{dsl} over stored {stored}");
    }

    for (dsl, expected) in [
        ("status=error", false),
        ("status>=warn", false),
        ("status!=error", true),
    ] {
        let event = status_event(&Value::from(99));
        let got = assert_pinned_parity_over_column(&conn, dsl, &event, &ft, "CAST(NULL AS BIGINT)");
        assert_eq!(got, expected, "{dsl} over an out-of-ladder value");
    }

    let query = parser::parse("status=spicy").expect("dsl parses");
    let filter_err = CompiledFilter::compile(&query.search, &ft).expect_err("filter refuses");
    let emit_err = emitter::emit_with_pins(
        &query,
        "/x/*.parquet",
        &ft,
        &emitter::InputColumns::unprobed(),
        trawl_core::context::EvalContext::capture(),
    )
    .expect_err("emit refuses");
    assert_eq!(filter_err.to_string(), emit_err.to_string());
    assert!(
        filter_err.to_string().contains("unknown severity value"),
        "{filter_err}"
    );
}

#[test]
fn pinned_varchar_matrix_parity() {
    let conn = Connection::open_in_memory().unwrap();
    let ft = pinned(&[("status", CanonicalType::Varchar)]);
    let values = [
        Value::String("200".into()),
        Value::String("404".into()),
        Value::String("accepted".into()),
        Value::String("0".into()),
        Value::String("1.5".into()),
        // Values inside DuckDB's DECIMAL(38,6) cast domain but outside
        // `str::parse` — batch counts them as numbers, so the live matcher
        // must too (whitespace, `_` separators, leading zeros).
        Value::String(" 200".into()),
        Value::String("200_000".into()),
        Value::String("0404".into()),
        Value::String("+5".into()),
        Value::String("1e3".into()),
        Value::String("nan".into()),
        Value::String("inf".into()),
        Value::String("-inf".into()),
        Value::String("1e40".into()),
        Value::String("9007199254740993".into()),
        Value::String("0x10".into()),
        Value::Null,
    ];
    let dsls = [
        "status=200",
        "status!=200",
        "status=200,301",
        "status!=200,301",
        "status=200,accepted",
        "status=accepted",
        "status!=accepted",
        "status>400",
        "status>=400",
        "status<400",
        "status<=400",
        "status>=0",
        "status>1",
        "status<2",
        "status>accepted",
        "status<accepted",
        "status>nan",
        "status<inf",
        "status>=1e40",
        "status=nan",
        "status!=nan",
        "status=9007199254740993",
        "status!=9007199254740993",
        "status>9007199254740992",
        "status=2*",
        "status=/2.*/",
        "NOT status>=400",
        "NOT status<400",
        "NOT status=200",
        "NOT status!=200",
        "NOT status=200,301",
        "NOT status=accepted",
        "NOT status>accepted",
        "NOT status=2*",
        "NOT status=/2.*/",
    ];
    let events = values
        .iter()
        .map(status_event)
        .chain(std::iter::once(absent_status_event()));
    for event in events {
        for dsl in dsls {
            assert_pinned_parity(&conn, dsl, &event, &ft);
        }
    }
}

#[test]
fn pinned_bigint_pattern_parity() {
    let conn = Connection::open_in_memory().unwrap();
    let ft = pinned(&[("status", CanonicalType::BigInt)]);
    let dsls = [
        "status=4*",
        "status=2*",
        "status=/4.*/",
        "status=/^40.$/",
        "status=404",
        "status>=400",
        "status!=200",
        "NOT status=4*",
        "NOT status>=400",
        "NOT status!=200",
    ];
    let events = [200i64, 404, 0, 4]
        .into_iter()
        .map(|v| status_event(&Value::Number(v.into())))
        .chain(std::iter::once(absent_status_event()));
    for event in events {
        for dsl in dsls {
            assert_pinned_parity(&conn, dsl, &event, &ft);
        }
    }
}

#[test]
fn pinned_double_pattern_parity() {
    let conn = Connection::open_in_memory().unwrap();
    let ft = pinned(&[("status", CanonicalType::Double)]);
    let patterns = [
        "status=2*",
        "status=200*",
        "status=/^200$/",
        r"status=/^200\.0$/",
        r"status=/^-?[0-9]+\.0$/",
        "status=/e[+-]/",
        "status=/^0.0$/",
        r"status=/^-0\.0$/",
        "NOT status=/^200$/",
        r"NOT status=/^200\.0$/",
        "NOT status=2*",
    ];
    let natives = [
        "status=200",
        "status>=400",
        "status!=200",
        "NOT status>=400",
    ];
    let cases = [
        (Value::from(200), "CAST(200 AS DOUBLE)"),
        (Value::from(200.0), "CAST(200 AS DOUBLE)"),
        (Value::from("200"), "CAST(200 AS DOUBLE)"),
        (Value::from(0), "CAST(0 AS DOUBLE)"),
        // Negative zero keeps its sign in DuckDB's rendering. Spelled as
        // a product because the SQL literal `-0.0` constant-folds to
        // positive zero — the stored value would not be the one under
        // test.
        (Value::from(-0.0), "CAST(0.0 AS DOUBLE) * -1"),
        (Value::from(-3), "CAST(-3 AS DOUBLE)"),
        (Value::from(1.5), "CAST(1.5 AS DOUBLE)"),
        (Value::from(404), "CAST(404 AS DOUBLE)"),
        // Sci-notation shapes: the exponent is signed and two-digit wide
        // in DuckDB, unsigned and unpadded in Rust's own rendering.
        (Value::from(1e-7), "CAST(1e-7 AS DOUBLE)"),
        (
            Value::from(123_456_789_012_345_680i64),
            "CAST(123456789012345680 AS DOUBLE)",
        ),
    ];
    for (wire, stored) in cases {
        let event = status_event(&wire);
        for dsl in patterns.iter().chain(natives.iter()) {
            assert_pinned_parity_over_column(&conn, dsl, &event, &ft, stored);
        }
    }
    // A wire value the pin NULLs out: no numeric reading, so the pattern
    // target is a NULL column in batch and `None` in memory.
    let unreadable = status_event(&Value::from("accepted"));
    for dsl in patterns {
        assert_pinned_parity_over_column(&conn, dsl, &unreadable, &ft, "CAST(NULL AS DOUBLE)");
    }
    for event in [status_event(&Value::Null), absent_status_event()] {
        for dsl in patterns.iter().chain(natives.iter()) {
            assert_pinned_parity(&conn, dsl, &event, &ft);
        }
    }
}

/// In `DuckDB`'s total order, which a live filter on a DOUBLE pin uses, every
/// NaN equals every other NaN whatever its sign and outranks `inf`, so
/// `status=nan` matches a stored NaN where Rust's IEEE `==` would not.
#[test]
fn pinned_double_special_value_parity() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(trawl_core::conform::SESSION_TIME_ZONE_SQL)
        .unwrap();
    let ft = pinned(&[("status", CanonicalType::Double)]);

    // (wire value, the stored DOUBLE, `status=nan`, `status>1.5`)
    let cases = [
        (Value::from("nan"), "CAST('nan' AS DOUBLE)", true, true),
        (Value::from("-nan"), "CAST('-nan' AS DOUBLE)", true, true),
        (Value::from("inf"), "CAST('inf' AS DOUBLE)", false, true),
        (Value::from("-inf"), "CAST('-inf' AS DOUBLE)", false, false),
        (Value::from(1.5), "CAST(1.5 AS DOUBLE)", false, false),
        (Value::from(2.5), "CAST(2.5 AS DOUBLE)", false, true),
        // Negative zero, spelled as a product: the SQL literal `-0.0`
        // constant-folds to positive zero.
        (Value::from(-0.0), "CAST(0.0 AS DOUBLE) * -1", false, false),
        (Value::from(0), "CAST(0 AS DOUBLE)", false, false),
    ];
    let dsls = [
        "status=nan",
        "status=-nan",
        "status!=nan",
        "status<nan",
        "status>nan",
        "status>=nan",
        "status<=nan",
        "NOT status=nan",
        "status>1.5",
        "status<1.5",
        "status=inf",
        "status=0",
        "status=-0.0",
        "status=nan,1.5",
        "status!=nan,1.5",
    ];
    for (wire, stored, equals_nan, above_one_and_a_half) in cases {
        let event = status_event(&wire);
        for dsl in dsls {
            let agreed = assert_pinned_parity_over_column(&conn, dsl, &event, &ft, stored);
            match dsl {
                "status=nan" => assert_eq!(agreed, equals_nan, "{dsl} over {wire:?}"),
                "status>1.5" => assert_eq!(agreed, above_one_and_a_half, "{dsl} over {wire:?}"),
                _ => {}
            }
        }
    }

    for event in [status_event(&Value::Null), absent_status_event()] {
        for dsl in dsls {
            let widened = dsl.contains("!=");
            assert_eq!(
                assert_pinned_parity(&conn, dsl, &event, &ft),
                widened,
                "{dsl} over a NULL column"
            );
        }
    }
}

/// `DuckDB` folds `"Status"` onto the physical `status`, and ingest folds
/// every incoming field name, so the matcher must read the same folded key.
#[test]
fn mixed_case_field_reference_parity() {
    let conn = Connection::open_in_memory().unwrap();
    let ft = pinned(&[("status", CanonicalType::Varchar)]);
    let dsls = [
        "Status=200",
        "Status!=200",
        "STATUS!=200",
        "Status=200,301",
        "Status>=400",
        "Status=2*",
        "Status=/2.*/",
        "NOT Status!=200",
    ];
    let values = [
        Value::String("200".into()),
        Value::String("404".into()),
        Value::String("accepted".into()),
        Value::Null,
    ];
    let events = values
        .iter()
        .map(status_event)
        .chain(std::iter::once(absent_status_event()));
    for event in events {
        for dsl in dsls {
            assert_pinned_parity(&conn, dsl, &event, &ft);
        }
    }
}

/// `guarded_cast` parses zone-bearing values through `TIMESTAMPTZ`, so the
/// session writing the parquet is pinned to UTC as every conforming
/// connection is.
#[test]
fn pinned_timestamp_pattern_parity() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(trawl_core::conform::SESSION_TIME_ZONE_SQL)
        .unwrap();
    let ft = pinned(&[("_time", CanonicalType::Timestamp)]);
    let values = [
        Value::String("2026-01-15T09:00:00.000000Z".into()),
        Value::String("2026-01-15T09:00:00.123456Z".into()),
        Value::String("2026-01-15T22:00:00.000000Z".into()),
        Value::String("2026-01-15 09:00:00".into()),
        Value::String("2026-01-15".into()),
        // Zone-bearing: the offset is applied, so the stored hour moves.
        Value::String("2026-01-15T09:00:00+05:30".into()),
        Value::String("2026-01-15T09:00:00-08:00".into()),
        Value::String("2026-01-15T09:00:00+0530".into()),
        Value::String("2026-01-15T09:00:00+02".into()),
        Value::String("epoch".into()),
        Value::String("2026-01-15 09:00:00 UTC".into()),
        Value::String("2026-01-15 24:00:00".into()),
        Value::String("2026-01-15T09:00+00:00".into()),
        // No timestamp reading → NULL column / UNKNOWN matcher.
        Value::String("yesterday-ish".into()),
        Value::String("1737000000".into()),
        Value::Null,
    ];
    let dsls = [
        "_time=/T09:/",
        "_time=/ 09:/",
        // the hour an applied offset moves the value to
        "_time=/T03:30/",
        "_time=/T17:00/",
        "_time=/T07:00/",
        "_time=/Z$/",
        r"_time=/\.000000Z$/",
        r"_time=/\.123456Z$/",
        // date prefix (glob and regex), incl. the day hour-24 rolls into
        "_time=2026-01-15*",
        "_time=2026-01-16*",
        "_time=2026-01-15T09*",
        "_time=/^2026-01-15/",
        // the keyword instant's own date
        "_time=1970-01-01*",
        // NOT over each shape: UNKNOWN must not invert into a live match
        "NOT _time=/T09:/",
        "NOT _time=/Z$/",
        "NOT _time=2026-01-15T09*",
    ];

    for value in &values {
        let mut event = Map::new();
        event.insert("_time".into(), value.clone());
        event.insert("message".into(), Value::String("hello".into()));

        let tmp = tempfile::Builder::new()
            .suffix(".parquet")
            .tempfile()
            .unwrap();
        let path = tmp.path().to_str().unwrap().to_owned();
        let wire = match value {
            Value::String(s) => format!("'{s}'"),
            _ => "CAST(NULL AS VARCHAR)".to_owned(),
        };
        let stored = trawl_core::conform::guarded_cast(&wire, CanonicalType::Timestamp);
        conn.execute_batch(&format!(
            "COPY (SELECT {stored} AS _time, 'hello' AS message) TO '{path}' (FORMAT PARQUET)"
        ))
        .expect("write timestamp parquet");

        for dsl in dsls {
            let query = parser::parse(dsl).expect("dsl parses");
            let filter = CompiledFilter::compile(&query.search, &ft).expect("filter compiles");
            let anchor = trawl_core::context::EvalContext::capture();
            let filter_result = filter
                .matches_at(&event, &anchor)
                .expect("a never stop never cancels");
            let emitted = emitter::emit_with_pins(
                &query,
                &path,
                &ft,
                &emitter::InputColumns::unprobed(),
                anchor,
            )
            .expect("emit succeeds");
            let sql_result = sql_matches_strict(&conn, &emitted);
            assert_eq!(
                filter_result, sql_result,
                "timestamp pattern parity mismatch\ndsl: {dsl:?}\nvalue: {value:?}\nsql: {}",
                emitted.sql
            );
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Hit {
    Missing,
    Null,
    /// The wire value has no reading under the pin (or none in the ladder):
    /// the stored column has no canonical pattern text.
    Shelved,
    Match,
    Miss,
}

impl Hit {
    fn stated(self) -> (bool, bool) {
        match self {
            Self::Match => (true, false),
            Self::Missing | Self::Null | Self::Shelved | Self::Miss => (false, true),
        }
    }
}

/// One complement-matrix row: the wire value the matcher sees (`None` is
/// the absent key), the column batch reads, and where it stands.
type Row = (&'static str, Option<Value>, String, Hit);

/// One pin's slice of the complement matrix: patterns (the value half of
/// `status=P`) chosen so that every `Match` row matches each of them and
/// no `Miss` row matches any.
struct ComplementCase {
    pin: Option<CanonicalType>,
    patterns: &'static [&'static str],
    rows: Vec<Row>,
}

fn null_rows(ty: &str) -> [Row; 2] {
    [
        ("missing", None, format!("CAST(NULL AS {ty})"), Hit::Missing),
        (
            "json null",
            Some(Value::Null),
            format!("CAST(NULL AS {ty})"),
            Hit::Null,
        ),
    ]
}

fn row(label: &'static str, wire: Value, stored: &str, hit: Hit) -> Row {
    (label, Some(wire), stored.to_owned(), hit)
}

fn stored_timestamp(wire: &str) -> String {
    trawl_core::conform::guarded_cast(&format!("'{wire}'"), CanonicalType::Timestamp)
}

fn byte_glob_cases(pin: Option<CanonicalType>) -> Vec<ComplementCase> {
    let rows = |rows: Vec<Row>| -> Vec<Row> {
        let mut all = null_rows("VARCHAR").to_vec();
        all.extend(rows);
        all
    };
    let newline = "chr(10)";
    vec![
        ComplementCase {
            pin,
            patterns: &["?"],
            rows: rows(vec![
                row("match, one byte", Value::from("a"), "'a'", Hit::Match),
                row("match, digit", Value::from("4"), "'4'", Hit::Match),
                row("match, newline", Value::from("\n"), newline, Hit::Match),
                row("miss, empty", Value::from(""), "''", Hit::Miss),
                row("miss, two bytes", Value::from("é"), "'é'", Hit::Miss),
                row("miss, three bytes", Value::from("€"), "'€'", Hit::Miss),
                row("miss, four bytes", Value::from("😀"), "'😀'", Hit::Miss),
                row("miss, two chars", Value::from("ab"), "'ab'", Hit::Miss),
            ]),
        },
        ComplementCase {
            pin,
            patterns: &["??"],
            rows: rows(vec![
                row("match, two bytes", Value::from("é"), "'é'", Hit::Match),
                row("match, two chars", Value::from("ab"), "'ab'", Hit::Match),
                row("match, 4x", Value::from("4x"), "'4x'", Hit::Match),
                row("miss, empty", Value::from(""), "''", Hit::Miss),
                row("miss, one byte", Value::from("a"), "'a'", Hit::Miss),
                row("miss, three bytes", Value::from("€"), "'€'", Hit::Miss),
                row("miss, four bytes", Value::from("😀"), "'😀'", Hit::Miss),
            ]),
        },
        ComplementCase {
            pin,
            patterns: &["[^4]*"],
            rows: rows(vec![
                row("match, 4x", Value::from("4x"), "'4x'", Hit::Match),
                row("match, ^a", Value::from("^a"), "'^a'", Hit::Match),
                row("match, 4", Value::from("4"), "'4'", Hit::Match),
                row("miss, empty", Value::from(""), "''", Hit::Miss),
                row("miss, a4", Value::from("a4"), "'a4'", Hit::Miss),
                row("miss, two bytes", Value::from("é"), "'é'", Hit::Miss),
                row("miss, four bytes", Value::from("😀"), "'😀'", Hit::Miss),
            ]),
        },
        ComplementCase {
            pin,
            patterns: &["[!4]*"],
            rows: rows(vec![
                row("match, a4", Value::from("a4"), "'a4'", Hit::Match),
                row("match, ^a", Value::from("^a"), "'^a'", Hit::Match),
                row("match, newline", Value::from("\n"), newline, Hit::Match),
                row("match, two bytes", Value::from("é"), "'é'", Hit::Match),
                row("match, three bytes", Value::from("€"), "'€'", Hit::Match),
                row("match, four bytes", Value::from("😀"), "'😀'", Hit::Match),
                row("miss, empty", Value::from(""), "''", Hit::Miss),
                row("miss, 4x", Value::from("4x"), "'4x'", Hit::Miss),
                row("miss, 4", Value::from("4"), "'4'", Hit::Miss),
            ]),
        },
        ComplementCase {
            pin,
            patterns: &["a[z-a]*", "[*", r"?\"],
            rows: rows(vec![
                row("miss, a", Value::from("a"), "'a'", Hit::Miss),
                row("miss, az", Value::from("az"), "'az'", Hit::Miss),
                row("miss, empty", Value::from(""), "''", Hit::Miss),
                row("miss, [", Value::from("["), "'['", Hit::Miss),
                row("miss, two bytes", Value::from("é"), "'é'", Hit::Miss),
                row(r"miss, a\", Value::from(r"a\"), r"'a\'", Hit::Miss),
            ]),
        },
    ]
}

#[expect(trawl_probe_160, clippy::too_many_lines)] // one matrix, kept in one place to stay readable
fn complement_cases() -> Vec<ComplementCase> {
    use CanonicalType as CT;
    let multiline = "'web-1' || chr(10) || 'retry'";
    let text_rows = || -> Vec<Row> {
        let mut rows = null_rows("VARCHAR").to_vec();
        rows.extend([
            row("match", Value::from("web-1"), "'web-1'", Hit::Match),
            // `*` crosses the newline in DuckDB's GLOB, so the live glob
            // regex must too.
            row(
                "match, multiline",
                Value::from("web-1\nretry"),
                multiline,
                Hit::Match,
            ),
            row("miss", Value::from("db-01"), "'db-01'", Hit::Miss),
        ]);
        rows
    };
    let mut cases = Vec::new();
    for pin in [None, Some(CT::Varchar)] {
        cases.push(ComplementCase {
            pin,
            patterns: &[
                "web*",
                "/^web-1/",
                "db-02,web*",
                "db-02,zz*,/^web/",
                "zz*,w?b-1*",
            ],
            rows: text_rows(),
        });
        let mut rows = null_rows("VARCHAR").to_vec();
        rows.extend([
            row("match", Value::from("web-1"), "'web-1'", Hit::Match),
            row("miss", Value::from("db-01"), "'db-01'", Hit::Miss),
        ]);
        cases.push(ComplementCase {
            pin,
            patterns: &["web-1,zz*", "zz*,web-1", "web-1,/^zz/"],
            rows,
        });
        let mut rows = null_rows("VARCHAR").to_vec();
        rows.extend([
            row("match", Value::from("db-01"), "'db-01'", Hit::Match),
            row("match, empty", Value::from(""), "''", Hit::Match),
            row(
                "match, multiline",
                Value::from("web-1\nretry"),
                multiline,
                Hit::Match,
            ),
        ]);
        cases.push(ComplementCase {
            pin,
            patterns: &["*", "db-02,*"],
            rows,
        });
        cases.extend(byte_glob_cases(pin));
    }

    // A VARCHAR exact element binds through its two-armed numeric form.
    let mut rows = null_rows("VARCHAR").to_vec();
    rows.extend([
        row("match", Value::from("web-1"), "'web-1'", Hit::Match),
        row("miss", Value::from("200.0"), "'200.0'", Hit::Miss),
    ]);
    cases.push(ComplementCase {
        pin: Some(CT::Varchar),
        patterns: &["404,web*", "7,zz*,/^web/"],
        rows,
    });

    let mut rows = null_rows("BIGINT").to_vec();
    rows.extend([
        row(
            "shelved, a word",
            Value::from("accepted"),
            "CAST(NULL AS BIGINT)",
            Hit::Shelved,
        ),
        row(
            "shelved, a fraction",
            Value::from(1.5),
            "CAST(NULL AS BIGINT)",
            Hit::Shelved,
        ),
        row("match", Value::from(404), "CAST(404 AS BIGINT)", Hit::Match),
        row(
            "match, respelled",
            Value::from("0404"),
            "CAST(404 AS BIGINT)",
            Hit::Match,
        ),
        row("miss", Value::from(200), "CAST(200 AS BIGINT)", Hit::Miss),
    ]);
    cases.push(ComplementCase {
        pin: Some(CT::BigInt),
        patterns: &["4*", "/^40/", "7,4*", "7,9*,/^40/", "404,9*"],
        rows,
    });

    let mut rows = null_rows("DOUBLE").to_vec();
    rows.extend([
        row(
            "shelved",
            Value::from("accepted"),
            "CAST(NULL AS DOUBLE)",
            Hit::Shelved,
        ),
        row("match", Value::from(200), "CAST(200 AS DOUBLE)", Hit::Match),
        row(
            "match, from text",
            Value::from("200"),
            "CAST(200 AS DOUBLE)",
            Hit::Match,
        ),
        row("miss", Value::from(404), "CAST(404 AS DOUBLE)", Hit::Miss),
    ]);
    cases.push(ComplementCase {
        pin: Some(CT::Double),
        patterns: &[
            "200*",
            r"/^200\.0$/",
            "1.5,20*",
            r"1.5,9*,/^200\./",
            "200,9*",
        ],
        rows,
    });

    let mut rows = null_rows("BOOLEAN").to_vec();
    rows.extend([
        row(
            "shelved",
            Value::from("accepted"),
            "CAST(NULL AS BOOLEAN)",
            Hit::Shelved,
        ),
        row(
            "match",
            Value::from(true),
            "CAST(TRUE AS BOOLEAN)",
            Hit::Match,
        ),
        row(
            "miss",
            Value::from(false),
            "CAST(FALSE AS BOOLEAN)",
            Hit::Miss,
        ),
    ]);
    cases.push(ComplementCase {
        pin: Some(CT::Boolean),
        patterns: &["t*", "/^tr/", "zz*,t*", "zz*,/ue$/", "true,zz*"],
        rows,
    });

    let mut rows = null_rows("TIMESTAMP").to_vec();
    rows.extend([
        row(
            "shelved",
            Value::from("yesterday-ish"),
            &stored_timestamp("yesterday-ish"),
            Hit::Shelved,
        ),
        row(
            "match",
            Value::from("2026-01-15T09:00:00Z"),
            &stored_timestamp("2026-01-15T09:00:00Z"),
            Hit::Match,
        ),
        row(
            "match, zone applied",
            Value::from("2026-01-15T14:30:00+05:30"),
            &stored_timestamp("2026-01-15T14:30:00+05:30"),
            Hit::Match,
        ),
        row(
            "miss",
            Value::from("2026-02-01T00:00:00Z"),
            &stored_timestamp("2026-02-01T00:00:00Z"),
            Hit::Miss,
        ),
    ]);
    cases.push(ComplementCase {
        pin: Some(CT::Timestamp),
        patterns: &[
            "2026-01-15*",
            "/T09:00:00/",
            r#""2026-03-01T00:00:00Z",2026-01-15T09*"#,
            r#""2026-03-01T00:00:00Z",zz*,/^2026-01-15T09/"#,
        ],
        rows,
    });

    let mut rows = null_rows("BIGINT").to_vec();
    rows.extend([
        row(
            "shelved",
            Value::from(99),
            "CAST(NULL AS BIGINT)",
            Hit::Shelved,
        ),
        // Off the conform invariant: an out-of-ladder number stored as is.
        // The ladder text's `CASE` has no `ELSE`, which `NOT COALESCE`
        // absorbs where `OR status IS NULL` would not.
        row(
            "out of ladder, stored as is",
            Value::from(99),
            "CAST(99 AS BIGINT)",
            Hit::Shelved,
        ),
        row("match", Value::from(13), "CAST(13 AS BIGINT)", Hit::Match),
        row("miss", Value::from(17), "CAST(17 AS BIGINT)", Hit::Miss),
    ]);
    cases.push(ComplementCase {
        pin: Some(CT::Severity),
        patterns: &[
            "warn*",
            "/^warn/",
            "fatal,warn*",
            "info,fatal*,/^warn$/",
            "warn,zz*",
        ],
        rows,
    });

    cases
}

#[test]
fn a_pattern_and_its_negation_partition_every_event() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(trawl_core::conform::SESSION_TIME_ZONE_SQL)
        .unwrap();
    for case in complement_cases() {
        let ft = case
            .pin
            .map_or_else(FieldTypes::new, |pin| pinned(&[("status", pin)]));
        for (label, wire, stored, hit) in &case.rows {
            let event = wire.as_ref().map_or_else(absent_status_event, status_event);
            for pattern in case.patterns {
                let eq_dsl = format!("status={pattern}");
                let ne_dsl = format!("status!={pattern}");
                let eq = lanes_over_column(&conn, &eq_dsl, &event, &ft, stored);
                let ne = lanes_over_column(&conn, &ne_dsl, &event, &ft, stored);
                let context = format!(
                    "pin {:?}, {label} ({wire:?} stored as {stored})\n{eq_dsl}: {}\n{ne_dsl}: {}",
                    case.pin, eq.emitted.sql, ne.emitted.sql
                );
                assert_eq!((eq.sql, ne.sql), hit.stated(), "stated answer\n{context}");
                assert_eq!(
                    (eq.live, ne.live),
                    (eq.sql, ne.sql),
                    "lane parity\n{context}"
                );
                assert!(eq.live ^ ne.live, "partition\n{context}");
            }
        }
    }
}

#[test]
fn pinned_hot_cold_union_parity() {
    let conn = Connection::open_in_memory().unwrap();
    let ft = pinned(&[("status", CanonicalType::Varchar)]);

    let envelope = |status: &str| {
        let mut m = Map::new();
        m.insert("_time".into(), Value::String("2026-01-01T12:00:00Z".into()));
        m.insert(
            "_ingested".into(),
            Value::String("2026-01-01T12:00:01Z".into()),
        );
        m.insert("status".into(), Value::String(status.into()));
        m.insert("message".into(), Value::String("hello".into()));
        m
    };

    let cases = [
        ("status=200", "200", "404"),
        ("status=200", "404", "200"),
        ("status=200", "404", "500"),
        ("status>=400", "500", "accepted"),
        ("status>=400", "accepted", "200"),
        ("status!=200", "200", "200"),
        ("status=200,301", "301", "accepted"),
    ];
    for (dsl, cold_status, hot_status) in cases {
        let cold = envelope(cold_status);
        let hot = envelope(hot_status);

        let mut cold_tmp = tempfile::Builder::new()
            .suffix(".ndjson")
            .tempfile()
            .unwrap();
        writeln!(cold_tmp, "{}", Value::Object(cold.clone())).unwrap();
        cold_tmp.flush().unwrap();
        let mut hot_tmp = tempfile::Builder::new()
            .suffix(".ndjson")
            .tempfile()
            .unwrap();
        writeln!(hot_tmp, "{}", Value::Object(hot.clone())).unwrap();
        hot_tmp.flush().unwrap();

        let query = parser::parse(dsl).expect("dsl parses");
        // hot_pins = pins ∩ hot keys; `status` is observed in the hot
        // snapshot, so both sets carry it here.
        let anchor = trawl_core::context::EvalContext::capture();
        let emitted = emitter::emit_with_hot_source(
            &query,
            cold_tmp.path().to_str().unwrap(),
            hot_tmp.path().to_str().unwrap(),
            &ft,
            &ft,
            &emitter::InputColumns::unprobed(),
            anchor,
        )
        .expect("emit succeeds");
        let sql_result = sql_matches_strict(&conn, &emitted);

        let filter = CompiledFilter::compile(&query.search, &ft).expect("filter compiles");
        let filter_result = filter
            .matches_at(&cold, &anchor)
            .expect("a never stop never cancels")
            || filter
                .matches_at(&hot, &anchor)
                .expect("a never stop never cancels");

        assert_eq!(
            filter_result, sql_result,
            "hot+cold pinned parity mismatch\ndsl: {dsl:?}\ncold: {cold_status} hot: {hot_status}\nsql: {}",
            emitted.sql
        );
    }
}

/// The returned temp file must outlive the SQL run: it is the source.
fn emit_hot_only_over(
    query: &trawl_core::ast::Query,
    event: &Map<String, Value>,
    ft: &FieldTypes,
    siblings: &[Map<String, Value>],
    anchor: trawl_core::context::EvalContext,
) -> (tempfile::NamedTempFile, EmittedQuery) {
    let mut tmp = tempfile::Builder::new()
        .suffix(".ndjson")
        .tempfile()
        .unwrap();
    writeln!(tmp, "{}", Value::Object(event.clone())).unwrap();
    for sibling in siblings {
        writeln!(tmp, "{}", Value::Object(sibling.clone())).unwrap();
    }
    tmp.flush().unwrap();

    // hot_pins = pins ∩ the snapshot's keys: the REPLACE list must never
    // name a column the snapshot does not carry — and the key set is the
    // snapshot's, not one row's, exactly as `HotBuffer::snapshot` computes
    // it. A row that skipped a field still reads the conformed column its
    // neighbours put there.
    let mut hot_pins = FieldTypes::new();
    for (field, ty) in ft.iter() {
        if event.contains_key(field) || siblings.iter().any(|s| s.contains_key(field)) {
            hot_pins.insert(field, ty);
        }
    }
    let emitted = emitter::emit_hot_only(
        query,
        tmp.path().to_str().unwrap(),
        &hot_pins,
        ft,
        &emitter::InputColumns::unprobed(),
        anchor,
    )
    .expect("emit succeeds");
    (tmp, emitted)
}

fn assert_hot_only_parity(
    conn: &Connection,
    dsl: &str,
    event: &Map<String, Value>,
    ft: &FieldTypes,
) {
    assert_hot_only_parity_beside(conn, dsl, event, ft, &[]);
}

/// `read_json` types each column from the whole file, so a sibling decides
/// how the event under test is spelled once it is read back (a fractional
/// `status` widens the column to DOUBLE and stores `200` as `"200.0"`).
fn assert_hot_only_parity_beside(
    conn: &Connection,
    dsl: &str,
    event: &Map<String, Value>,
    ft: &FieldTypes,
    siblings: &[Map<String, Value>],
) {
    let query = parser::parse(dsl).expect("dsl parses");
    let filter = CompiledFilter::compile(&query.search, ft).expect("filter compiles");
    let anchor = trawl_core::context::EvalContext::capture();
    let filter_result = filter
        .matches_at(event, &anchor)
        .expect("a never stop never cancels");

    let (_snapshot, emitted) = emit_hot_only_over(&query, event, ft, siblings, anchor);
    let sql_result = sql_matches_strict_row(conn, &emitted, "message = 'hello'");

    assert_eq!(
        filter_result, sql_result,
        "hot-only pinned parity mismatch\ndsl: {dsl:?}\nevent: {event:?}\nsiblings: {siblings:?}\nsql: {}\nparams: {:?}",
        emitted.sql, emitted.params
    );
}

const VARCHAR_EQ_DSLS: [&str; 10] = [
    "status=200",
    "status!=200",
    "status=200.0",
    "status!=200.0",
    "status=200,301",
    "status=200,accepted",
    "status=accepted",
    "NOT status=200",
    "NOT status!=200",
    "NOT status=200,301",
];

#[test]
fn pinned_varchar_eq_survives_read_json_widening() {
    let conn = Connection::open_in_memory().unwrap();
    let ft = pinned(&[("status", CanonicalType::Varchar)]);
    let mut sibling = status_event(&Value::from(200.5));
    sibling.insert("message".into(), Value::from("sibling"));
    for wire in [
        Value::from(200),
        Value::from(200.0),
        Value::from(200.5),
        Value::from(404),
        Value::from("200"),
        Value::from("accepted"),
        Value::Null,
    ] {
        let mut event = status_event(&wire);
        // The REPLACE list always names both envelope timestamps.
        event.insert("_time".into(), Value::from("2026-01-01T12:00:00Z"));
        event.insert("_ingested".into(), Value::from("2026-01-01T12:00:01Z"));
        let mut sibling = sibling.clone();
        sibling.insert("_time".into(), Value::from("2026-01-01T12:00:00Z"));
        sibling.insert("_ingested".into(), Value::from("2026-01-01T12:00:01Z"));
        for dsl in VARCHAR_EQ_DSLS {
            assert_hot_only_parity_beside(&conn, dsl, &event, &ft, &[sibling.clone()]);
        }
    }
}

#[test]
fn pinned_varchar_eq_over_conformed_number_spellings() {
    let conn = Connection::open_in_memory().unwrap();
    let ft = pinned(&[("status", CanonicalType::Varchar)]);
    let cases = [
        // DOUBLE inference: a wire integer that shared a batch with a
        // fraction.
        (Value::from(200), "'200.0'"),
        (Value::from(200.0), "'200.0'"),
        (Value::from(200), "'200'"),
        // Exponent renderings DuckDB produces for extreme magnitudes.
        (Value::from(1e20), "'1e+20'"),
        (Value::from(1e-7), "'1e-07'"),
        (Value::from("200"), "'200'"),
        (Value::from("accepted"), "'accepted'"),
    ];
    for (wire, stored) in cases {
        let event = status_event(&wire);
        for dsl in VARCHAR_EQ_DSLS {
            assert_pinned_parity_over_column(&conn, dsl, &event, &ft, stored);
        }
    }
}

/// Ids a `DOUBLE` comparison space cannot tell apart (ADR-0011 ruling #6).
///
/// Consecutive above 2^53, where the gap between representable doubles is
/// 2 (and 256 up at 2^60): every pair here collapses onto one double.
const COLLIDING_IDS: [&str; 5] = [
    "1737000000123456788",
    "1737000000123456789",
    "1737000000123456790",
    "9007199254740992",
    "9007199254740993",
];

#[test]
fn pinned_varchar_numeric_comparison_is_exact_above_2_pow_53() {
    let conn = Connection::open_in_memory().unwrap();
    let ft = pinned(&[("status", CanonicalType::Varchar)]);
    for stored in COLLIDING_IDS {
        let value: i128 = stored.parse().unwrap();
        let event = status_event(&Value::String(stored.into()));
        for probe in COLLIDING_IDS {
            let literal: i128 = probe.parse().unwrap();
            for (dsl, expected) in [
                (format!("status={probe}"), value == literal),
                (format!("status!={probe}"), value != literal),
                (format!("status>{probe}"), value > literal),
                (format!("status>={probe}"), value >= literal),
                (format!("status<{probe}"), value < literal),
                (format!("status<={probe}"), value <= literal),
            ] {
                assert_eq!(
                    assert_pinned_parity(&conn, &dsl, &event, &ft),
                    expected,
                    "both engines agreed on the wrong answer: stored {stored}, {dsl}"
                );
            }
        }
    }

    for stored in COLLIDING_IDS {
        let value: i128 = stored.parse().unwrap();
        let event = status_event(&Value::from(i64::try_from(value).unwrap()));
        for probe in COLLIDING_IDS {
            let expected = value == probe.parse::<i128>().unwrap();
            assert_eq!(
                assert_pinned_parity_over_column(
                    &conn,
                    &format!("status={probe}"),
                    &event,
                    &ft,
                    &format!("'{stored}'"),
                ),
                expected,
                "wire integer {stored} vs literal {probe}"
            );
        }
    }
}

#[test]
#[expect(trawl_probe_161, clippy::too_many_lines)] // one matrix, kept in one place to stay readable
fn pinned_typed_comparison_parity() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(trawl_core::conform::SESSION_TIME_ZONE_SQL)
        .unwrap();
    let cases: [(CanonicalType, &[&str], &[Value]); 4] = [
        (
            CanonicalType::BigInt,
            &[
                "status>1",
                "status>=1",
                "status<9",
                "status<=9",
                "status=2",
                "status!=2",
                "status=404",
                "status!=404",
                "status>1.5",
                "status=2,404",
                "NOT status>1",
                "NOT status!=2",
            ],
            &[
                // Values the round-trip guard nulls out: the cast would
                // round them, or read them as something it cannot write
                // back.
                Value::from(1.5),
                Value::from("1.5"),
                Value::from(2.5),
                Value::from("accepted"),
                Value::from(true),
                Value::Null,
                // …and values that do conform, spelled unlike the wire.
                Value::from("0404"),
                Value::from(" 200"),
                Value::from("2"),
                Value::from(404),
                Value::from(2),
                // Integral above 2^53, where an `f64` cast rung would read
                // nothing.
                Value::from("9007199254740993.0"),
            ],
        ),
        (
            CanonicalType::Boolean,
            &[
                "status=true",
                "status!=true",
                "status=false",
                "status=1",
                "status=yes",
                "status>0",
                "NOT status=true",
            ],
            &[
                // The cast's vocabulary is wide and the guard is narrow,
                // so only the two rendered spellings conform.
                Value::from("TRUE"),
                Value::from("1"),
                Value::from("no"),
                Value::from("accepted"),
                Value::from(1),
                Value::from(200),
                Value::Null,
                Value::from(true),
                Value::from(false),
                Value::from("true"),
                Value::from("false"),
            ],
        ),
        (
            CanonicalType::Double,
            &[
                "status>1",
                "status>=200",
                "status=1.5",
                "status!=1.5",
                "status<0",
                "NOT status>1",
            ],
            &[
                Value::from(1.5),
                Value::from("1.5"),
                Value::from(" 200"),
                Value::from("200"),
                Value::from("accepted"),
                Value::from(true),
                Value::from(404),
                Value::Null,
            ],
        ),
        (
            CanonicalType::Timestamp,
            &[
                r#"status>"2026-01-15T00:00:00Z""#,
                r#"status<"2026-01-16T00:00:00Z""#,
                r#"status="2026-01-15T09:00:00Z""#,
                r#"status!="2026-01-15T09:00:00Z""#,
                r#"status>="2026-01-15 09:00:00""#,
                r#"NOT status>"2026-01-15T00:00:00Z""#,
            ],
            &[
                Value::from("2026-01-15T09:00:00Z"),
                Value::from("2026-01-15T09:00:00+05:30"),
                Value::from("2026-01-15 09:00:00"),
                Value::from("2026-01-15"),
                Value::from("infinity"),
                Value::from("-infinity"),
                Value::from("accepted"),
                Value::from(1_735_689_600),
                Value::Null,
            ],
        ),
    ];
    // A string sibling fixes the snapshot's inference at VARCHAR/JSON, so
    // the conform reads the text the wire carried rather than whatever
    // `read_json` would parse a lone value into: the conform is
    // text-first, but the reader in front of it is not.
    let mut sibling = status_event(&Value::from("sentinel"));
    sibling.insert("message".into(), Value::from("sibling"));
    sibling.insert("_time".into(), Value::from("2026-01-01T12:00:00Z"));
    sibling.insert("_ingested".into(), Value::from("2026-01-01T12:00:01Z"));

    for (pin, dsls, values) in cases {
        let ft = pinned(&[("status", pin)]);
        for wire in values {
            let mut event = status_event(wire);
            // The REPLACE list always names both envelope timestamps.
            event.insert("_time".into(), Value::from("2026-01-01T12:00:00Z"));
            event.insert("_ingested".into(), Value::from("2026-01-01T12:00:01Z"));
            for dsl in dsls {
                assert_hot_only_parity_beside(&conn, dsl, &event, &ft, &[sibling.clone()]);
            }
        }
    }
}

#[test]
fn pinned_hot_only_pattern_parity() {
    let conn = Connection::open_in_memory().unwrap();
    let patterns = [
        "status=4*",
        "status=0*",
        "status=a*",
        "status=t*",
        "status=T*",
        "status=1*",
        "status=/acc.*/",
        "status=/^404$/",
        "status=/^true$/",
        r"status=/^1\.5$/",
        "status=/^2$/",
        "NOT status=4*",
        "NOT status=a*",
        "NOT status=/^true$/",
    ];
    let cases = [
        // BIGINT: a non-numeric text conforms to NULL, a leading-zero text
        // conforms to a differently-spelled integer, and the control (a
        // wire integer) must keep matching.
        (CanonicalType::BigInt, Value::from("accepted")),
        (CanonicalType::BigInt, Value::from("0404")),
        (CanonicalType::BigInt, Value::from(404)),
        (CanonicalType::BigInt, Value::from("1.5")),
        (CanonicalType::BigInt, Value::from(2.5)),
        (CanonicalType::BigInt, Value::from(true)),
        (CanonicalType::BigInt, Value::Null),
        // BOOLEAN: the vocabulary is case-insensitive, the rendering is not.
        (CanonicalType::Boolean, Value::from("TRUE")),
        (CanonicalType::Boolean, Value::from(true)),
        (CanonicalType::Boolean, Value::from(false)),
        (CanonicalType::Boolean, Value::from("no")),
        (CanonicalType::Boolean, Value::from("1")),
        (CanonicalType::Boolean, Value::from("accepted")),
        (CanonicalType::Boolean, Value::Null),
        // DOUBLE, already typed-text: a trailing zero in the wire text is
        // not in DuckDB's rendering.
        (CanonicalType::Double, Value::from("1.50")),
        (CanonicalType::Double, Value::from(404)),
        // VARCHAR keeps the wire text on both sides.
        (CanonicalType::Varchar, Value::from("0404")),
        (CanonicalType::Varchar, Value::from("accepted")),
    ];
    for (pin, wire) in cases {
        let ft = pinned(&[("status", pin)]);
        let mut event = status_event(&wire);
        // The REPLACE list always names both envelope timestamps.
        event.insert("_time".into(), Value::from("2026-01-01T12:00:00Z"));
        event.insert("_ingested".into(), Value::from("2026-01-01T12:00:01Z"));
        for dsl in patterns {
            assert_hot_only_parity(&conn, dsl, &event, &ft);
        }
    }
}

fn where_condition(
    dsl: &str,
) -> (
    trawl_core::ast::Query,
    trawl_core::ast::Spanned<trawl_core::ast::Expr>,
) {
    let query = parser::parse(dsl).expect("dsl parses");
    let condition = query
        .pipeline
        .iter()
        .find_map(|s| match &s.node {
            PipeStage::Where(w) => Some(w.condition.clone()),
            _ => None,
        })
        .expect("dsl has a where stage");
    (query, condition)
}

fn live_eval(
    condition: &trawl_core::ast::Spanned<trawl_core::ast::Expr>,
    event: &trawl_core::row::Row,
    pins: &trawl_core::pin_scope::PinScope,
    ctx: &trawl_core::context::EvalContext,
) -> trawl_core::eval::EvalValue {
    let patterns = trawl_core::eval::PatternTable::prepare(
        [condition],
        &mut trawl_core::pattern::Preparer::new(),
    )
    .expect("the condition's patterns prepare");
    trawl_core::eval::eval_expr_with_pins(condition, event, pins, &patterns, ctx)
        .expect("every pattern is prepared")
}

fn eval_truth(v: &trawl_core::eval::EvalValue) -> Option<bool> {
    match v {
        trawl_core::eval::EvalValue::Bool(b) => Some(*b),
        trawl_core::eval::EvalValue::Null => None,
        other => panic!("a comparison must answer Bool/Null, got {other:?}"),
    }
}

/// Same source strategy as [`assert_pinned_parity`]: ndjson when the wire
/// shape already infers the pin's physical type, a typed-NULL parquet for
/// the null/absent case. A wire shape that does not infer its pin belongs
/// on the hot-only lane ([`assert_where_parity_hot_only`]).
fn assert_where_parity(
    conn: &Connection,
    dsl: &str,
    event: &Map<String, Value>,
    ft: &FieldTypes,
) -> Option<bool> {
    let (query, condition) = where_condition(dsl);
    let scope = trawl_core::pin_scope::PinScope::root(ft);
    let eval_result = eval_truth(&live_eval(
        &condition,
        &trawl_core::row::from_json(event),
        &scope,
        &trawl_core::context::EvalContext::capture(),
    ));

    let _guard: Box<dyn std::any::Any>;
    let source = if matches!(event.get("status"), None | Some(&Value::Null)) {
        let tmp = tempfile::Builder::new()
            .suffix(".parquet")
            .tempfile()
            .unwrap();
        let path = tmp.path().to_str().unwrap().to_owned();
        let ty = match ft.get("status") {
            Some(t) => t.as_duckdb(),
            None => "VARCHAR",
        };
        conn.execute_batch(&format!(
            "COPY (SELECT CAST(NULL AS {ty}) AS status, 'hello' AS message) \
             TO '{path}' (FORMAT PARQUET)"
        ))
        .expect("write typed-null parquet");
        _guard = Box::new(tmp);
        path
    } else {
        let mut tmp = tempfile::Builder::new()
            .suffix(".ndjson")
            .tempfile()
            .unwrap();
        writeln!(tmp, "{}", Value::Object(event.clone())).unwrap();
        tmp.flush().unwrap();
        let path = tmp.path().to_str().unwrap().to_owned();
        _guard = Box::new(tmp);
        path
    };
    let emitted = emitter::emit_with_pins(
        &query,
        &source,
        ft,
        &emitter::InputColumns::unprobed(),
        trawl_core::context::EvalContext::capture(),
    )
    .expect("emit succeeds");
    let sql_result = sql_matches_strict(conn, &emitted);

    assert_eq!(
        eval_result == Some(true),
        sql_result,
        "pinned where parity mismatch\ndsl: {dsl:?}\nevent: {event:?}\neval: {eval_result:?}\nsql: {}\nparams: {:?}",
        emitted.sql,
        emitted.params
    );
    eval_result
}

fn assert_where_parity_over_column(
    conn: &Connection,
    dsl: &str,
    event: &Map<String, Value>,
    ft: &FieldTypes,
    stored_sql: &str,
) -> Option<bool> {
    let (query, condition) = where_condition(dsl);
    let scope = trawl_core::pin_scope::PinScope::root(ft);
    let eval_result = eval_truth(&live_eval(
        &condition,
        &trawl_core::row::from_json(event),
        &scope,
        &trawl_core::context::EvalContext::capture(),
    ));

    let tmp = tempfile::Builder::new()
        .suffix(".parquet")
        .tempfile()
        .unwrap();
    let source = tmp.path().to_str().unwrap().to_owned();
    conn.execute_batch(&format!(
        "COPY (SELECT {stored_sql} AS status, 'hello' AS message) \
         TO '{source}' (FORMAT PARQUET)"
    ))
    .expect("write typed parquet");

    let emitted = emitter::emit_with_pins(
        &query,
        &source,
        ft,
        &emitter::InputColumns::unprobed(),
        trawl_core::context::EvalContext::capture(),
    )
    .expect("emit succeeds");
    let sql_result = sql_matches_strict(conn, &emitted);

    assert_eq!(
        eval_result == Some(true),
        sql_result,
        "pinned where parity mismatch\ndsl: {dsl:?}\nevent: {event:?}\nstored: {stored_sql}\nsql: {}\nparams: {:?}",
        emitted.sql,
        emitted.params
    );
    eval_result
}

fn assert_pinned_let_parity(
    conn: &Connection,
    expr_dsl: &str,
    event: &Map<String, Value>,
    ft: &FieldTypes,
    expected: Option<bool>,
) {
    let dsl = format!("* | let x = {expr_dsl}");
    let query = parser::parse(&dsl).expect("dsl parses");
    let assignment = query
        .pipeline
        .iter()
        .find_map(|s| match &s.node {
            PipeStage::Let(l) => Some(l.assignments[0].1.clone()),
            _ => None,
        })
        .expect("dsl has a let stage");
    let scope = trawl_core::pin_scope::PinScope::root(ft);
    let eval_result = eval_truth(&live_eval(
        &assignment,
        &trawl_core::row::from_json(event),
        &scope,
        &trawl_core::context::EvalContext::capture(),
    ));
    assert_eq!(
        eval_result, expected,
        "pinned let eval answer\nexpr: {expr_dsl:?}\nevent: {event:?}"
    );

    let mut tmp = tempfile::Builder::new()
        .suffix(".ndjson")
        .tempfile()
        .unwrap();
    writeln!(tmp, "{}", Value::Object(event.clone())).unwrap();
    tmp.flush().unwrap();
    let source = tmp.path().to_str().unwrap().to_owned();
    let emitted = emitter::emit_with_pins(
        &query,
        &source,
        ft,
        &emitter::InputColumns::unprobed(),
        trawl_core::context::EvalContext::capture(),
    )
    .expect("emit succeeds");

    let sql_result = let_value(conn, &emitted, "TRUE");
    assert_eq!(
        sql_result, expected,
        "pinned let batch answer\nexpr: {expr_dsl:?}\nevent: {event:?}\nsql: {}",
        emitted.sql
    );
}

/// The value the `| let x = …` column holds in batch for the row named by
/// `row_filter` — TRUE / FALSE / NULL, so UNKNOWN is directly observable
/// (a row filter would collapse it into "no row").
fn let_value(conn: &Connection, emitted: &EmittedQuery, row_filter: &str) -> Option<bool> {
    let select_sql = format!(
        "SELECT \"x\" FROM ({}) AS _sub WHERE {row_filter}",
        emitted.sql
    );
    let params = bind_params(&emitted.params);
    let param_refs: Vec<&dyn duckdb::ToSql> = params.iter().map(AsRef::as_ref).collect();
    conn.query_row(&select_sql, param_refs.as_slice(), |row| row.get(0))
        .unwrap_or_else(|e| {
            panic!(
                "pinned let must not error: {e}\nsql: {select_sql}\nparams: {:?}",
                emitted.params
            )
        })
}

#[test]
fn pinned_where_varchar_matrix_parity() {
    let conn = Connection::open_in_memory().unwrap();
    let ft = pinned(&[("status", CanonicalType::Varchar)]);
    let values = [
        Value::String("200".into()),
        Value::String("404".into()),
        Value::String("accepted".into()),
        Value::String("1.5".into()),
        Value::String("0404".into()),
        Value::String("200_000".into()),
        Value::String("nan".into()),
        Value::String("1e40".into()),
        Value::String("9007199254740993".into()),
        Value::String("0x10".into()),
        Value::Null,
    ];
    let dsls = [
        "* | where status == 200",
        "* | where status != 200",
        "* | where status > 400",
        "* | where status >= 400",
        "* | where status < 400",
        "* | where status <= 400",
        "* | where 400 < status",
        "* | where status == \"accepted\"",
        "* | where status != \"accepted\"",
        "* | where status in (200, 301)",
        "* | where status in (200, \"accepted\")",
        "* | where status > \"nan\"",
        "* | where status >= \"1e40\"",
        "* | where status == 9007199254740993",
        "* | where status > 9007199254740992",
        "* | where not (status > 400)",
        "* | where not (status == 200)",
        "* | where not (status in (200, 301))",
        "* | where status matches \"^2\"",
        "* | where status like \"2%\"",
        "* | where not (status matches \"^2\")",
    ];
    let events = values
        .iter()
        .map(status_event)
        .chain(std::iter::once(absent_status_event()));
    for event in events {
        for dsl in dsls {
            assert_where_parity(&conn, dsl, &event, &ft);
        }
    }
}

#[test]
fn pinned_where_expected_answers() {
    let conn = Connection::open_in_memory().unwrap();
    let ft = pinned(&[("status", CanonicalType::Varchar)]);

    let accepted = status_event(&Value::from("accepted"));
    assert_eq!(
        assert_where_parity(&conn, "* | where status > 400", &accepted, &ft),
        None
    );
    assert_eq!(
        assert_where_parity(&conn, "* | where not (status > 400)", &accepted, &ft),
        None
    );

    let s404 = status_event(&Value::from("404"));
    assert_eq!(
        assert_where_parity(&conn, "* | where status > 400", &s404, &ft),
        Some(true)
    );
    assert_eq!(
        assert_where_parity(&conn, "* | where not (status > 400)", &s404, &ft),
        Some(false)
    );

    assert_eq!(
        assert_where_parity(
            &conn,
            "* | where status != 200",
            &absent_status_event(),
            &ft
        ),
        None
    );
    assert_eq!(
        assert_where_parity(
            &conn,
            "* | where status != 200",
            &status_event(&Value::Null),
            &ft
        ),
        None
    );

    // The stored text of a wire 200 that shared a batch with a fraction is
    // "200.0" — the numeric arm still answers `== 200` TRUE.
    assert_eq!(
        assert_where_parity_over_column(
            &conn,
            "* | where status == 200",
            &status_event(&Value::from(200)),
            &ft,
            "'200.0'"
        ),
        Some(true)
    );

    assert_eq!(
        assert_where_parity(
            &conn,
            "* | where status > 9007199254740992",
            &status_event(&Value::from("9007199254740993")),
            &ft
        ),
        Some(true)
    );
    assert_eq!(
        assert_where_parity(
            &conn,
            "* | where status == 9007199254740993",
            &status_event(&Value::from("9007199254740992")),
            &ft
        ),
        Some(false)
    );

    for dsl in ["* | where status > \"nan\"", "* | where status >= \"1e40\""] {
        assert_eq!(
            assert_where_parity(&conn, dsl, &status_event(&Value::from("200")), &ft),
            None,
            "{dsl}"
        );
    }
}

#[test]
fn pinned_where_timestamp_offset_instant() {
    let conn = Connection::open_in_memory().unwrap();
    let ft = pinned(&[("status", CanonicalType::Timestamp)]);
    let event = status_event(&Value::from("2026-01-15T09:00:00+05:30"));
    let stored = "TIMESTAMP '2026-01-15 03:30:00'";

    assert_eq!(
        assert_where_parity_over_column(
            &conn,
            "* | where status == \"2026-01-15T03:30:00\"",
            &event,
            &ft,
            stored
        ),
        Some(true)
    );
    assert_eq!(
        assert_where_parity_over_column(
            &conn,
            "* | where status == \"2026-01-15T09:00:00\"",
            &event,
            &ft,
            stored
        ),
        Some(false)
    );
    assert_eq!(
        assert_where_parity_over_column(
            &conn,
            "* | where status like \"2026-01-15T03:30%\"",
            &event,
            &ft,
            stored
        ),
        Some(true)
    );
    assert_eq!(
        assert_where_parity_over_column(
            &conn,
            "* | where status matches \"T09:\"",
            &event,
            &ft,
            stored
        ),
        Some(false)
    );
}

#[test]
fn pinned_let_matrix_with_expected_values() {
    let conn = Connection::open_in_memory().unwrap();
    let ft = pinned(&[("status", CanonicalType::Varchar)]);
    let cases: &[(&str, &str, Option<bool>)] = &[
        ("status >= 400", r#"{"status": "404"}"#, Some(true)),
        ("status >= 400", r#"{"status": "200"}"#, Some(false)),
        ("status >= 400", r#"{"status": "accepted"}"#, None),
        ("status == 200", r#"{"status": "200"}"#, Some(true)),
        ("status == 200", r#"{"status": "accepted"}"#, Some(false)),
        ("status != 200", r#"{"status": "accepted"}"#, Some(true)),
        ("status in (200, 301)", r#"{"status": "301"}"#, Some(true)),
        (
            "status in (200, 301)",
            r#"{"status": "accepted"}"#,
            Some(false),
        ),
        ("status > \"nan\"", r#"{"status": "200"}"#, None),
    ];
    for (expr, event_json, expected) in cases {
        let event: Map<String, Value> = serde_json::from_str(event_json).unwrap();
        assert_pinned_let_parity(&conn, expr, &event, &ft, *expected);
    }
}

/// The cold lane needs the stored column to already be the pin's physical
/// type, which a wire value only infers when it happens to look like its
/// pin (a JSON string under a VARCHAR pin); here the `REPLACE` conformance
/// derives it.
fn assert_where_parity_hot_only(
    conn: &Connection,
    dsl: &str,
    event: &Map<String, Value>,
    ft: &FieldTypes,
    siblings: &[Map<String, Value>],
) -> Option<bool> {
    let (query, condition) = where_condition(dsl);
    let scope = trawl_core::pin_scope::PinScope::root(ft);
    let anchor = trawl_core::context::EvalContext::capture();
    let eval_result = eval_truth(&live_eval(
        &condition,
        &trawl_core::row::from_json(event),
        &scope,
        &anchor,
    ));

    let (_snapshot, emitted) = emit_hot_only_over(&query, event, ft, siblings, anchor);
    let sql_result = sql_matches_strict_row(conn, &emitted, "message = 'hello'");

    assert_eq!(
        eval_result == Some(true),
        sql_result,
        "hot-only where parity mismatch\ndsl: {dsl:?}\nevent: {event:?}\nsiblings: {siblings:?}\neval: {eval_result:?}\nsql: {}\nparams: {:?}",
        emitted.sql,
        emitted.params
    );
    eval_result
}

fn assert_let_parity_hot_only(
    conn: &Connection,
    expr_dsl: &str,
    event: &Map<String, Value>,
    ft: &FieldTypes,
    siblings: &[Map<String, Value>],
) -> Option<bool> {
    let dsl = format!("* | let x = {expr_dsl}");
    let query = parser::parse(&dsl).expect("dsl parses");
    let assignment = query
        .pipeline
        .iter()
        .find_map(|s| match &s.node {
            PipeStage::Let(l) => Some(l.assignments[0].1.clone()),
            _ => None,
        })
        .expect("dsl has a let stage");
    let scope = trawl_core::pin_scope::PinScope::root(ft);
    let anchor = trawl_core::context::EvalContext::capture();
    let eval_result = eval_truth(&live_eval(
        &assignment,
        &trawl_core::row::from_json(event),
        &scope,
        &anchor,
    ));

    let (_snapshot, emitted) = emit_hot_only_over(&query, event, ft, siblings, anchor);
    let sql_result = let_value(conn, &emitted, "message = 'hello'");

    assert_eq!(
        eval_result, sql_result,
        "hot-only let parity mismatch\nexpr: {expr_dsl:?}\nevent: {event:?}\nsiblings: {siblings:?}\nsql: {}\nparams: {:?}",
        emitted.sql, emitted.params
    );
    eval_result
}

const GENERATIVE_PINS: [CanonicalType; CanonicalType::ALL.len()] = CanonicalType::ALL;

fn wire_pool(pin: CanonicalType) -> Vec<Value> {
    match pin {
        CanonicalType::BigInt => vec![
            Value::from(404),
            Value::from("0404"),
            Value::from(" 200"),
            Value::from("1.5"),
            Value::from(2.5),
            Value::from("accepted"),
            Value::from(true),
            Value::from("9007199254740993"),
            Value::Null,
        ],
        CanonicalType::Boolean => vec![
            Value::from(true),
            Value::from(false),
            Value::from("true"),
            Value::from("TRUE"),
            Value::from("1"),
            Value::from("no"),
            Value::from("accepted"),
            Value::from(1),
            Value::Null,
        ],
        CanonicalType::Double => vec![
            Value::from(1.5),
            Value::from("1.50"),
            Value::from("200"),
            Value::from(404),
            Value::from("accepted"),
            Value::from(true),
            // Both NaN spellings survive the pin's round-trip guard, so
            // both are values the corpus really holds — and they compare
            // in DuckDB's total order, not Rust's IEEE one.
            Value::from("nan"),
            Value::from("-nan"),
            Value::Null,
        ],
        CanonicalType::Timestamp => vec![
            Value::from("2026-01-15T09:00:00Z"),
            Value::from("2026-01-15T09:00:00+05:30"),
            Value::from("2026-01-15 09:00:00"),
            Value::from("2026-01-15"),
            Value::from("infinity"),
            Value::from("accepted"),
            Value::Null,
        ],
        CanonicalType::Varchar => vec![
            Value::from("200"),
            Value::from("0404"),
            Value::from("200.0"),
            Value::from("accepted"),
            Value::from("1.5"),
            Value::from("nan"),
            Value::from("1e40"),
            Value::from("0x10"),
            Value::from("9007199254740993"),
            Value::Null,
        ],
        CanonicalType::Severity => vec![
            Value::from(17),
            Value::from(13),
            Value::from("17"),
            Value::from("017"),
            Value::from(0),
            Value::from(25),
            Value::from(1.5),
            Value::from("error"),
            Value::Null,
        ],
    }
}

/// Literals a generated comparison against `pin` can carry.
///
/// Type-appropriate on purpose, exactly as the deterministic matrix is: a
/// word against a numeric pin is a `DuckDB` conversion error, so there is
/// no row set for the evaluator to agree with. The VARCHAR pin is the
/// exception — its rules are the ones that take a literal of either shape.
fn literal_pool(pin: CanonicalType) -> &'static [&'static str] {
    match pin {
        CanonicalType::BigInt => &["1", "2", "404", "1.5", "-1", "9007199254740992"],
        CanonicalType::Boolean => &["true", "false"],
        // The NaN literal is quoted: a bare `nan` in an expression
        // position is a field reference, and the quoted spelling binds
        // through the same content coercion the search stage applies.
        CanonicalType::Double => &["0", "1.5", "-1.5", "200", "404", "\"nan\""],
        CanonicalType::Timestamp => &[
            "\"2026-01-15T00:00:00Z\"",
            "\"2026-01-15T09:00:00Z\"",
            "\"2026-01-16 00:00:00\"",
        ],
        CanonicalType::Varchar => &[
            "200",
            "400",
            "1.5",
            "9007199254740993",
            // The parser hands a negative literal over as a unary
            // negation, not a signed literal — a shape the pinned door
            // has to fold before it can bind.
            "-400",
            "-1.5",
            "\"-400\"",
            "\"200\"",
            "\"accepted\"",
            "\"nan\"",
        ],
        CanonicalType::Severity => &["17", "13", "0", "\"error\"", "\"warn\"", "\"error2\""],
    }
}

/// [`literal_pool`] minus the BIGINT fraction: `DuckDB` widens a mixed
/// integer/fraction `IN` list to DOUBLE, and DOUBLE is blind above 2^53:
/// `status IN (1.5, 9007199254740992)` matches a stored `9007199254740993`
/// in batch and nowhere else.
fn in_list_pool(pin: CanonicalType) -> &'static [&'static str] {
    match pin {
        CanonicalType::BigInt => &["1", "2", "404", "-1", "9007199254740992"],
        other => literal_pool(other),
    }
}

const GENERATIVE_REGEXES: [&str; 6] = ["^2", "4", "acc", "true", "^40", "0"];
const GENERATIVE_GLOBS: [&str; 5] = ["2%", "%0%", "true", "acc%", "%.%"];

const GENERATIVE_ORDERED_OPS: [&str; 6] = ["==", "!=", ">", ">=", "<", "<="];

fn random_comparison(rng: &mut Rng, pin: CanonicalType) -> String {
    let lits = literal_pool(pin);
    match rng.range(6) {
        0 | 1 => format!(
            "status {} {}",
            rng.pick(&GENERATIVE_ORDERED_OPS),
            rng.pick(lits)
        ),
        2 => format!(
            "{} {} status",
            rng.pick(lits),
            rng.pick(&GENERATIVE_ORDERED_OPS)
        ),
        3 => {
            let list = in_list_pool(pin);
            format!("status in ({}, {})", rng.pick(list), rng.pick(list))
        }
        4 => format!("status matches \"{}\"", rng.pick(&GENERATIVE_REGEXES)),
        _ => format!("status like \"{}\"", rng.pick(&GENERATIVE_GLOBS)),
    }
}

fn random_condition(rng: &mut Rng, pin: CanonicalType) -> String {
    let base = random_comparison(rng, pin);
    match rng.range(6) {
        0 => format!("not ({base})"),
        1 => format!("({base}) and message == \"hello\""),
        2 => format!("({base}) or message == \"nope\""),
        3 => format!("not (({base}) and message == \"hello\")"),
        _ => base,
    }
}

#[test]
fn pinned_where_let_parity_generative() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(trawl_core::conform::SESSION_TIME_ZONE_SQL)
        .unwrap();
    let mut rng = Rng::new(0x5A11_CEA5_0000_0066);

    // Every snapshot carries a string sibling: a lone value lets `read_json`
    // retype the column before the conform sees it (a single-row snapshot
    // holding `"infinity"` infers DATE and stores 1900-01-01).
    let mut sibling = status_event(&Value::from("sentinel"));
    sibling.insert("message".into(), Value::from("sibling"));
    sibling.insert("_time".into(), Value::from("2026-01-01T12:00:00Z"));
    sibling.insert("_ingested".into(), Value::from("2026-01-01T12:00:01Z"));

    let mut seen: std::collections::BTreeSet<(String, Option<bool>)> =
        std::collections::BTreeSet::new();
    let mut cold_lane = 0u32;

    for _ in 0..400 {
        let pin = *rng.pick(&GENERATIVE_PINS);
        let ft = pinned(&[("status", pin)]);
        let pool = wire_pool(pin);
        let wire = rng.pick(&pool).clone();
        let absent = rng.range(8) == 0;

        let mut event = if absent {
            absent_status_event()
        } else {
            status_event(&wire)
        };
        // The REPLACE list always names both envelope timestamps.
        event.insert("_time".into(), Value::from("2026-01-01T12:00:00Z"));
        event.insert("_ingested".into(), Value::from("2026-01-01T12:00:01Z"));

        // The sibling also keeps the column present for the absent case:
        // a snapshot in which no row carries `status` has no such column
        // for either lane to read (the executor's missing-column policy
        // answers that, not the comparison rules), while a sibling makes
        // it the NULL a real corpus holds for a row that skipped it.
        let siblings = std::slice::from_ref(&sibling);

        let condition = random_condition(&mut rng, pin);
        let answer = assert_where_parity_hot_only(
            &conn,
            &format!("* | where {condition}"),
            &event,
            &ft,
            siblings,
        );
        assert_let_parity_hot_only(&conn, &condition, &event, &ft, siblings);
        seen.insert((format!("{pin:?}"), answer));

        // The cold lane too, wherever the wire shape already infers the
        // pin's physical type: a VARCHAR pin over a JSON string, and the
        // null/absent case the typed-NULL parquet covers for every pin.
        let cold_ready =
            absent || wire.is_null() || (pin == CanonicalType::Varchar && wire.is_string());
        if cold_ready {
            cold_lane += 1;
            assert_where_parity(&conn, &format!("* | where {condition}"), &event, &ft);
        }
    }

    for pin in GENERATIVE_PINS {
        for answer in [Some(true), Some(false), None] {
            assert!(
                seen.contains(&(format!("{pin:?}"), answer)),
                "generator never produced {answer:?} under the {pin:?} pin"
            );
        }
    }
    assert!(cold_lane > 0, "the cold lane never ran");
}
