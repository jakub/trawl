// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Verify the JSON-RPC replies as an independent client, including a
//! same-length corrupt file. Print only the public protocol and manifest.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use trawl_api::skills::{
    SKILL_MAX_BYTES, SkillCommit, SkillDraft, SkillManifest, SkillOperation, SkillPreview,
    SkillPublication,
};
use trawl_client::HttpClient;

use crate::common::Server;
use crate::common::mcp::{Era, Mcp, Session, home_as, home_at};
use crate::web_mcp::{HttpMcp, Proxy, TOOL_TIMEOUT_SECS, WebMcp};

const NAMES: &[&str] = &[
    "trawl-environment",
    "trawl-search",
    "trawl-correlate",
    "trawl-compare",
    "trawl-investigate",
];

const CATALOG: &str = "/api/v1/skills";
const ENVIRONMENT_FILE: &str = "/api/v1/skills/trawl-environment";
const UNLISTED_FILE: &str = "/api/v1/skills/unlisted";

// Per-call snapshots can miss an arrival between calls. Check the entire
// trace after shutdown, excluding only stateless HTTP's identity checks.
fn skill_paths(proxy: &Proxy) -> Vec<String> {
    proxy
        .paths()
        .into_iter()
        .filter(|path| path != "/api/v1/whoami")
        .collect()
}

fn verify(resource: &Value, bytes: &[u8]) -> bool {
    resource["size"] == bytes.len()
        && resource["digest"] == format!("sha256:{:x}", Sha256::digest(bytes))
}

fn check_hints(result: &Value) {
    assert_eq!(result["resultType"], "complete", "{result}");
    assert_eq!(result["ttlMs"], 0, "{result}");
    assert_eq!(result["cacheScope"], "private", "{result}");
}

async fn verify_entry(
    mcp: &mut impl Session,
    api: &HttpClient,
    manifest: &SkillManifest,
    entry: &Value,
) {
    let SkillManifest {
        name,
        description,
        digest,
        size,
    } = manifest;
    let uri = format!("skill://{name}/SKILL.md");
    let file = json!({"uri":uri, "size":size, "digest":digest});
    assert_eq!(
        entry,
        &json!({
            "uri":uri, "frontmatter":{"name":name, "description":description},
            "resources":[file],
        })
    );
    let got = mcp.request("skills/get", json!({"uri":uri})).await;
    check_hints(&got["result"]);
    assert_eq!(&got["result"]["skill"], entry);
    if name == "trawl-correlate" {
        println!("skills/get {got}");
    }
    let read = mcp.request("resources/read", json!({"uri":uri})).await;
    check_hints(&read["result"]);
    let text = api.skill_file(name).await.unwrap().text;
    assert_eq!(
        read["result"]["contents"],
        json!([{
            "uri":uri, "mimeType":"text/markdown", "text":text
        }])
    );
    assert!(trawl_api::skills::valid_name(name));
    assert!((1..=1024).contains(&description.chars().count()));
    let description = serde_json::to_string(description).unwrap();
    assert!(text.starts_with(&format!(
        "---\nname: {name}\ndescription: {description}\n---\n\n"
    )));
    assert!(text.len() <= SKILL_MAX_BYTES);
    assert!(verify(&file, text.as_bytes()));
    let mut changed = text.into_bytes();
    *changed.last_mut().unwrap() ^= 1;
    assert!(!verify(&file, &changed));
    println!("skills/get + resources/read {uri} {size} {digest} verified, changed byte rejected");
}

async fn verify_catalog(transport: &str, mcp: &mut impl Session, api: &HttpClient, proxy: &Proxy) {
    let discovery = mcp.request("server/discover", json!({})).await;
    let capabilities = &discovery["result"]["capabilities"];
    assert!(capabilities["resources"].is_object());
    assert_eq!(
        capabilities["extensions"]["io.modelcontextprotocol/skills"],
        json!({}),
        "{discovery}"
    );
    println!(
        "{transport} server/discover {} io.modelcontextprotocol/skills {{}}",
        mcp.era().version()
    );

    let before = proxy.paths().len();
    let list = mcp.request("skills/list", json!({})).await;
    let paths = &proxy.paths()[before..];
    if transport == "stdio" {
        assert_eq!(paths, [CATALOG]);
    } else {
        assert_eq!(paths, ["/api/v1/whoami", CATALOG]);
    }
    check_hints(&list["result"]);
    let skills = list["result"]["skills"].as_array().unwrap();
    let catalog = api.skill_catalog().await.unwrap();
    assert_eq!(
        catalog
            .skills
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>(),
        NAMES
    );
    assert_eq!(skills.len(), NAMES.len());
    println!(
        "{transport} skills/list {paths:?} {} entries, private ttlMs=0",
        skills.len()
    );
    for (entry, manifest) in skills.iter().zip(&catalog.skills) {
        verify_entry(mcp, api, manifest, entry).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn verified_skills_over_stdio_and_http() {
    let server = Server::start(false).await;
    let proxy = Proxy::start(&server).await;
    let token = &server.ingest_token;
    let api = server.client(token);
    let home = home_at(&proxy.url, &proxy.cert_path, token);
    let mut stdio = Mcp::spawn_with_log(home.path(), Era::Discover, "trace");
    verify_catalog("stdio", &mut stdio, &api, &proxy).await;
    let refused = stdio
        .request("skills/get", json!({"uri":"malformed-uri-sentinel"}))
        .await;
    assert_eq!(refused["error"]["code"], -32602);
    let finished = stdio.finish().await;
    finished.assert_clean("skills");
    assert!(finished.stderr.contains("starting MCP stdio transport"));
    assert!(!finished.stderr.contains("malformed-uri-sentinel"));
    assert!(
        !finished.stderr.contains("Check the installation"),
        "stdio logged skill text"
    );
    assert!(
        !finished.stderr.contains("skill://"),
        "stdio logged the skill URI"
    );

    let web = WebMcp::start_at(&proxy.url, &proxy.cert_path, TOOL_TIMEOUT_SECS).await;
    let mut http = HttpMcp::new(&web, token, Era::Discover);
    verify_catalog("HTTP", &mut http, &api, &proxy).await;
    drop(http);
    drop(web);
    server.stop().await;

    let mut expected = Vec::new();
    for _ in ["stdio", "HTTP"] {
        expected.push(CATALOG.to_owned());
        for name in NAMES {
            expected.push(CATALOG.to_owned());
            expected.push(format!("{CATALOG}/{name}"));
        }
    }
    assert_eq!(skill_paths(&proxy), expected);
}

const BOARD: &str = "fedcba9876543210fedcba9876543210";

/// Read the calls out of the shipped files. Only the result ID depends
/// on the run. All inputs stay within this disposable fixture.
async fn examples(api: &HttpClient, name: &str) -> Vec<Value> {
    let file = api.skill_file(name).await.unwrap();
    file.text
        .split("```json\n")
        .skip(1)
        .flat_map(|block| {
            block
                .split_once("\n```")
                .expect("closed example")
                .0
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
        })
        .collect()
}

async fn run(mcp: &mut impl Session, call: &Value) -> Value {
    let tool = call["name"].as_str().unwrap();
    let reply = mcp.call(tool, call["arguments"].clone()).await;
    assert!(!reply.is_error, "{call}: {}", reply.text);
    reply.structured.unwrap()
}

fn bind_result(call: &mut Value, previous: &Value) {
    assert_eq!(call, "0123456789abcdef0123456789abcdef");
    *call = previous["result"]["result_id"].clone();
}

async fn investigate(mcp: &mut impl Session, api: &HttpClient, other: &HttpClient) {
    use crate::mcp_investigation::b_note;
    use trawl_client::{CreateInvestigation, InvestigationId};
    let id = InvestigationId::parse(BOARD).unwrap();
    api.create_investigation(
        BOARD,
        &CreateInvestigation {
            title: "API traffic".into(),
            question: "Did prod emit events?".into(),
            scope: "prod".into(),
        },
    )
    .await
    .unwrap();
    let mut calls = examples(api, "trawl-investigate").await;
    let [read, search, finding] = calls.as_mut_slice() else {
        panic!("expected three board calls")
    };
    let board = run(mcp, read).await;
    assert_eq!(board["seen_seq"], 0);
    assert_eq!(search["arguments"]["seen_seq"], board["seen_seq"]);
    assert_eq!(b_note(other, &id, "Also check ingestion lag").await, 1);

    let step = run(mcp, search).await;
    assert_eq!(step["investigation"]["activity"]["printed_through"], 1);
    assert_eq!(step["seen_seq"], 1);
    assert_eq!(finding["arguments"]["seen_seq"], step["seen_seq"]);
    bind_result(
        &mut finding["arguments"]["references"][0]["result_id"],
        &step,
    );
    let recorded = run(mcp, finding).await;
    assert_eq!(recorded["entry"]["seq"], 4);
    let board = api.read_investigation(BOARD, 0, None).await.unwrap();
    assert_eq!(board.investigation.seq, 4);
    let [_, step, finding] = board.entries.as_slice() else {
        panic!("expected note, step and finding")
    };
    assert_eq!((step.seq, step.updated_seq, finding.seq), (2, 3, 4));
    println!(
        "trawl-investigate read, concurrent note, attached search seen_seq 0 -> 1, finding with kept row at seq 4"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn skill_examples_run_against_events_and_a_shared_board() {
    use crate::mcp_investigation::INVESTIGATOR_PERMISSIONS;
    let mut server = Server::start_with(crate::mcp_conformance::options()).await;
    crate::mcp_conformance::seed(&mut server).await;
    server
        .ingest(&[json!({
            "_time":"2026-01-02T10:00:00Z", "env":"prod", "host":"web-2",
            "service":"api", "message":"sample",
        })])
        .await;
    server.compact().await;
    let token = server.mint("skill-reader", &INVESTIGATOR_PERMISSIONS).await;
    let other = server.mint("skill-peer", &INVESTIGATOR_PERMISSIONS).await;
    let api = server.client(&token);
    let home = crate::common::mcp::home_as(&server, &token);
    let mut mcp = Mcp::spawn(home.path(), Era::Discover);
    mcp.open().await;
    mcp.list_tools().await;
    let calls = examples(&api, "trawl-environment").await;
    let [orient] = calls.as_slice() else {
        panic!("expected orientation")
    };
    let inventory = run(&mut mcp, orient).await;
    assert!(
        inventory["inventory"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["service"] == "api")
    );
    println!("trawl-environment orient found api");

    let mut calls = examples(&api, "trawl-search").await;
    let [fields, validate, execute, read] = calls.as_mut_slice() else {
        panic!("expected four search calls")
    };
    assert!(
        run(&mut mcp, fields).await["fields"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["name"] == "host")
    );
    assert_eq!(run(&mut mcp, validate).await["validation"]["valid"], true);
    assert_eq!(
        validate["arguments"]["query"],
        execute["arguments"]["query"]
    );
    let result = run(&mut mcp, execute).await;
    assert_eq!(result["result"]["rows"].as_array().unwrap().len(), 5);
    bind_result(&mut read["arguments"]["result_id"], &result);
    assert_eq!(
        run(&mut mcp, read).await["result"]["rows"]
            .as_array()
            .unwrap()
            .len(),
        5
    );
    println!("trawl-search fields, validation, execution and second page of five rows");

    let mut calls = examples(&api, "trawl-correlate").await;
    let [sightings, context] = calls.as_mut_slice() else {
        panic!("expected two correlation calls")
    };
    let matches = run(&mut mcp, sightings).await;
    assert_eq!(matches["correlation"]["sightings"]["matches_total"], 14);
    bind_result(&mut context["arguments"]["result_id"], &matches);
    assert_eq!(
        run(&mut mcp, context).await["correlation"]["context"]["focus"]["row"],
        0
    );
    println!("trawl-correlate sightings found 14 matches, context read row 0");

    let calls = examples(&api, "trawl-compare").await;
    let [compare] = calls.as_slice() else {
        panic!("expected a comparison")
    };
    let comparison = run(&mut mcp, compare).await;
    let facts = &comparison["correlation"]["compare"];
    assert_eq!(facts["rows_ranked"], 1);
    assert!(
        facts["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "retention_reach"
                && w["message"].as_str().unwrap().contains("baseline"))
    );
    println!("trawl-compare one ranked group, baseline retention_reach warning");

    investigate(&mut mcp, &api, &server.client(&other)).await;
    mcp.finish().await.assert_clean("examples");
    server.stop().await;
}

const KNOWN: &str = "skill://trawl-environment/SKILL.md";

async fn skill_by_uri(
    mcp: &mut impl Session,
    proxy: &Proxy,
    method: &str,
    uri: &str,
    expected_paths: &[&str],
) -> Value {
    let before = proxy.paths().len();
    let reply = mcp.request(method, json!({"uri": uri})).await;
    // Stateless HTTP checks the caller even when the URI is rejected locally.
    let paths: Vec<_> = proxy
        .paths()
        .into_iter()
        .skip(before)
        .filter(|path| path != "/api/v1/whoami")
        .collect();
    assert_eq!(paths, expected_paths, "{:?} {method} {uri}", mcp.era());
    reply
}

async fn direct_reads(mcp: &mut impl Session, proxy: &Proxy) {
    mcp.open().await;
    let read = skill_by_uri(mcp, proxy, "resources/read", KNOWN, &[ENVIRONMENT_FILE]).await;
    assert_eq!(read["result"]["contents"][0]["uri"], KNOWN, "{read}");
    let got = skill_by_uri(mcp, proxy, "skills/get", KNOWN, &[CATALOG]).await;
    let skill = &got["result"]["skill"];
    assert_eq!(skill["uri"], KNOWN, "{got}");
    let list = mcp.request("skills/list", json!({})).await;
    let skills = list["result"]["skills"].as_array().unwrap();
    assert!(skills.contains(skill), "{list}");

    let dsl = mcp.request("resources/list", json!({})).await;
    let uris = dsl["result"]["resources"].as_array().unwrap();
    assert!(!uris.is_empty());
    assert!(
        uris.iter()
            .all(|r| r["uri"].as_str().unwrap().starts_with("trawl://dsl/"))
    );
    let section = mcp
        .request("resources/read", json!({"uri": uris[0]["uri"]}))
        .await;
    assert!(section["result"]["contents"][0]["text"].is_string());
    for uri in ["trawl://dsl", "trawl://dsl/nope", "trawl://other/overview"] {
        let reply = mcp.request("resources/read", json!({"uri":uri})).await;
        let missing = match mcp.era() {
            Era::Initialize => -32002,
            Era::Discover => -32602,
        };
        assert_eq!(reply["error"]["code"], missing, "{uri}: {reply}");
        assert_eq!(
            reply["error"]["message"],
            "no such resource; resources/list names the trawl://dsl/ sections",
            "{uri}: {reply}"
        );
    }
    mcp.list_tools().await;
    for (method, lookup) in [("resources/read", UNLISTED_FILE), ("skills/get", CATALOG)] {
        let missing = match (mcp.era(), method) {
            (Era::Initialize, "resources/read") => -32002,
            _ => -32602,
        };
        // Only trawld knows whether a syntactically valid name is published.
        let unknown =
            skill_by_uri(mcp, proxy, method, "skill://unlisted/SKILL.md", &[lookup]).await;
        assert!(unknown.get("result").is_none(), "{unknown}");
        assert_eq!(unknown["error"]["code"], missing, "{method}: {unknown}");
        for uri in [
            "skill://TRAWL-search/SKILL.md",
            "skill://trawl-search/skill.md",
            "skill://trawl-search/../trawl-search/SKILL.md",
            "skill://trawl-search%2f../SKILL.md",
            "skill://trawl-search/SKILL.md#fragment",
            "skill://trawl-search/SKILL.md?version=2",
            "skill://trawl-search/SKILL.md/",
            "file:///trawl-search/SKILL.md",
            "skill://trawl-environment/../SKILL.md",
            "skill://trawl-environment%2F/SKILL.md",
            "skill://trawl-environment/SKILL.md?copy=1",
        ] {
            let reply = skill_by_uri(mcp, proxy, method, uri, &[]).await;
            assert!(reply.get("result").is_none(), "{reply}");
            assert_eq!(reply["error"]["code"], missing, "{method} {uri}: {reply}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn both_eras_check_the_grant_again_on_every_read() {
    let server = Server::start(false).await;
    let proxy = Proxy::start(&server).await;
    let web = WebMcp::start_at(&proxy.url, &proxy.cert_path, TOOL_TIMEOUT_SECS).await;
    // Known read and get, list, then unlisted read and get.
    let granted = [ENVIRONMENT_FILE, CATALOG, CATALOG, UNLISTED_FILE, CATALOG];
    let mut expected = Vec::new();
    for era in Era::ALL {
        let role = format!("catalog-{}", era.version());
        let token = server.mint(&role, &["validate"]).await;
        let api = server.client(&token);
        let prefix = api.whoami().await.unwrap().prefix;
        let home = home_at(&proxy.url, &proxy.cert_path, &token);
        let mut stdio = Mcp::spawn(home.path(), era);
        let mut http = HttpMcp::new(&web, &token, era);
        direct_reads(&mut stdio, &proxy).await;
        expected.extend(granted);
        direct_reads(&mut http, &proxy).await;
        expected.extend(granted);
        server.unassign(&prefix, &role).await;

        assert!(matches!(
            api.skill_file("trawl-environment").await,
            Err(trawl_client::ClientError::Server { status: 403, .. })
        ));
        assert!(matches!(
            api.skill_catalog().await,
            Err(trawl_client::ClientError::Server { status: 403, .. })
        ));
        for method in ["skills/list", "skills/get", "resources/read"] {
            let mut params = if method == "skills/list" {
                json!({})
            } else {
                json!({"uri":KNOWN})
            };
            let denied = stdio.request(method, params.clone()).await;
            assert!(denied["error"].is_object() && denied.get("result").is_none());
            if let Some(meta) = era.meta() {
                params["_meta"] = meta;
            }
            let msg = json!({"jsonrpc":"2.0","id":99,"method":method,"params":params});
            let denied = http.post(&msg).send().await.unwrap();
            assert_eq!(denied.status(), 401);
            assert!(denied.bytes().await.unwrap().is_empty());
        }
        // Only stdio reaches the skills routes after revocation. HTTP stops at whoami.
        expected.extend([CATALOG, CATALOG, ENVIRONMENT_FILE]);
        let finished = stdio.finish().await;
        finished.assert_clean("revoked");
        assert!(
            !finished.stderr.contains("skill://"),
            "{era:?}: logged a rejected skill URI"
        );
    }
    drop(web);
    server.stop().await;
    assert_eq!(skill_paths(&proxy), expected);
}

fn pinned_http(server: &Server) -> reqwest::Client {
    let pem = std::fs::read(&server.cert_path).unwrap();
    reqwest::Client::builder()
        .tls_certs_only(reqwest::Certificate::from_pem_bundle(&pem).unwrap())
        .no_proxy()
        .build()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn api_returns_only_metadata_in_the_catalog_and_requires_an_exact_name() {
    let server = Server::start(false).await;
    let http = pinned_http(&server);
    let root = format!("{}/api/v1/skills", server.url);
    let fetch = |suffix: &str| {
        http.get(format!("{root}{suffix}"))
            .bearer_auth(&server.ingest_token)
    };
    for suffix in ["", "/trawl-environment"] {
        let denied = http.get(format!("{root}{suffix}")).send().await.unwrap();
        assert_eq!(denied.status(), 401);
        let response = fetch(suffix).send().await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["cache-control"], "private, no-store");
        let body: Value = response.json().await.unwrap();
        if suffix.is_empty() {
            let catalog = server
                .client(&server.ingest_token)
                .skill_catalog()
                .await
                .unwrap();
            assert_eq!(body, json!(catalog));
        } else {
            assert!(
                body["text"]
                    .as_str()
                    .unwrap()
                    .starts_with("---\nname: trawl-environment\n")
            );
        }
    }
    for path in [
        "/unknown",
        "/TRAWL-environment",
        "/%74rawl-environment",
        "/trawl-environment%2F..",
    ] {
        let response = fetch(path).send().await.unwrap();
        assert_eq!(response.status(), 404, "{path}");
        assert!(
            response
                .json::<Value>()
                .await
                .unwrap()
                .get("text")
                .is_none()
        );
    }
    server.stop().await;
}

const COMPARE: &str = "skill://trawl-compare/SKILL.md";
const SENTINEL: &str = "zqlocalguidance5298";
const FIRST: &str = "During backups compare with yesterday — zqlocalguidance5298 A.";
const SECOND: &str = "During backups compare with yesterday — zqlocalguidance5298 B.";

async fn publish(server: &Server, publisher: &str, revision: u64, guidance: &str) -> SkillPreview {
    let http = pinned_http(server);
    let post = |action| {
        http.post(format!("{}/api/v1/skill-publications/{action}", server.url))
            .bearer_auth(publisher)
    };
    let draft = SkillDraft {
        name: "trawl-compare".into(),
        operation: if guidance.is_empty() {
            SkillOperation::Reset
        } else {
            SkillOperation::Publish
        },
        expected_revision: revision,
        guidance: guidance.into(),
    };
    let preview: SkillPreview = post("preview")
        .json(&draft)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let committed: SkillPublication = post("commit")
        .json(&SkillCommit {
            draft,
            preview_id: preview.preview_id.clone(),
            proof: preview.proof.clone(),
        })
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(committed.revision, revision + 1);
    assert_eq!(committed.last_change.unwrap().digest, preview.digest);
    if !guidance.is_empty() {
        assert_eq!(preview.text.matches(guidance).count(), 1);
    }
    preview
}

/// Compare complete results so extra metadata also breaks a defaults-only read.
#[derive(Debug, PartialEq)]
struct View {
    read: Value,
    get: Value,
    list: Value,
}

impl View {
    fn file(&self) -> &Value {
        &self.get["skill"]["resources"][0]
    }

    fn text(&self) -> &str {
        self.read["contents"][0]["text"].as_str().unwrap()
    }

    async fn fetch(mcp: &mut impl Session) -> Self {
        let read = mcp.request("resources/read", json!({"uri":COMPARE})).await["result"].take();
        Self::verify_manifest(mcp, read).await
    }

    async fn verify_manifest(mcp: &mut impl Session, read: Value) -> Self {
        let get = mcp.request("skills/get", json!({"uri":COMPARE})).await["result"].take();
        let list = mcp.request("skills/list", json!({})).await["result"].take();
        for result in [&read, &get, &list] {
            check_hints(result);
        }
        let skills = list["skills"].as_array().unwrap();
        assert_eq!(skills.len(), NAMES.len());
        assert!(skills.contains(&get["skill"]));
        assert_eq!(get["skill"]["uri"], COMPARE);
        assert_eq!(read["contents"][0]["uri"], COMPARE);
        let view = Self { read, get, list };
        assert!(verify(view.file(), view.text().as_bytes()));
        view
    }
}

async fn refresh(mcp: &mut impl Session, previous: &View, preview: &SkillPreview) -> View {
    // The URI is already known. Reject these bytes under the old manifest
    // before asking for a new one.
    let read = mcp.request("resources/read", json!({"uri":COMPARE})).await["result"].take();
    let text = read["contents"][0]["text"].as_str().unwrap();
    assert!(!verify(previous.file(), text.as_bytes()));
    assert_eq!(text, preview.text);
    let current = View::verify_manifest(mcp, read).await;
    assert_eq!(current.file()["digest"], preview.digest);
    current
}

async fn unavailable(mcp: &mut impl Session) {
    for (method, params) in [
        ("resources/read", json!({"uri":COMPARE})),
        ("skills/get", json!({"uri":COMPARE})),
        ("skills/list", json!({})),
    ] {
        let failed = mcp.request(method, params).await;
        assert!(failed.get("result").is_none());
        assert_eq!(failed["error"]["code"], -32603);
        assert!(!failed.to_string().contains(SENTINEL));
    }
}

/// Compare every raw API body too. The typed MCP backend could silently
/// discard a leaked field before the protocol client ever saw it.
async fn delivery(server: &Server, token: &str) -> Vec<Value> {
    let http = pinned_http(server);
    let mut bodies = Vec::new();
    for path in
        std::iter::once(CATALOG.to_owned()).chain(NAMES.iter().map(|n| format!("{CATALOG}/{n}")))
    {
        let response = http
            .get(format!("{}{path}", server.url))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert_eq!(response.headers()["cache-control"], "private, no-store");
        bodies.push(response.json().await.unwrap());
    }
    bodies
}

#[tokio::test(flavor = "multi_thread")]
async fn published_skills_survive_restart_and_follow_each_callers_current_grants() {
    let server = Server::start(false).await;
    let publisher = server.mint("publisher", &["skill_write"]).await;
    let reader = server.mint("reader", &["query"]).await;
    let prefix = server.client(&reader).whoami().await.unwrap().prefix;
    server.assign(&prefix, "trawl-ingest").await;
    let defaults = delivery(&server, &publisher).await;
    let bundled = {
        let web = WebMcp::start(&server, TOOL_TIMEOUT_SECS).await;
        View::fetch(&mut HttpMcp::new(&web, &reader, Era::Discover)).await
    };
    assert!(!bundled.text().contains(SENTINEL));
    let first = publish(&server, &publisher, 0, FIRST).await;
    let server = server.restart().await;

    let web = WebMcp::start(&server, TOOL_TIMEOUT_SECS).await;
    let home = home_as(&server, &reader);
    let publisher_home = home_as(&server, &publisher);
    let mut stdio = Mcp::spawn_with_log(home.path(), Era::Discover, "trace");
    let mut limited_stdio = Mcp::spawn(publisher_home.path(), Era::Discover);
    let mut http = HttpMcp::new(&web, &reader, Era::Discover);
    let mut limited_http = HttpMcp::new(&web, &publisher, Era::Discover);
    stdio.open().await;
    limited_stdio.open().await;

    let original = refresh(&mut stdio, &bundled, &first).await;
    assert_eq!(View::fetch(&mut limited_stdio).await, bundled);
    assert_eq!(refresh(&mut http, &bundled, &first).await, original);
    assert_eq!(View::fetch(&mut limited_http).await, bundled);

    assert_eq!(delivery(&server, &publisher).await, defaults);

    // Same byte count: only checking the digest can reject the stale manifest.
    let second = publish(&server, &publisher, 1, SECOND).await;
    assert_eq!(first.text.len(), second.text.len());
    let changed = refresh(&mut http, &original, &second).await;
    assert_eq!(View::fetch(&mut limited_http).await, bundled);
    assert_eq!(refresh(&mut stdio, &original, &second).await, changed);
    assert_eq!(View::fetch(&mut limited_stdio).await, bundled);

    server.unassign(&prefix, "reader").await;
    assert_eq!(View::fetch(&mut stdio).await, bundled);
    assert_eq!(View::fetch(&mut http).await, bundled);
    assert_eq!(delivery(&server, &reader).await, defaults);
    server.assign(&prefix, "reader").await;
    assert_eq!(View::fetch(&mut http).await, changed);
    assert_eq!(View::fetch(&mut stdio).await, changed);

    let reset = publish(&server, &publisher, 2, "").await;
    assert_eq!(refresh(&mut stdio, &changed, &reset).await, bundled);
    assert_eq!(refresh(&mut http, &changed, &reset).await, bundled);

    server.close_app_pool().await;
    unavailable(&mut stdio).await;
    assert_eq!(View::fetch(&mut limited_stdio).await, bundled);
    unavailable(&mut http).await;
    assert_eq!(View::fetch(&mut limited_http).await, bundled);
    let finished = stdio.finish().await;
    finished.assert_clean("published skills");
    assert!(finished.stderr.contains("starting MCP stdio transport"));
    assert!(finished.lines.iter().any(|line| line.contains(SENTINEL)));
    assert!(!finished.stderr.to_lowercase().contains(SENTINEL));
    limited_stdio.finish().await.assert_clean("bundled skills");
    drop(web);
    server.stop().await;
}

#[path = "skills/custom.rs"]
mod custom;
