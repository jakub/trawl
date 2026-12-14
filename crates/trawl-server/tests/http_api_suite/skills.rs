// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Publication through the authenticated HTTPS router and both real databases.

use fleet_auth::{KeyStore, PrincipalKind};
use reqwest::{Client, Response, StatusCode};
use serde_json::{Value, json};
use trawl_api::skills::GUIDANCE_MAX_BYTES;

use crate::common::{TestServer, app_pool, harness_client_builder, mint_key, roles, setup};

const ROOT: &str = "/api/v1/skill-publications";
const NAME: &str = "trawl-compare";

struct Api {
    server: TestServer,
    client: Client,
    publisher: String,
}

impl Api {
    async fn start() -> Self {
        let server = setup().await;
        let key = mint_key(&server.fleet_pool, "publisher", &["skill_write"]).await;
        Self {
            server,
            client: harness_client_builder().build().unwrap(),
            publisher: key.token,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{ROOT}{path}", self.server.url)
    }

    async fn post(&self, path: &str, token: &str, body: &Value) -> Response {
        self.client
            .post(self.url(path))
            .bearer_auth(token)
            .json(body)
            .send()
            .await
            .unwrap()
    }

    async fn get(&self, path: &str, token: &str) -> Response {
        self.client
            .get(self.url(path))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
    }

    async fn current(&self) -> Value {
        let catalog = success(self.get("", &self.publisher).await).await;
        let skills = catalog["skills"].as_array().unwrap();
        assert_eq!(skills.len(), 5);
        skills.iter().find(|p| p["name"] == NAME).unwrap().clone()
    }

    async fn prepare(&self, token: &str, revision: u64, text: &str) -> Value {
        let draft = draft(revision, text);
        let preview = success(self.post("/preview", token, &draft).await).await;
        let current = self.current().await;
        let mut exact = current["bundled"].as_str().unwrap().to_owned();
        if !text.is_empty() {
            exact.push_str("\n## Local guidance\n\n");
            exact.push_str(text);
        }
        assert_eq!(preview["text"], exact);
        json!({"draft":draft, "preview_id":preview["preview_id"], "proof":preview["proof"]})
    }

    async fn commit(&self, request: &Value) -> Response {
        self.post("/commit", &self.publisher, request).await
    }

    async fn race(&self, a: &Value, b: &Value) -> Value {
        let (first, second) = tokio::join!(self.commit(a), self.commit(b));
        let (winner, loser) = if first.status().is_success() {
            (first, second)
        } else {
            (second, first)
        };
        conflict(loser).await;
        success(winner).await
    }
}

fn draft(revision: u64, text: &str) -> Value {
    let operation = if text.is_empty() { "reset" } else { "publish" };
    json!({"name":NAME, "operation":operation, "expected_revision":revision, "guidance":text})
}

async fn success(response: Response) -> Value {
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "private, no-store");
    response.json().await.unwrap()
}

async fn conflict(response: Response) {
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(
        response.json::<Value>().await.unwrap()["error"]["code"],
        "skill_conflict"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn only_explicit_publishers_can_read_or_write_even_with_bad_inputs() {
    let api = Api::start().await;
    let s = &api.server;
    let query = mint_key(&s.fleet_pool, "query-only", &["query"]).await;
    let manage = mint_key(&s.fleet_pool, "manage-only", &["server_manage"]).await;
    for token in [
        &query.token,
        &manage.token,
        &s.admin_token,
        &s.coastwatch_only_token,
    ] {
        for path in ["", "/unknown/not-a-number"] {
            assert_eq!(api.get(path, token).await.status(), StatusCode::FORBIDDEN);
        }
        for path in ["/preview", "/commit"] {
            let r = api
                .client
                .post(api.url(path))
                .bearer_auth(token)
                .header("content-type", "application/json")
                .body("{")
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::FORBIDDEN);
        }
    }
    assert_eq!(
        api.client.get(api.url("")).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let store = KeyStore::from_pool(s.fleet_pool.clone());
    let key = store
        .create_key(
            "publisher-human",
            PrincipalKind::Human,
            &roles(&["role-publisher"]),
            None,
        )
        .await
        .unwrap();
    let token = key.plaintext_token.as_str();
    let request = api.prepare(token, 0, "human").await;
    conflict(api.commit(&request).await).await; // another publisher cannot use this preview
    let published = success(api.post("/commit", token, &request).await).await;
    assert_eq!(published["last_change"]["actor"]["prefix"], key.info.prefix);
    let reset = api.prepare(token, 1, "").await;
    store
        .assign_role(&key.info.prefix, "trawl-reader")
        .await
        .unwrap();
    store
        .unassign_role(&key.info.prefix, "role-publisher")
        .await
        .unwrap();
    assert_eq!(
        api.post("/commit", token, &reset).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(api.get("", token).await.status(), StatusCode::FORBIDDEN);
    assert_eq!(api.current().await, published);
}

#[tokio::test(flavor = "multi_thread")]
async fn racing_publish_and_reset_keep_one_receipt_per_revision_even_after_lost_reply() {
    let api = Api::start().await;
    let before = api.current().await;
    let a = api.prepare(&api.publisher, 0, "first").await;
    let b = api.prepare(&api.publisher, 0, "second").await;
    assert_eq!(before, api.current().await);
    assert_eq!(before["revision"], 0);
    let one = api.race(&a, &b).await;
    assert_eq!(one["revision"], 1);
    assert_eq!(api.current().await, one);
    conflict(api.post("/preview", &api.publisher, &a["draft"]).await).await;
    let edit = api.prepare(&api.publisher, 1, "second race").await;
    let reset = api.prepare(&api.publisher, 1, "").await;
    let two = api.race(&edit, &reset).await;
    assert_eq!(two["revision"], 2);
    assert_eq!(api.current().await, two);

    let lost = api.prepare(&api.publisher, 2, "lost reply").await;
    drop(api.commit(&lost).await);
    let next = api.prepare(&api.publisher, 3, "").await;
    let cleared = success(api.commit(&next).await).await;
    assert_eq!(cleared["revision"], 4);
    assert_eq!(cleared["guidance"], "");
    assert_eq!(cleared["bundled"], before["bundled"]);
    let receipt = success(api.get(&format!("/{NAME}/3"), &api.publisher).await).await;
    assert_eq!(receipt["preview_id"], lost["preview_id"]);
    assert_eq!(receipt["actor"]["name"], "publisher");
    assert_eq!(receipt["operation"], "publish");
    assert_eq!(receipt["revision"], 3);
    conflict(api.commit(&lost).await).await;
    conflict(api.commit(&a).await).await;
    let pool = app_pool(&api.server.app_db_url).await;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM skill_changes")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unused_preview_cannot_be_retargeted_to_the_current_revision() {
    let api = Api::start().await;
    let mut unused = api.prepare(&api.publisher, 0, "original draft").await;
    let other = api.prepare(&api.publisher, 0, "another edit").await;
    let published = success(api.commit(&other).await).await;
    assert_eq!(published["revision"], 1);

    // Storage would accept revision 1. Only the proof binds the draft to revision 0.
    unused["draft"]["expected_revision"] = json!(1);
    conflict(api.commit(&unused).await).await;
    assert_eq!(api.current().await, published);
    assert_eq!(
        api.get(&format!("/{NAME}/2"), &api.publisher)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );

    let fresh = api.prepare(&api.publisher, 1, "original draft").await;
    assert_eq!(fresh["draft"], unused["draft"]);
    let saved = success(api.commit(&fresh).await).await;
    assert_eq!(saved["revision"], 2);
    assert_eq!(saved["guidance"], "original draft");
    assert_eq!(saved["last_change"]["preview_id"], fresh["preview_id"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn invalid_guidance_or_changed_preview_and_failed_audit_never_write() {
    let api = Api::start().await;
    let before = api.current().await;
    let limit = "é".repeat(GUIDANCE_MAX_BYTES / 2);
    let request = api.prepare(&api.publisher, 0, &limit).await;
    let invalid = [
        draft(0, &(limit + "a")),
        draft(0, " \t"),
        draft(0, "a\0b"),
        json!({"name":NAME, "operation":"reset", "expected_revision":0,"guidance":"surprise"}),
        json!({"name":NAME, "operation":"publish", "expected_revision":0,"guidance":""}),
        json!({"name":NAME, "operation":"body-sentinel", "expected_revision":0,"guidance":"x"}),
    ];
    for bad in invalid {
        let mut changed = request.clone();
        changed["draft"] = bad.clone();
        for response in [
            api.post("/preview", &api.publisher, &bad).await,
            api.commit(&changed).await,
        ] {
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert!(!response.text().await.unwrap().contains("body-sentinel"));
        }
    }
    for (pointer, value) in [
        ("/draft", draft(0, "")),
        ("/draft/guidance", json!("changed")),
        ("/draft/name", json!("trawl-search")),
        ("/proof", json!("00")),
        ("/preview_id", json!("different")),
    ] {
        let mut tampered = request.clone();
        *tampered.pointer_mut(pointer).unwrap() = value;
        conflict(api.commit(&tampered).await).await;
    }
    assert_eq!(api.current().await, before);
    let pool = app_pool(&api.server.app_db_url).await;
    sqlx::query("ALTER TABLE skill_changes ADD CONSTRAINT reject_audit CHECK (false)")
        .execute(&pool)
        .await
        .unwrap();
    assert!(api.commit(&request).await.status().is_server_error());
    assert_eq!(api.current().await, before);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM skill_guidance")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    sqlx::query("ALTER TABLE skill_changes DROP CONSTRAINT reject_audit")
        .execute(&pool)
        .await
        .unwrap();
    let published = success(api.commit(&request).await).await;
    assert_eq!(published["guidance"], request["draft"]["guidance"]);
    assert_eq!(published["revision"], 1);
}
