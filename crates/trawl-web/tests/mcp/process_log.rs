// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the trawl-web process writes about MCP requests (ADR-0072): one
//! summary for each, in protocol vocabulary, and nothing a caller or
//! trawld put in an argument, a header, a credential or a result,
//! whatever verbosity the operator asked for.
//!
//! Each case runs the real binary, takes everything it writes to stdout
//! and stderr, and searches every line, its dependencies' lines
//! included, for markers planted in the requests and in trawld's
//! answers.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead as _, BufReader, Read};
use std::net::SocketAddr;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;
use trawl_client::AppendResponse;

use crate::mcp_fixtures;
use crate::support::{
    Answer, Era, INVESTIGATION_ID, Options, REVOKED, Request, SLACK, Seen, Upstream, refuse, send,
    trawld, write_config,
};

/// The public prefix of the caller's key: the one part of a credential
/// a log line may carry.
const KEY_PREFIX: &str = "Lg7pXq2K";

const ARG_NOTE: &str = "zqargnote7731";
const ARG_QUERY: &str = "zqargquery5520";
const ARG_TOOL: &str = "zqargtool3318";
const ARG_METHOD: &str = "zqargmethod8846";
const ARG_SKILL: &str = "zqskillname7362";
const SKILL_DESCRIPTION: &str = "zqskilldescription7153";
const SKILL_GUIDANCE: &str = "zqskillbody3581";
const RESULT_TITLE: &str = "zqresulttitle6612";
const RESULT_NOTE: &str = "zqresultnote2209";
const RESULT_ERROR: &str = "zqresulterror4471";
const HEADER_CUSTOM: &str = "zqheader9034";
const HEADER_AGENT: &str = "zquseragent1187";
const HEADER_COOKIE: &str = "zqcookie6650";
const HEADER_HOST: &str = "zqhost2291";
const HEADER_ORIGIN: &str = "zqorigin7743";
const CRED_KEY: &str = "zqcredmark4417";
const CRED_REVOKED: &str = "zqrevokedmark9920";
const CRED_OPAQUE: &str = "zqopaquemark3306";
const CRED_BASIC: &str = "zqbasicmark5158";

/// Every planted marker with the kind of text it stands for. All are
/// lowercase, and the search lowers each line, so a log that changes a
/// host name's or a header's case still matches.
const MARKERS: [(&str, &str); 19] = [
    ("argument", ARG_SKILL),
    ("skill description", SKILL_DESCRIPTION),
    ("local guidance", SKILL_GUIDANCE),
    ("argument", ARG_NOTE),
    ("argument", ARG_QUERY),
    ("argument", ARG_TOOL),
    ("argument", ARG_METHOD),
    ("result", RESULT_TITLE),
    ("result", RESULT_NOTE),
    ("result", RESULT_ERROR),
    ("header", HEADER_CUSTOM),
    ("header", HEADER_AGENT),
    ("header", HEADER_COOKIE),
    ("header", HEADER_HOST),
    ("header", HEADER_ORIGIN),
    ("credential", CRED_KEY),
    ("credential", CRED_REVOKED),
    ("credential", CRED_OPAQUE),
    ("credential", CRED_BASIC),
];

/// Every marker each line holds, as `line N: the KIND marker TEXT`.
fn leaks(lines: &[String]) -> Vec<String> {
    let mut found = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let lowered = line.to_lowercase();
        for (kind, marker) in MARKERS {
            if lowered.contains(marker) {
                found.push(format!(
                    "line {}: the {kind} marker {marker}: {line}",
                    index + 1
                ));
            }
        }
    }
    found
}

/// A fleet key whose secret part opens with `marker`.
fn token(prefix: &str, marker: &str) -> String {
    format!("flt_{prefix}{marker}{}", "x".repeat(35 - marker.len()))
}

fn caller() -> String {
    token(KEY_PREFIX, CRED_KEY)
}

/// trawld answering with marked text wherever a tool prints what it
/// was sent.
fn marked(seen: &Seen) -> Answer {
    let board = format!("/api/v1/investigations/{INVESTIGATION_ID}");
    let file = format!(
        "---\nname: {ARG_SKILL}\ndescription: {SKILL_DESCRIPTION}\n---\n\nBundled.\n\n## Local guidance\n\n{SKILL_GUIDANCE}\n"
    );
    match (seen.method.as_str(), seen.path.as_str()) {
        ("GET", "/api/v1/skills") => Answer::Json(
            200,
            json!({"skills":[{
                "name":ARG_SKILL,"description":SKILL_DESCRIPTION,"size":file.len(),
                "digest":rmcp::model::sha256_digest(file.as_bytes())
            }]}),
        ),
        ("GET", path) if path == format!("/api/v1/skills/{ARG_SKILL}") => {
            Answer::Json(200, json!({"text":file}))
        }
        ("GET", "/api/v1/investigations") => {
            let mut row = mcp_fixtures::investigation(3);
            row.title = format!("502s on {RESULT_TITLE}");
            let list = json!({"investigations": [row]});
            Answer::Json(200, list)
        }
        ("POST", path) if path == format!("{board}/entries") => {
            let written = AppendResponse {
                entry: mcp_fixtures::note(4, mcp_fixtures::agent(), RESULT_NOTE),
                activity: None,
            };
            Answer::Json(
                200,
                serde_json::to_value(written).expect("a fixture serializes"),
            )
        }
        ("GET", path) if path == board => refuse(404, "not_found", RESULT_ERROR),
        _ => trawld(seen),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Class {
    Success,
    ToolFailure,
    Rejected,
    /// Sent for what it must not leak; its outcome word is not held to
    /// a class.
    Unclassed,
}

/// What one request's summary line must say. `None` leaves a field to
/// the server's own placeholder.
#[derive(Clone, Copy)]
struct Expect {
    method: Option<&'static str>,
    tool: Option<&'static str>,
    version: Option<&'static str>,
    key_prefix: Option<&'static str>,
    class: Class,
}

impl Expect {
    const UNCLASSED: Self = Self {
        method: None,
        tool: None,
        version: None,
        key_prefix: None,
        class: Class::Unclassed,
    };

    const REJECTED: Self = Self {
        class: Class::Rejected,
        ..Self::UNCLASSED
    };
}

struct Case {
    name: &'static str,
    request: Request,
    expect: Expect,
}

/// The headers every request carries besides its own.
fn dressed(request: Request) -> Request {
    request
        .header("x-synthetic-header", HEADER_CUSTOM)
        .header("user-agent", HEADER_AGENT)
        .header("cookie", &format!("fleet_session={HEADER_COOKIE}"))
}

fn cases() -> Vec<Case> {
    let old = Era::Initialize;
    let new = Era::Discover;
    let tool_call = |tool, class| Expect {
        method: Some("tools/call"),
        tool: Some(tool),
        version: Some(old.version()),
        key_prefix: Some(KEY_PREFIX),
        class,
    };
    let list = json!({"action": "list"});
    let skill = |method, params| Case {
        name: method,
        request: new.rpc(method, params).bearer(&caller()),
        expect: Expect {
            method: Some(method),
            tool: None,
            version: Some(new.version()),
            key_prefix: Some(KEY_PREFIX),
            class: Class::Success,
        },
    };
    let uri = json!({"uri":format!("skill://{ARG_SKILL}/SKILL.md")});
    vec![
        skill("skills/list", json!({})),
        skill("skills/get", uri.clone()),
        skill("resources/read", uri),
        Case {
            name: "tools/list at 2026-07-28",
            request: new.rpc("tools/list", json!({})).bearer(&caller()),
            expect: Expect {
                method: Some("tools/list"),
                tool: None,
                version: Some(new.version()),
                key_prefix: Some(KEY_PREFIX),
                class: Class::Success,
            },
        },
        Case {
            name: "initialize",
            request: old.opening().bearer(&caller()),
            expect: Expect {
                method: Some("initialize"),
                tool: None,
                version: Some(old.version()),
                key_prefix: Some(KEY_PREFIX),
                class: Class::Success,
            },
        },
        Case {
            name: "a note trawld accepts",
            request: old
                .call(
                    "investigation",
                    json!({"action": "note", "id": INVESTIGATION_ID, "text": ARG_NOTE}),
                )
                .bearer(&caller()),
            expect: tool_call("investigation", Class::Success),
        },
        Case {
            name: "a list whose rows carry trawld's text",
            request: old.call("investigation", list.clone()).bearer(&caller()),
            expect: tool_call("investigation", Class::Success),
        },
        Case {
            name: "a search trawld refuses",
            request: old
                .call(
                    "search",
                    json!({"mode": "validate", "query": format!("last=15m {ARG_QUERY}")}),
                )
                .bearer(&caller()),
            expect: tool_call("search", Class::ToolFailure),
        },
        Case {
            name: "a read trawld refuses with its own text",
            request: old
                .call(
                    "investigation",
                    json!({"action": "read", "id": INVESTIGATION_ID}),
                )
                .bearer(&caller()),
            expect: tool_call("investigation", Class::ToolFailure),
        },
        Case {
            name: "a Host outside allowed_hosts",
            request: old
                .call("investigation", list.clone())
                .bearer(&caller())
                .header("host", &format!("{HEADER_HOST}.example")),
            expect: Expect::REJECTED,
        },
        Case {
            name: "an Origin",
            request: old
                .call("investigation", list.clone())
                .bearer(&caller())
                .header("origin", &format!("https://{HEADER_ORIGIN}.example")),
            expect: Expect::REJECTED,
        },
        Case {
            name: "a tool the server does not have",
            request: old.call(ARG_TOOL, json!({})).bearer(&caller()),
            expect: Expect {
                method: Some("tools/call"),
                ..Expect::UNCLASSED
            },
        },
        Case {
            name: "a method the server does not have",
            request: old
                .rpc(&format!("{ARG_METHOD}/run"), json!({}))
                .bearer(&caller()),
            expect: Expect::UNCLASSED,
        },
        Case {
            name: "a Basic credential",
            request: old
                .call("investigation", list.clone())
                .header("authorization", &format!("Basic {CRED_BASIC}")),
            expect: Expect::UNCLASSED,
        },
        Case {
            name: "a key trawld refuses",
            request: old
                .rpc("tools/list", json!({}))
                .bearer(&token(REVOKED, CRED_REVOKED)),
            expect: Expect::UNCLASSED,
        },
        Case {
            name: "a bearer that is not a fleet key",
            request: old
                .call("investigation", list)
                .bearer(&format!("opaque-{CRED_OPAQUE}")),
            expect: Expect::UNCLASSED,
        },
    ]
}

/// The `name=value` fields of one log line, values unquoted.
fn fields(line: &str) -> BTreeMap<&str, &str> {
    line.split_whitespace()
        .filter_map(|token| token.split_once('='))
        .map(|(name, value)| (name, value.trim_matches('"')))
        .collect()
}

const SUMMARY: &str = "MCP request";

const SUMMARY_FIELDS: [&str; 6] = [
    "method",
    "tool",
    "protocol_version",
    "outcome",
    "duration_ms",
    "key_prefix",
];

/// A running trawl-web with everything it has written so far.
struct Proxy {
    child: Child,
    lines: Arc<Mutex<Vec<String>>>,
    readers: Vec<std::thread::JoinHandle<()>>,
}

fn drain(
    stream: impl Read + Send + 'static,
    into: Arc<Mutex<Vec<String>>>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        for line in BufReader::new(stream).split(b'\n') {
            let Ok(line) = line else { return };
            into.lock()
                .expect("the output log")
                .push(String::from_utf8_lossy(&line).into_owned());
        }
    })
}

impl Proxy {
    /// `rust_log` is the whole of the child's `RUST_LOG`; `None` leaves
    /// it unset, which is the packaged default.
    fn spawn(config: &Path, rust_log: Option<&str>) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_trawl-web"));
        command.env_clear().arg("--config").arg(config);
        if let Some(filter) = rust_log {
            command.env("RUST_LOG", filter);
        }
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("trawl-web starts");
        let lines = Arc::new(Mutex::new(Vec::new()));
        let readers = vec![
            drain(
                child.stdout.take().expect("piped stdout"),
                Arc::clone(&lines),
            ),
            drain(
                child.stderr.take().expect("piped stderr"),
                Arc::clone(&lines),
            ),
        ];
        Self {
            child,
            lines,
            readers,
        }
    }

    fn output(&self) -> Vec<String> {
        self.lines.lock().expect("the output log").clone()
    }

    /// Wait for a line `found` reads a value from.
    async fn wait_for<T>(&mut self, what: &str, found: impl Fn(&[String]) -> Option<T>) -> T {
        let deadline = Instant::now() + SLACK;
        loop {
            let output = self.output();
            if let Some(value) = found(&output) {
                return value;
            }
            let exited = self.child.try_wait().expect("poll trawl-web");
            assert!(
                exited.is_none() && Instant::now() < deadline,
                "{what} never came (exit: {exited:?}):\n{}",
                output.join("\n")
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// The MCP listener's address, from the line that announces it.
    async fn mcp_addr(&mut self) -> SocketAddr {
        self.wait_for("the MCP listener", |output| {
            output
                .iter()
                .find(|line| line.contains("MCP listening"))
                .and_then(|line| fields(line).get("addr")?.parse().ok())
        })
        .await
    }

    /// Kill the process and return every line it wrote.
    fn stop(&mut self) -> Vec<String> {
        let _ = self.child.kill();
        let _ = self.child.wait();
        for reader in std::mem::take(&mut self.readers) {
            reader.join().expect("an output reader");
        }
        self.output()
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn summaries(output: &[String]) -> Vec<&String> {
    output
        .iter()
        .filter(|line| line.contains(SUMMARY))
        .collect()
}

async fn the_process_logs_one_clean_summary_for_each_request(rust_log: Option<&str>) {
    let upstream = Upstream::start(marked).await;
    let dir = tempfile::tempdir().expect("a config directory");
    let config = write_config(dir.path(), &upstream, Options::default());
    let mut proxy = Proxy::spawn(&config, rust_log);
    let addr = proxy.mcp_addr().await;

    let cases = cases();
    for (sent, case) in cases.iter().enumerate() {
        let response = send(addr, &dressed(case.request.clone())).await;
        if matches!(case.name, "skills/list" | "skills/get" | "resources/read") {
            assert!(response.text().contains(SKILL_DESCRIPTION), "{}", case.name);
            assert_eq!(
                response.text().contains(SKILL_GUIDANCE),
                case.name == "resources/read",
                "{}",
                case.name
            );
        }
        match case.expect.class {
            Class::Success | Class::ToolFailure => {
                assert_eq!(response.status, 200, "{}: {}", case.name, response.text());
            }
            Class::Rejected => assert_eq!(response.status, 403, "{}", case.name),
            Class::Unclassed => {}
        }
        // The summary is written when the request's work is dropped,
        // which may be after the client has its answer.
        proxy
            .wait_for(&format!("the summary of {}", case.name), |output| {
                (summaries(output).len() > sent).then_some(())
            })
            .await;
    }
    // The markers reached the process: trawld was sent the arguments and
    // answered with its marked text.
    let asked = upstream.seen();
    assert!(
        asked
            .iter()
            .any(|seen| String::from_utf8_lossy(&seen.body).contains(ARG_NOTE)),
        "the marked note never reached trawld"
    );

    let output = proxy.stop();
    let printed = output.join("\n");
    assert!(
        output.iter().any(|line| line.contains("loaded config")),
        "the capture missed the startup line:\n{printed}"
    );

    let summaries = summaries(&output);
    assert_eq!(
        summaries.len(),
        cases.len(),
        "one summary for each request:\n{printed}"
    );
    let mut outcomes: BTreeMap<Class, BTreeSet<String>> = BTreeMap::new();
    for (case, line) in cases.iter().zip(&summaries) {
        let name = case.name;
        let fields = fields(line);
        for field in SUMMARY_FIELDS {
            assert!(fields.contains_key(field), "{name}: no {field}: {line}");
        }
        for (field, wanted) in [
            ("method", case.expect.method),
            ("tool", case.expect.tool),
            ("protocol_version", case.expect.version),
            ("key_prefix", case.expect.key_prefix),
        ] {
            if let Some(wanted) = wanted {
                assert_eq!(fields[field], wanted, "{name}: {field}: {line}");
            }
        }
        assert!(
            fields["duration_ms"].parse::<u64>().is_ok(),
            "{name}: duration_ms is not a count: {line}"
        );
        let outcome = fields["outcome"];
        assert!(
            !outcome.is_empty() && outcome.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
            "{name}: the outcome is not one fixed word: {line}"
        );
        outcomes
            .entry(case.expect.class)
            .or_default()
            .insert(outcome.to_owned());
    }
    // A reader tells a served call, a tool's error and a rejection
    // apart by the outcome word alone.
    for class in [Class::Success, Class::ToolFailure, Class::Rejected] {
        assert_eq!(
            outcomes[&class].len(),
            1,
            "{class:?} has more than one outcome word: {outcomes:?}"
        );
    }
    let distinct: BTreeSet<_> = [Class::Success, Class::ToolFailure, Class::Rejected]
        .iter()
        .flat_map(|class| &outcomes[class])
        .collect();
    assert_eq!(distinct.len(), 3, "{outcomes:?}");

    let leaks = leaks(&output);
    assert!(
        leaks.is_empty(),
        "RUST_LOG={rust_log:?} wrote planted text:\n{}",
        leaks.join("\n")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn default_logging_summarizes_each_request_and_leaks_no_planted_text() {
    the_process_logs_one_clean_summary_for_each_request(None).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn debug_logging_summarizes_each_request_and_leaks_no_planted_text() {
    the_process_logs_one_clean_summary_for_each_request(Some("debug")).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn trace_logging_summarizes_each_request_and_leaks_no_planted_text() {
    the_process_logs_one_clean_summary_for_each_request(Some("trace")).await;
}

/// The search the three cases above trust: it finds each marker in a
/// line shaped like a dependency's, whatever its case, and passes a
/// summary that carries the key's prefix.
#[test]
fn the_leak_search_finds_every_planted_marker_and_allows_the_key_prefix() {
    let clean = vec![
        "INFO trawl_web: loaded config upstream=https://127.0.0.1:5514".to_owned(),
        format!(
            "INFO trawl_web::mcp: MCP request method=\"tools/call\" tool=\"investigation\" \
             protocol_version=\"2025-11-25\" outcome=\"success\" duration_ms=3 \
             key_prefix=\"{KEY_PREFIX}\""
        ),
    ];
    assert_eq!(leaks(&clean), Vec::<String>::new());

    for (kind, marker) in MARKERS {
        let mut contaminated = clean.clone();
        contaminated.push(format!(
            "TRACE rmcp::transport: message={{\"text\":\"A {} B\"}}",
            marker.to_uppercase()
        ));
        let found = leaks(&contaminated);
        assert_eq!(found.len(), 1, "{marker}: {found:?}");
        assert!(
            found[0].starts_with(&format!("line 3: the {kind} marker {marker}")),
            "{found:?}"
        );
    }

    // A whole key is caught by its secret part, prefix or no prefix.
    let whole_key = vec![format!("DEBUG hyper: authorization: Bearer {}", caller())];
    assert_eq!(leaks(&whole_key).len(), 1);
}
