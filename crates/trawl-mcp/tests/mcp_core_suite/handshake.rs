// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Wire-level checks with an unreachable daemon or a recording backend.

use std::sync::Arc;

use rmcp::{ServerHandler, ServiceExt};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines};
use trawl_api::skills::{SkillCatalog, SkillFile, SkillManifest};
use trawl_api::zone::DisplayZone;
use trawl_client::HttpClient;
use trawl_mcp::TrawlServer;

use crate::support::{Fake, ok};

pub(super) struct Client {
    writer: tokio::io::WriteHalf<DuplexStream>,
    lines: Lines<BufReader<tokio::io::ReadHalf<DuplexStream>>>,
}

impl Client {
    async fn send(&mut self, frame: Value) {
        let mut line = serde_json::to_vec(&frame).unwrap();
        line.push(b'\n');
        self.writer.write_all(&line).await.unwrap();
        self.writer.flush().await.unwrap();
    }

    async fn receive(&mut self) -> Value {
        let line = self
            .lines
            .next_line()
            .await
            .unwrap()
            .expect("a response frame");
        serde_json::from_str(&line).expect("every line is one JSON-RPC frame")
    }

    pub(super) async fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        let response = self.receive().await;
        assert_eq!(response["id"], json!(id), "{response}");
        response
    }
}

pub(super) async fn start() -> Client {
    let backend = HttpClient::new("http://127.0.0.1:9", "unused").unwrap();
    start_with(TrawlServer::new(backend, DisplayZone::Utc)).await
}

async fn start_with(handler: impl ServerHandler + 'static) -> Client {
    let (client, server) = tokio::io::duplex(1 << 20);
    let (read, write) = tokio::io::split(server);
    tokio::spawn(async move {
        let running = handler.serve((read, write)).await.unwrap();
        running.waiting().await.unwrap();
    });
    let (read, writer) = tokio::io::split(client);
    let mut client = Client {
        writer,
        lines: BufReader::new(read).lines(),
    };
    let init = client
        .request(
            1,
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "handshake-test", "version": "0"}
            }),
        )
        .await;
    let result = &init["result"];
    assert_eq!(result["protocolVersion"], json!("2025-11-25"), "{init}");
    assert_eq!(result["serverInfo"]["name"], json!("trawl"));
    assert!(result["capabilities"]["tools"].is_object(), "{init}");
    assert!(result["instructions"].as_str().unwrap().contains("orient"));
    client
        .send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
        .await;
    client
}

#[tokio::test]
async fn tools_list_sends_the_fixed_table_with_private_cache_hints() {
    let mut client = start().await;
    let response = client.request(2, "tools/list", json!({})).await;
    let result = &response["result"];
    let names: Vec<_> = result["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        names,
        [
            "orient",
            "search",
            "read",
            "context",
            "sightings",
            "compare",
            "fields",
            "investigation"
        ]
    );
    assert_eq!(result["cacheScope"], json!("private"));
    assert_eq!(result["ttlMs"], json!(trawl_mcp::server::TOOLS_TTL_MS));
    assert_eq!(
        result["tools"][1]["annotations"]["readOnlyHint"],
        json!(false)
    );
    assert_eq!(
        result["tools"][0]["annotations"]["readOnlyHint"],
        json!(true)
    );
    assert!(result["tools"][1]["outputSchema"].is_object());
    // search and the three correlation reads attach to an investigation.
    for index in [1, 3, 4, 5] {
        let tool = &result["tools"][index];
        for property in ["investigation", "purpose"] {
            assert!(
                tool["inputSchema"]["properties"][property].is_object(),
                "{} has no {property}: {tool}",
                tool["name"]
            );
        }
    }
}

#[tokio::test]
async fn a_known_tool_answers_a_tool_error_and_an_unknown_one_a_protocol_error() {
    let mut client = start().await;
    let stub = client
        .request(2, "tools/call", json!({"name": "orient", "arguments": {}}))
        .await;
    assert_eq!(stub["result"]["isError"], json!(true), "{stub}");

    let bad = client
        .request(
            3,
            "tools/call",
            json!({"name": "search", "arguments": {"mode": "run"}}),
        )
        .await;
    assert_eq!(bad["result"]["isError"], json!(true), "{bad}");
    let text = bad["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.starts_with(&format!(
            "{}\ninvalid arguments for search",
            crate::support::NOTICE
        )),
        "{text}"
    );

    let unknown = client
        .request(
            4,
            "tools/call",
            json!({"name": "ask_trawl", "arguments": {}}),
        )
        .await;
    assert_eq!(unknown["error"]["code"], json!(-32602), "{unknown}");
}

#[tokio::test]
async fn the_dsl_reference_lists_and_reads_as_markdown_sections() {
    let mut client = start().await;
    let listed = client.request(2, "resources/list", json!({})).await;
    let resources = listed["result"]["resources"].as_array().unwrap();
    assert_eq!(
        resources[0]["uri"],
        json!("trawl://dsl/overview"),
        "{listed}"
    );
    assert!(
        resources
            .iter()
            .all(|r| r["mimeType"] == json!("text/markdown"))
    );
    let uris: Vec<_> = resources
        .iter()
        .map(|r| r["uri"].as_str().unwrap())
        .collect();
    assert!(uris.contains(&"trawl://dsl/search-stage"), "{uris:?}");

    let read = client
        .request(3, "resources/read", json!({"uri": "trawl://dsl/examples"}))
        .await;
    let contents = &read["result"]["contents"][0];
    assert_eq!(contents["uri"], json!("trawl://dsl/examples"), "{read}");
    assert!(
        contents["text"]
            .as_str()
            .unwrap()
            .starts_with("## Examples")
    );

    let missing = client
        .request(4, "resources/read", json!({"uri": "trawl://dsl/nope"}))
        .await;
    assert_eq!(missing["error"]["code"], -32002, "{missing}");
    assert_eq!(
        missing["error"]["message"],
        "no such resource; resources/list names the trawl://dsl/ sections"
    );
}

#[tokio::test]
async fn skills_reject_aliases_before_any_backend_call() {
    let text = "---\nname: trawl-search\ndescription: Search events.\n---\n\nCall orient first.\n";
    let backend = Fake {
        skill_file: ok(SkillFile { text: text.into() }),
        skill_catalog: ok(SkillCatalog {
            skills: vec![SkillManifest {
                name: "trawl-search".into(),
                description: "Search events.".into(),
                digest: rmcp::model::sha256_digest(text.as_bytes()),
                size: text.len() as u64,
            }],
        }),
        ..Fake::default()
    };
    let server = Arc::new(TrawlServer::new(backend, DisplayZone::Utc));
    let mut client = start_with(Arc::clone(&server)).await;
    for uri in [
        "skill://TRAWL-search/SKILL.md",
        "skill://trawl-search/skill.md",
        "skill://trawl-search/../trawl-search/SKILL.md",
        "skill://trawl-search%2f../SKILL.md",
        "skill://trawl-search/SKILL.md#fragment",
        "skill://trawl-search/SKILL.md?version=2",
        "skill://trawl-search/SKILL.md/",
        "file:///trawl-search/SKILL.md",
    ] {
        let read = client
            .request(2, "resources/read", json!({"uri":uri}))
            .await;
        assert_eq!(read["error"]["code"], -32002, "{uri}: {read}");
        let get = client.request(3, "skills/get", json!({"uri":uri})).await;
        assert_eq!(get["error"]["code"], -32602, "{uri}: {get}");
        let calls = server.backend().calls();
        assert!(calls.is_empty(), "{uri}: {calls:?}");
    }

    let uri = "skill://trawl-search/SKILL.md";
    let read = client
        .request(4, "resources/read", json!({"uri":uri}))
        .await;
    assert_eq!(read["result"]["contents"][0]["text"], text, "{read}");
    assert_eq!(server.backend().calls(), ["skill_file trawl-search"]);
    let get = client.request(5, "skills/get", json!({"uri":uri})).await;
    assert_eq!(get["result"]["skill"]["uri"], uri, "{get}");
    assert_eq!(
        server.backend().calls(),
        ["skill_file trawl-search", "skill_catalog"]
    );
}

#[tokio::test]
async fn unavailable_skills_never_fall_back_to_a_local_copy() {
    let mut client = start().await;
    let uri = json!({"uri":"skill://trawl-search/SKILL.md"});
    for (method, params) in [
        ("skills/list", json!({})),
        ("skills/get", uri.clone()),
        ("resources/read", uri),
    ] {
        let failed = client.request(4, method, params).await;
        assert_eq!(failed["error"]["code"], -32603, "{failed}");
        assert!(failed.get("result").is_none());
    }
    let dsl = client
        .request(5, "resources/read", json!({"uri":"trawl://dsl/overview"}))
        .await;
    assert!(dsl["result"]["contents"][0]["text"].is_string());
}

/// rmcp switches from JSON to SSE if a handler sends an intermediate
/// message. Offer a progress token on each tool and check the first frame
/// after every call, including the call after the final tool.
#[tokio::test]
async fn no_server_notifications_before_or_between_tool_replies() {
    let mut client = start().await;
    let table = client.request(2, "tools/list", json!({})).await;
    for (index, tool) in table["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        let id = u64::try_from(index).unwrap() + 3;
        let reply = client
            .request(
                id,
                "tools/call",
                json!({
                    "name": tool["name"],
                    "arguments": {},
                    "_meta": { "progressToken": id }
                }),
            )
            .await;
        assert!(reply.get("method").is_none(), "{reply}");
    }
    client.request(100, "ping", json!({})).await;
}
