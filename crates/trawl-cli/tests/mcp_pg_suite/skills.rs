// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Verify the JSON-RPC replies as an independent client, including a
//! same-length corrupt file. Print only the public protocol and manifest.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use trawl_api::skills::{SKILL_MAX_BYTES, SkillManifest};
use trawl_client::HttpClient;

use crate::common::Server;
use crate::common::mcp::{Era, Mcp, Session, home_at};
use crate::web_mcp::{HttpMcp, Proxy, TOOL_TIMEOUT_SECS, WebMcp};

const NAMES: &[&str] = &["trawl-environment"];

fn verify(resource: &Value, bytes: &[u8]) -> bool {
    resource["size"] == bytes.len()
        && resource["digest"] == format!("sha256:{:x}", Sha256::digest(bytes))
}

fn check_hints(result: &Value) {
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
    let read = mcp.request("resources/read", json!({"uri":uri})).await;
    check_hints(&read["result"]);
    let text = api.skill_file(name).await.unwrap().text;
    assert_eq!(
        read["result"]["contents"],
        json!([{
            "uri":uri, "mimeType":"text/markdown", "text":text
        }])
    );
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
        assert_eq!(paths, ["/api/v1/skills"]);
    } else {
        assert_eq!(paths, ["/api/v1/whoami", "/api/v1/skills"]);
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
    let mut stdio = Mcp::spawn(home.path(), Era::Discover);
    verify_catalog("stdio", &mut stdio, &api, &proxy).await;
    stdio.finish().await.assert_clean("skills");

    let web = WebMcp::start_at(&proxy.url, &proxy.cert_path, TOOL_TIMEOUT_SECS).await;
    let mut http = HttpMcp::new(&web, token, Era::Discover);
    verify_catalog("HTTP", &mut http, &api, &proxy).await;
    server.stop().await;
}
