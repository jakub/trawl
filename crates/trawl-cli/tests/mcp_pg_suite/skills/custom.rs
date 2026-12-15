// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Custom skills (ADR-0073) from the publishing API through both direct
//! transports. A reader must not tell a retired, unauthorized or missing
//! name apart, and every published file must match its preview bytes.

use reqwest::StatusCode;
use serde::Serialize;
use serde_json::{Value, json};
use trawl_api::skills::{
    CustomDraft, CustomOperation, CustomSkill, SKILL_CATALOG_LIMIT, SKILL_DESCRIPTION_MAX_CHARS,
    SkillCommit, SkillPreview,
};

use super::{CATALOG, NAMES, check_hints, pinned_http, verify};
use crate::common::Server;
use crate::common::mcp::{Era, Mcp, Session, home_as};
use crate::web_mcp::{HttpMcp, TOOL_TIMEOUT_SECS, WebMcp};

const CUSTOM: &str = "/api/v1/skill-publications/custom";
const NAME: &str = "investigate-failed-backups";
/// A valid custom name that is never published.
const UNKNOWN: &str = "never-published";
const SENTINEL: &str = "zqcustomprocedure4417";
const DESC_A: &str = "Use when a nightly backup failed: \"backup\" # not a comment \\ naïve 日本 zqcustomprocedure4417";
const DESC_B: &str = "Use after any failed backup or snapshot job — zqcustomprocedure4417";
// Delimiter lines and markup stay body text. The two bodies have the same
// length, so only the digest can reject a stale manifest.
const BODY_A: &str = "# Failed backups\n\n---\nname: injected\ndescription: injected\n---\n\n<script>alert(1)</script>\n\nzqcustomprocedure4417 step A.\n";
const BODY_B: &str = "# Failed backups\n\n---\nname: injected\ndescription: injected\n---\n\n<script>alert(1)</script>\n\nzqcustomprocedure4417 step B.\n";

fn uri(name: &str) -> String {
    format!("skill://{name}/SKILL.md")
}

fn draft(
    name: &str,
    expected_revision: u64,
    operation: CustomOperation,
    description: &str,
    body: &str,
) -> CustomDraft {
    CustomDraft {
        name: name.into(),
        expected_revision,
        operation,
        description: description.into(),
        body: body.into(),
    }
}

fn lifecycle(name: &str, expected_revision: u64, operation: CustomOperation) -> CustomDraft {
    draft(name, expected_revision, operation, "", "")
}

async fn post(
    server: &Server,
    token: &str,
    action: &str,
    body: &impl Serialize,
) -> reqwest::Response {
    pinned_http(server)
        .post(format!("{}{CUSTOM}/{action}", server.url))
        .bearer_auth(token)
        .json(body)
        .send()
        .await
        .unwrap()
}

async fn preview(server: &Server, token: &str, draft: &CustomDraft) -> SkillPreview {
    let response = post(server, token, "preview", draft).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{:?} preview",
        draft.operation
    );
    let preview: SkillPreview = response.json().await.unwrap();
    assert!(verify(
        &json!({"size": preview.text.len(), "digest": preview.digest}),
        preview.text.as_bytes()
    ));
    preview
}

async fn commit(
    server: &Server,
    token: &str,
    draft: CustomDraft,
    preview: &SkillPreview,
) -> reqwest::Response {
    let commit = SkillCommit {
        draft,
        preview_id: preview.preview_id.clone(),
        proof: preview.proof.clone(),
    };
    post(server, token, "commit", &commit).await
}

/// Preview and publish one change, checking the record the server returns.
async fn change(
    server: &Server,
    publisher: &str,
    draft: CustomDraft,
) -> (SkillPreview, CustomSkill) {
    let preview = preview(server, publisher, &draft).await;
    let (name, revision, operation) =
        (draft.name.clone(), draft.expected_revision, draft.operation);
    let response = commit(server, publisher, draft, &preview).await;
    assert_eq!(response.status(), StatusCode::OK, "{operation:?} {name}");
    let skill: CustomSkill = response.json().await.unwrap();
    assert_eq!(skill.name, name);
    assert_eq!(skill.revision, revision + 1);
    assert_eq!(skill.last_change.revision, revision + 1);
    assert_eq!(skill.last_change.operation, operation);
    assert_eq!(skill.last_change.digest, preview.digest);
    assert_eq!(skill.last_change.preview_id, preview.preview_id);
    assert_eq!(skill.retired, operation == CustomOperation::Retire);
    (preview, skill)
}

fn echoes(error: &Value, submitted: &str) -> bool {
    match error {
        Value::String(text) => text.contains(submitted),
        Value::Array(items) => items.iter().any(|item| echoes(item, submitted)),
        Value::Object(fields) => fields
            .iter()
            .any(|(key, value)| key.contains(submitted) || echoes(value, submitted)),
        _ => false,
    }
}

#[test]
fn detects_escaped_publication_text_in_error_responses() {
    let description = "Check \"backup\" entries.";
    let body = "Overflow.\n";
    let response = json!({"error": {
        "message": format!("Rejected: {description}"),
        "details": [{"value": body}],
    }})
    .to_string();
    let response: Value = serde_json::from_str(&response).unwrap();
    assert!(echoes(&response, body));
    assert!(echoes(&response, description));
    assert!(!echoes(&response, "Unrelated text."));
}

/// The server refuses the change at preview or commit. Neither reply
/// may echo the submitted text.
async fn refused(server: &Server, publisher: &str, draft: CustomDraft) {
    let response = post(server, publisher, "preview", &draft).await;
    let (status, body) = if response.status() == StatusCode::OK {
        let preview: SkillPreview = response.json().await.unwrap();
        let response = commit(server, publisher, draft.clone(), &preview).await;
        (response.status(), response.text().await.unwrap())
    } else {
        (response.status(), response.text().await.unwrap())
    };
    assert!(
        status.is_client_error(),
        "{:?} {}: {status}",
        draft.operation,
        draft.name
    );
    let body: Value = serde_json::from_str(&body).expect("structured publication error");
    assert!(body["error"]["message"].is_string());
    if !draft.description.is_empty() {
        assert!(!echoes(&body, &draft.description));
    }
    if !draft.body.is_empty() {
        assert!(!echoes(&body, &draft.body));
    }
}

/// Two quoted YAML scalars, then the exact body after `---\n\n`.
fn assert_file(text: &str, name: &str, description: &str, body: &str) {
    let rest = text.strip_prefix("---\n").expect("opening delimiter");
    let (name_line, rest) = rest.split_once('\n').expect("name line");
    let (description_line, rest) = rest.split_once('\n').expect("description line");
    assert!(
        rest == format!("---\n\n{body}"),
        "{name}: body is not exact"
    );
    let scalar = |line: &str, key: &str| -> String {
        let value = line
            .strip_prefix(&format!("{key}: "))
            .unwrap_or_else(|| panic!("{name}: no {key} field"));
        assert!(value.len() >= 2 && value.starts_with('"') && value.ends_with('"'));
        serde_json::from_str(value).unwrap_or_else(|e| panic!("{name}: {key} is not quoted: {e}"))
    };
    assert_eq!(scalar(name_line, "name"), name);
    assert_eq!(scalar(description_line, "description"), description);
}

/// The reply without its request id.
fn outcome(mut reply: Value) -> Value {
    match reply.get_mut("error") {
        Some(error) => json!({"error": error.take()}),
        None => json!({"result": reply["result"].take()}),
    }
}

fn listed_names(list: &Value) -> Vec<String> {
    list["result"]["skills"]
        .as_array()
        .unwrap_or_else(|| panic!("no skills: {list}"))
        .iter()
        .map(|s| {
            s["frontmatter"]["name"]
                .as_str()
                .expect("a listed name")
                .to_owned()
        })
        .collect()
}

/// What one caller learns about `name` through one transport.
#[derive(Debug, PartialEq)]
struct Sight {
    list: Value,
    get: Value,
    read: Value,
}

async fn sight(mcp: &mut impl Session, name: &str) -> Sight {
    let uri = uri(name);
    Sight {
        list: outcome(mcp.request("skills/list", json!({})).await),
        get: outcome(mcp.request("skills/get", json!({"uri": uri})).await),
        read: outcome(mcp.request("resources/read", json!({"uri": uri})).await),
    }
}

/// `name` looks exactly like a name nobody published, and the five
/// shipped skills still verify.
async fn hidden(mcp: &mut impl Session, name: &str) {
    let target = sight(mcp, name).await;
    let unknown = sight(mcp, UNKNOWN).await;
    assert_eq!(target, unknown, "{:?} {name}", mcp.era());
    assert_eq!(target.get["error"]["code"], -32602);
    assert_eq!(target.read["error"]["code"], -32602);
    assert!(!format!("{target:?}").contains(SENTINEL));
    assert_eq!(listed_names(&target.list), NAMES);
    verify_listed(mcp, &target.list).await;
}

/// Every listed file verifies against its manifest entry.
async fn verify_listed(mcp: &mut impl Session, list: &Value) {
    check_hints(&list["result"]);
    for entry in list["result"]["skills"].as_array().unwrap() {
        let read = mcp
            .request("resources/read", json!({"uri": entry["uri"]}))
            .await;
        check_hints(&read["result"]);
        let text = read["result"]["contents"][0]["text"].as_str().unwrap();
        assert!(
            verify(&entry["resources"][0], text.as_bytes()),
            "{}",
            entry["uri"]
        );
    }
}

/// `name` is listed after the shipped skills and its file is `text`.
/// Returns the manifest entry.
async fn shown(mcp: &mut impl Session, name: &str, description: &str, text: &str) -> Value {
    let seen = sight(mcp, name).await;
    for result in [&seen.list, &seen.get, &seen.read] {
        check_hints(&result["result"]);
    }
    let mut expected: Vec<String> = NAMES.iter().map(|&n| n.to_owned()).collect();
    expected.push(name.to_owned());
    assert_eq!(listed_names(&seen.list), expected);
    let entry = seen.get["result"]["skill"].clone();
    assert_eq!(seen.list["result"]["skills"][NAMES.len()], entry);
    let file =
        json!({"uri": uri(name), "size": text.len(), "digest": entry["resources"][0]["digest"]});
    assert_eq!(
        entry,
        json!({
            "uri": uri(name),
            "frontmatter": {"name": name, "description": description},
            "resources": [file],
        })
    );
    assert_eq!(
        seen.read["result"]["contents"],
        json!([{"uri": uri(name), "mimeType": "text/markdown", "text": text}])
    );
    assert!(verify(&entry["resources"][0], text.as_bytes()));
    verify_listed(mcp, &seen.list).await;
    entry
}

/// A client still holding `previous` rejects the newly published bytes.
async fn stale(mcp: &mut impl Session, previous: &Value, text: &str) {
    let read = mcp
        .request("resources/read", json!({"uri": previous["uri"]}))
        .await;
    let bytes = read["result"]["contents"][0]["text"].as_str().unwrap();
    assert_eq!(bytes, text);
    assert!(!verify(&previous["resources"][0], bytes.as_bytes()));
}

/// A reader with `query` and a caller without it, each over stdio and
/// HTTP. Both HTTP callers share one trawl-web listener.
struct Clients {
    web: WebMcp,
    reader_stdio: Mcp,
    reader_http: HttpMcp,
    limited_stdio: Mcp,
    limited_http: HttpMcp,
    _homes: [tempfile::TempDir; 2],
}

impl Clients {
    async fn start(server: &Server, reader: &str, limited: &str) -> Self {
        let web = WebMcp::start(server, TOOL_TIMEOUT_SECS).await;
        let homes = [home_as(server, reader), home_as(server, limited)];
        let mut reader_stdio = Mcp::spawn_with_log(homes[0].path(), Era::Discover, "trace");
        let mut limited_stdio = Mcp::spawn_with_log(homes[1].path(), Era::Discover, "trace");
        reader_stdio.open().await;
        limited_stdio.open().await;
        Self {
            reader_http: HttpMcp::new(&web, reader, Era::Discover),
            limited_http: HttpMcp::new(&web, limited, Era::Discover),
            web,
            reader_stdio,
            limited_stdio,
            _homes: homes,
        }
    }

    /// Alternate callers on each transport so one key's reply cannot
    /// satisfy the other's request.
    async fn shown(&mut self, name: &str, description: &str, text: &str) -> Value {
        let entry = shown(&mut self.reader_stdio, name, description, text).await;
        hidden(&mut self.limited_http, name).await;
        assert_eq!(
            shown(&mut self.reader_http, name, description, text).await,
            entry
        );
        hidden(&mut self.limited_stdio, name).await;
        entry
    }

    async fn hidden_from_all(&mut self, name: &str) {
        hidden(&mut self.reader_http, name).await;
        hidden(&mut self.limited_stdio, name).await;
        hidden(&mut self.reader_stdio, name).await;
        hidden(&mut self.limited_http, name).await;
    }

    async fn hidden_from_reader(&mut self, name: &str) {
        hidden(&mut self.reader_stdio, name).await;
        hidden(&mut self.reader_http, name).await;
    }

    async fn stale(&mut self, previous: &Value, text: &str) {
        stale(&mut self.reader_stdio, previous, text).await;
        stale(&mut self.reader_http, previous, text).await;
    }

    async fn finish(self, secrets: &[&str]) {
        drop(self.web);
        for (case, mcp) in [
            ("reader", self.reader_stdio),
            ("limited", self.limited_stdio),
        ] {
            let finished = mcp.finish().await;
            finished.assert_clean(case);
            assert!(finished.stderr.contains("starting MCP stdio transport"));
            for secret in secrets {
                assert!(
                    !finished.stderr.contains(secret),
                    "{case} stdio logged a secret"
                );
            }
            assert!(!finished.stderr.contains("skill://"), "{case} logged a URI");
        }
    }
}

/// The raw API body, so a field the typed client drops still counts.
async fn api_file(server: &Server, token: &str, name: &str) -> (StatusCode, Value) {
    let response = pinned_http(server)
        .get(format!("{}{CATALOG}/{name}", server.url))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    let status = response.status();
    if status == StatusCode::OK {
        assert_eq!(response.headers()["cache-control"], "private, no-store");
    }
    (status, response.json().await.unwrap_or(Value::Null))
}

async fn api_hidden(server: &Server, token: &str, name: &str) {
    let unknown = api_file(server, token, UNKNOWN).await;
    assert_eq!(unknown.0, StatusCode::NOT_FOUND);
    assert_eq!(api_file(server, token, name).await, unknown, "{name}");
    let catalog = server.client(token).skill_catalog().await.unwrap();
    let names: Vec<_> = catalog.skills.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, NAMES);
}

async fn api_shown(server: &Server, token: &str, name: &str, text: &str) {
    assert_eq!(
        api_file(server, token, name).await,
        (StatusCode::OK, json!({"text": text}))
    );
}

/// The default 100 requests a minute per role would throttle these
/// fixtures: each MCP read costs one or two API calls.
async fn mint(server: &Server, role: &str, permissions: &[&str]) -> String {
    let token = server.mint(role, permissions).await;
    server
        .state
        .auth
        .key_store
        .set_role_rate_rpm(role, Some(5_000))
        .await
        .unwrap();
    token
}

#[tokio::test(flavor = "multi_thread")]
async fn custom_skill_lifecycle_reaches_both_transports_and_hides_retired_names() {
    use CustomOperation::{Create, Edit, Restore, Retire};
    let server = Server::start(false).await;
    let publisher = mint(&server, "custom-publisher", &["skill_write"]).await;
    let reader = mint(&server, "custom-reader", &["query"]).await;
    let limited = mint(&server, "custom-limited", &["validate"]).await;
    let reader_prefix = server.client(&reader).whoami().await.unwrap().prefix;
    // Keep a recognized grant after revoking `query`, so the reader still
    // reaches the bundled skills instead of failing the call.
    server.assign(&reader_prefix, "custom-limited").await;

    let mut clients = Clients::start(&server, &reader, &limited).await;
    clients.hidden_from_all(NAME).await;
    // An unpublished preview reaches nobody.
    preview(&server, &publisher, &draft(NAME, 0, Create, DESC_A, BODY_A)).await;
    clients.hidden_from_all(NAME).await;

    let (created, skill) =
        change(&server, &publisher, draft(NAME, 0, Create, DESC_A, BODY_A)).await;
    assert_eq!(
        (skill.description.as_str(), skill.body.as_str()),
        (DESC_A, BODY_A)
    );
    assert_file(&created.text, NAME, DESC_A, BODY_A);
    let first = clients.shown(NAME, DESC_A, &created.text).await;
    api_shown(&server, &reader, NAME, &created.text).await;
    api_hidden(&server, &limited, NAME).await;
    api_hidden(&server, &publisher, NAME).await;
    println!("create: {NAME} listed sixth for query, hidden without it");

    preview(&server, &publisher, &draft(NAME, 1, Edit, DESC_A, BODY_B)).await;
    assert_eq!(clients.shown(NAME, DESC_A, &created.text).await, first);
    let (edited, _) = change(&server, &publisher, draft(NAME, 1, Edit, DESC_A, BODY_B)).await;
    assert_file(&edited.text, NAME, DESC_A, BODY_B);
    assert_eq!(edited.text.len(), created.text.len());
    clients.stale(&first, &edited.text).await;
    let second = clients.shown(NAME, DESC_A, &edited.text).await;
    assert_ne!(second, first);
    println!("edit body: same size, the old digest rejects the new bytes");

    let (described, _) = change(&server, &publisher, draft(NAME, 2, Edit, DESC_B, BODY_B)).await;
    assert_file(&described.text, NAME, DESC_B, BODY_B);
    clients.stale(&second, &described.text).await;
    let third = clients.shown(NAME, DESC_B, &described.text).await;

    clients
        .finish(&[SENTINEL, &reader, &limited, &publisher])
        .await;
    let server = server.restart().await;
    let mut clients = Clients::start(&server, &reader, &limited).await;
    assert_eq!(clients.shown(NAME, DESC_B, &described.text).await, third);
    println!("restart: same URI, manifest and bytes");

    let (_, skill) = change(&server, &publisher, lifecycle(NAME, 3, Retire)).await;
    assert_eq!(
        (skill.description.as_str(), skill.body.as_str()),
        (DESC_B, BODY_B)
    );
    clients.hidden_from_all(NAME).await;
    api_hidden(&server, &reader, NAME).await;
    // Retired content stays out of the bundled view too.
    assert!(
        !server
            .client(&reader)
            .skill_file("trawl-environment")
            .await
            .unwrap()
            .text
            .contains(SENTINEL)
    );
    println!("retire: the bookmarked URI matches an unknown name on both routes");

    let (restored, skill) = change(&server, &publisher, lifecycle(NAME, 4, Restore)).await;
    assert_eq!(
        (skill.description.as_str(), skill.body.as_str()),
        (DESC_B, BODY_B)
    );
    assert_eq!(restored.digest, third["resources"][0]["digest"]);
    assert_eq!(clients.shown(NAME, DESC_B, &described.text).await, third);
    api_shown(&server, &reader, NAME, &described.text).await;
    println!("restore: same identity, digest and bytes");

    server.unassign(&reader_prefix, "custom-reader").await;
    clients.hidden_from_reader(NAME).await;
    api_hidden(&server, &reader, NAME).await;
    server.assign(&reader_prefix, "custom-reader").await;
    assert_eq!(clients.shown(NAME, DESC_B, &described.text).await, third);
    println!("revoke and regrant: hidden, then the same manifest");

    clients
        .finish(&[SENTINEL, &reader, &limited, &publisher])
        .await;
    server.stop().await;
}

/// Exactly `SKILL_DESCRIPTION_MAX_CHARS`, multibyte and with quotes, so the
/// full catalog exceeds a 64 KiB reply.
fn long_description(name: &str) -> String {
    let mut description = format!("Use for \"{name}\": ");
    let pad = SKILL_DESCRIPTION_MAX_CHARS - description.chars().count();
    description.extend(std::iter::repeat_n('ü', pad));
    description
}

fn body(name: &str) -> String {
    format!("Procedure for {name}.\n")
}

/// Every entry in list order, with each file read and checked against the
/// preview that published it.
async fn full_catalog(
    mcp: &mut impl Session,
    files: &std::collections::BTreeMap<String, String>,
) -> Value {
    let list = mcp.request("skills/list", json!({})).await;
    check_hints(&list["result"]);
    assert!(list["result"].get("nextCursor").is_none());
    let names = listed_names(&list);
    let expected: Vec<&str> = NAMES
        .iter()
        .copied()
        .chain(files.keys().map(String::as_str))
        .collect();
    assert_eq!(names, expected);
    for entry in list["result"]["skills"].as_array().unwrap() {
        let name = entry["frontmatter"]["name"].as_str().unwrap();
        let read = mcp
            .request("resources/read", json!({"uri": entry["uri"]}))
            .await;
        let text = read["result"]["contents"][0]["text"].as_str().unwrap();
        assert!(verify(&entry["resources"][0], text.as_bytes()), "{name}");
        if let Some(preview) = files.get(name) {
            assert!(text == preview, "{name}: file differs from its preview");
            assert_eq!(entry["frontmatter"]["description"], long_description(name));
        }
    }
    let get = mcp.request("skills/get", json!({"uri": uri("123")})).await;
    assert_eq!(
        get["result"]["skill"],
        list["result"]["skills"][NAMES.len()]
    );
    outcome(list)
}

#[tokio::test(flavor = "multi_thread")]
async fn one_hundred_active_skills_with_long_descriptions_reach_both_transports() {
    use CustomOperation::{Create, Restore, Retire};
    let server = Server::start(false).await;
    let publisher = mint(&server, "bulk-publisher", &["skill_write"]).await;
    let reader = mint(&server, "bulk-reader", &["query"]).await;
    let room = SKILL_CATALOG_LIMIT - NAMES.len();
    let mut names = vec!["123".to_owned()];
    names.extend((1..room).map(|i| format!("bulk-{i:03}")));
    // Publish in reverse so list order cannot come from insertion order.
    let mut files = std::collections::BTreeMap::new();
    for name in names.iter().rev() {
        let description = long_description(name);
        let (preview, _) = change(
            &server,
            &publisher,
            draft(name, 0, Create, &description, &body(name)),
        )
        .await;
        assert_file(&preview.text, name, &description, &body(name));
        files.insert(name.clone(), preview.text);
    }
    let catalog = server.client(&reader).skill_catalog().await.unwrap();
    assert_eq!(catalog.skills.len(), SKILL_CATALOG_LIMIT);
    assert!(serde_json::to_vec(&catalog).unwrap().len() > 64 * 1024);

    let web = WebMcp::start(&server, TOOL_TIMEOUT_SECS).await;
    let home = home_as(&server, &reader);
    let mut stdio = Mcp::spawn(home.path(), Era::Discover);
    stdio.open().await;
    let mut http = HttpMcp::new(&web, &reader, Era::Discover);
    let full = full_catalog(&mut stdio, &files).await;
    assert_eq!(full_catalog(&mut http, &files).await, full);
    println!("{SKILL_CATALOG_LIMIT} active skills listed and verified over stdio and HTTP");

    let overflow = "overflow-skill";
    let extra = || {
        draft(
            overflow,
            0,
            Create,
            "Use when testing capacity.",
            "Overflow.\n",
        )
    };
    refused(&server, &publisher, extra()).await;
    assert_eq!(outcome(http.request("skills/list", json!({})).await), full);

    change(&server, &publisher, lifecycle("bulk-001", 1, Retire)).await;
    let (preview, _) = change(&server, &publisher, extra()).await;
    assert_file(
        &preview.text,
        overflow,
        "Use when testing capacity.",
        "Overflow.\n",
    );
    let listed = listed_names(&stdio.request("skills/list", json!({})).await);
    assert_eq!(listed.len(), SKILL_CATALOG_LIMIT);
    assert_eq!(listed.last().map(String::as_str), Some(overflow));
    assert!(!listed.iter().any(|n| n == "bulk-001"));
    refused(&server, &publisher, lifecycle("bulk-001", 2, Restore)).await;
    assert_eq!(
        listed_names(&http.request("skills/list", json!({})).await),
        listed
    );
    println!("101st create refused; retirement freed a slot; restore refused at capacity");

    change(&server, &publisher, lifecycle(overflow, 1, Retire)).await;
    change(&server, &publisher, lifecycle("bulk-001", 2, Restore)).await;
    assert_eq!(full_catalog(&mut http, &files).await, full);
    assert_eq!(full_catalog(&mut stdio, &files).await, full);
    println!("restore after retirement returns the original full catalog");

    stdio.finish().await.assert_clean("bulk");
    drop(web);
    server.stop().await;
}
