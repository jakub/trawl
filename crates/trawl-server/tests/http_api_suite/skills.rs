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

fn custom(name: &str, operation: &str, revision: u64) -> Value {
    let mut draft = json!({
        "name":name, "operation":operation, "expected_revision":revision,
        "description":"", "body":""
    });
    if matches!(operation, "create" | "edit") {
        draft["description"] = json!("Use after a failed backup.");
        draft["body"] = json!("# Check last night's results.");
    }
    draft
}

impl Api {
    async fn bulk() -> Self {
        let api = Self::start().await;
        // These fixtures issue two requests per publication in one burst.
        KeyStore::from_pool(api.server.fleet_pool.clone())
            .set_role_rate_rpm("role-publisher", Some(1_000))
            .await
            .unwrap();
        api
    }

    async fn preview_custom(&self, token: &str, draft: &Value) -> (Value, Value) {
        let preview = success(self.post("/custom/preview", token, draft).await).await;
        let commit =
            json!({"draft":draft,"preview_id":preview["preview_id"],"proof":preview["proof"]});
        (preview, commit)
    }

    async fn publish_custom(&self, draft: &Value) -> Value {
        let (_, commit) = self.preview_custom(&self.publisher, draft).await;
        success(self.post("/custom/commit", &self.publisher, &commit).await).await
    }

    async fn custom_get(&self, path: &str) -> Value {
        success(self.get(&format!("/custom{path}"), &self.publisher).await).await
    }

    async fn custom_race(&self, other: &str, a: &Value, b: &Value) -> (Value, Response) {
        let (_, first) = self.preview_custom(&self.publisher, a).await;
        let (_, second) = self.preview_custom(other, b).await;
        let (left, right) = tokio::join!(
            self.post("/custom/commit", &self.publisher, &first),
            self.post("/custom/commit", other, &second)
        );
        let (winner, loser, expected) = if left.status().is_success() {
            (left, right, first)
        } else {
            (right, left, second)
        };
        let saved = success(winner).await;
        assert_eq!(saved["last_change"]["preview_id"], expected["preview_id"]);
        (saved, loser)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn custom_frontmatter_is_two_strings_and_body_is_literal_at_the_byte_limit() {
    use trawl_api::skills::SKILL_MAX_BYTES;
    use yaml_rust2::YamlLoader;

    let api = Api::start().await;
    let mut draft = custom("123", "create", 0);
    let description = "🧭 \"\r\n---\nname: other\nextra: true\\\u{85}\u{2028}\u{2029}\u{7f}\u{1}!";
    let body = "---\nname: new\n---\r\n<script>alert(1)</script>\n{{include: secret}}\n";
    draft["description"] = json!(description);
    draft["body"] = json!(body);
    let (preview, _) = api.preview_custom(&api.publisher, &draft).await;
    let text = preview["text"].as_str().unwrap();
    let (yaml, markdown) = text
        .strip_prefix("---\n")
        .unwrap()
        .split_once("\n---\n\n")
        .unwrap();
    let docs = YamlLoader::load_from_str(yaml).unwrap();
    assert_eq!(docs.len(), 1);
    assert_eq!(docs[0].as_hash().unwrap().len(), 2);
    assert_eq!(docs[0]["name"].as_str(), Some("123"));
    assert_eq!(docs[0]["description"].as_str(), Some(description));
    assert_eq!(markdown, body);
    let full = format!("{body}{}", "a".repeat(SKILL_MAX_BYTES - text.len()));
    draft["body"] = json!(full);
    let (preview, commit) = api.preview_custom(&api.publisher, &draft).await;
    assert_eq!(preview["text"].as_str().unwrap().len(), SKILL_MAX_BYTES);
    draft["body"] = json!(format!("{full}x"));
    let mut over = commit.clone();
    over["draft"] = draft.clone();
    for (path, request) in [("/custom/preview", &draft), ("/custom/commit", &over)] {
        let refusal = api.post(path, &api.publisher, request).await;
        assert_eq!(refusal.status(), StatusCode::BAD_REQUEST);
        assert!(refusal.text().await.unwrap().contains("32768"));
    }
    assert_eq!(api.custom_get("").await["names"], json!([]));
    let saved = success(api.post("/custom/commit", &api.publisher, &commit).await).await;
    assert_eq!(saved["body"], full);
    assert_eq!(saved["last_change"]["digest"], preview["digest"]);
    for name in ["preview", "commit", "custom", "a", &"a".repeat(64)] {
        let mut valid = custom(name, "create", 0);
        valid["description"] = json!("é".repeat(1024));
        let saved = api.publish_custom(&valid).await;
        assert_eq!(api.custom_get(&format!("/{name}")).await, saved);
        assert_eq!(
            api.custom_get(&format!("/{name}/1")).await,
            saved["last_change"]
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn custom_validation_proof_and_bundled_routes_cannot_write_other_records() {
    let api = Api::start().await;
    let good = custom("check-backups", "create", 0);
    let (_, request) = api.preview_custom(&api.publisher, &good).await;
    for name in [
        "",
        "Upper",
        "a--b",
        "-a",
        "a-",
        "a/b",
        "é",
        "a_b",
        "trawl-example",
        "trawl-search",
        &"a".repeat(65),
    ] {
        let bad = custom(name, "create", 0);
        assert_eq!(
            api.post("/custom/preview", &api.publisher, &bad)
                .await
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    for (field, invalid) in [
        ("description", " \n"),
        ("description", &"é".repeat(1025)),
        ("description", "x\0"),
        ("body", " \n"),
        ("body", "x\0"),
        ("operation", "reset"),
        ("rename", "body-sentinel"),
    ] {
        let mut bad = request.clone();
        bad["draft"][field] = json!(invalid);
        for (path, data) in [("/custom/preview", &bad["draft"]), ("/custom/commit", &bad)] {
            let response = api.post(path, &api.publisher, data).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert!(!response.text().await.unwrap().contains("body-sentinel"));
        }
    }
    for pointer in [
        "/draft/name",
        "/draft/description",
        "/draft/body",
        "/preview_id",
        "/proof",
    ] {
        let mut bad = request.clone();
        *bad.pointer_mut(pointer).unwrap() = json!("other");
        conflict(api.post("/custom/commit", &api.publisher, &bad).await).await;
    }
    assert_eq!(api.custom_get("").await["names"], json!([]));
    let saved = success(api.post("/custom/commit", &api.publisher, &request).await).await;
    let mut reset = draft(1, "");
    reset["name"] = good["name"].clone();
    assert_eq!(
        api.post("/preview", &api.publisher, &reset).await.status(),
        StatusCode::NOT_FOUND
    );
    let mut bundled = api.prepare(&api.publisher, 0, "add").await;
    bundled["draft"]["name"] = good["name"].clone();
    assert_eq!(api.commit(&bundled).await.status(), StatusCode::NOT_FOUND);
    let mut retire = custom("check-backups", "retire", 1);
    retire["body"] = json!("different");
    assert_eq!(
        api.post("/custom/preview", &api.publisher, &retire)
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(api.custom_get("/check-backups").await, saved);
}

#[tokio::test(flavor = "multi_thread")]
async fn custom_name_and_revision_races_have_one_winner_and_lost_replies_have_receipts() {
    let api = Api::start().await;
    let other = mint_key(&api.server.fleet_pool, "second", &["skill_write"]).await;
    let first = custom("check", "create", 0);
    let mut second = first.clone();
    second["body"] = json!("winner two");
    let (one, lost) = api.custom_race(&other.token, &first, &second).await;
    conflict(lost).await;
    assert_eq!(one["revision"], 1);
    let expected = if one["body"] == second["body"] {
        "second"
    } else {
        "publisher"
    };
    assert_eq!(one["last_change"]["actor"]["name"], expected);

    let mut edit = custom("check", "edit", 1);
    edit["body"] = json!("revision two");
    let retire = custom("check", "retire", 1);
    let (_, stale) = api.preview_custom(&api.publisher, &edit).await;
    let (two, lost) = api.custom_race(&other.token, &edit, &retire).await;
    conflict(lost).await;
    assert_eq!(two["revision"], 2);
    let retired = if two["retired"] == true {
        assert_eq!(two["body"], one["body"]);
        two
    } else {
        assert_eq!(two["body"], edit["body"]);
        api.publish_custom(&custom("check", "retire", 2)).await
    };
    let revision = retired["revision"].as_u64().unwrap();
    conflict(api.post("/custom/commit", &api.publisher, &stale).await).await;
    for denied in [
        first,
        custom("check", "edit", revision),
        custom("check", "retire", revision),
    ] {
        conflict(api.post("/custom/preview", &api.publisher, &denied).await).await;
    }
    assert_eq!(api.custom_get("/check").await, retired);

    let restore = custom("check", "restore", revision);
    let (_, request) = api.preview_custom(&api.publisher, &restore).await;
    drop(api.post("/custom/commit", &api.publisher, &request).await);
    let later = api
        .publish_custom(&custom("check", "edit", revision + 1))
        .await;
    conflict(api.post("/custom/commit", &api.publisher, &request).await).await;
    let change = api.custom_get(&format!("/check/{}", revision + 1)).await;
    assert_eq!(change["preview_id"], request["preview_id"]);
    assert_eq!(change["digest"], retired["last_change"]["digest"]);
    assert_eq!(change["operation"], "restore");
    assert_eq!(change["actor"]["name"], "publisher");
    assert_eq!(api.custom_get("/check").await, later);
    let pool = app_pool(&api.server.app_db_url).await;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM custom_skill_changes")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count.cast_unsigned(), revision + 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn custom_writes_check_current_authority_and_rollback_on_audit_failure() {
    let api = Api::start().await;
    let other = mint_key(&api.server.fleet_pool, "another", &["skill_write"]).await;
    let (_, create) = api
        .preview_custom(&other.token, &custom("custom", "create", 0))
        .await;
    conflict(api.post("/custom/commit", &api.publisher, &create).await).await;
    let saved = success(api.post("/custom/commit", &other.token, &create).await).await;
    assert_eq!(saved["last_change"]["actor"]["prefix"], other.prefix);
    let edit = custom("custom", "edit", 1);
    let (_, old) = api.preview_custom(&other.token, &edit).await;
    let store = KeyStore::from_pool(api.server.fleet_pool.clone());
    store
        .assign_role(&other.prefix, "trawl-reader")
        .await
        .unwrap();
    store
        .unassign_role(&other.prefix, "role-another")
        .await
        .unwrap();
    for token in [
        &other.token,
        &api.server.admin_token,
        &api.server.reader_token,
    ] {
        for path in [
            "/custom?retired=oops",
            "/custom",
            "/custom/custom",
            "/custom/custom/1",
            "/custom/commit",
            "/custom/preview",
        ] {
            assert_eq!(api.get(path, token).await.status(), StatusCode::FORBIDDEN);
        }
        for (path, body) in [
            ("/custom/preview", &edit),
            ("/custom/commit", &old),
            ("/custom/commit", &json!({})),
        ] {
            assert_eq!(
                api.post(path, token, body).await.status(),
                StatusCode::FORBIDDEN
            );
        }
    }
    let pool = app_pool(&api.server.app_db_url).await;
    sqlx::query(
        "ALTER TABLE custom_skill_changes ADD CONSTRAINT fail_audit CHECK (false) NOT VALID",
    )
    .execute(&pool)
    .await
    .unwrap();
    for draft in [
        custom("custom", "retire", 1),
        custom("rollback", "create", 0),
    ] {
        let (_, request) = api.preview_custom(&api.publisher, &draft).await;
        assert!(
            api.post("/custom/commit", &api.publisher, &request)
                .await
                .status()
                .is_server_error()
        );
    }
    assert_eq!(api.custom_get("/custom").await, saved);
    assert_eq!(api.custom_get("").await["names"], json!(["custom"]));
    for path in ["/custom/custom/2", "/custom/rollback", "/custom/rollback/1"] {
        assert_eq!(
            api.get(path, &api.publisher).await.status(),
            StatusCode::NOT_FOUND
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn create_and_restore_compete_for_one_active_slot_and_retirement_frees_it() {
    let api = Box::pin(Api::bulk()).await;
    let other = mint_key(&api.server.fleet_pool, "restore", &["skill_write"]).await;
    api.publish_custom(&custom("retained", "create", 0)).await;
    api.publish_custom(&custom("retained", "retire", 1)).await;
    for n in 0..94 {
        api.publish_custom(&custom(&format!("procedure-{n:02}"), "create", 0))
            .await;
    }
    let create = custom("fresh", "create", 0);
    let restore = custom("retained", "restore", 2);
    let (winner, loser) = api.custom_race(&other.token, &create, &restore).await;
    assert_eq!(loser.status(), StatusCode::BAD_REQUEST);
    assert!(loser.text().await.unwrap().contains("100 active skills"));
    let active = api.custom_get("").await;
    assert_eq!(active["names"].as_array().unwrap().len(), 95);
    assert_eq!(active["next_after"], Value::Null);
    let lost = if winner["name"] == "fresh" {
        assert_eq!(api.custom_get("/retained").await["revision"], 2);
        &restore
    } else {
        assert_eq!(
            api.get("/custom/fresh", &api.publisher).await.status(),
            StatusCode::NOT_FOUND
        );
        &create
    };
    let (_, retry) = api.preview_custom(&api.publisher, lost).await;
    assert_eq!(
        api.post("/custom/commit", &api.publisher, &retry)
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(api.custom_get("").await, active);
    api.publish_custom(&custom("procedure-00", "edit", 1)).await;
    api.publish_custom(&custom("procedure-00", "retire", 2))
        .await;
    success(api.post("/custom/commit", &api.publisher, &retry).await).await;
    assert_eq!(api.custom_get("/retained").await["retired"], false);
    assert_eq!(api.custom_get("/fresh").await["retired"], false);
    let pool = app_pool(&api.server.app_db_url).await;
    let total: i64 = sqlx::query_scalar("SELECT count(*) FROM custom_skill_changes")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(total, 100); // 2 initial + 94 creates + winner + edit + retire + retry
}

#[tokio::test(flavor = "multi_thread")]
async fn every_retired_name_is_reachable_beyond_the_bounded_first_page() {
    let api = Box::pin(Api::bulk()).await;
    let mut expected = vec![];
    for n in (0..27).rev() {
        let name = format!("job-{n:02}");
        api.publish_custom(&custom(&name, "create", 0)).await;
        api.publish_custom(&custom(&name, "retire", 1)).await;
        expected.push(name);
    }
    expected.reverse();
    assert_eq!(api.custom_get("").await["names"], json!([]));
    let page = api.custom_get("?retired=true").await;
    assert_eq!(page["names"], json!(&expected[..25]));
    assert_eq!(page["next_after"], expected[24]);
    api.publish_custom(&custom(&expected[24], "restore", 2))
        .await;
    let last = api
        .custom_get(&format!("?retired=true&after={}", expected[24]))
        .await;
    assert_eq!(last["names"], json!(&expected[25..]));
    assert_eq!(last["next_after"], Value::Null);
    assert_eq!(api.custom_get("/job-26").await["retired"], true);
}
