// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use crate::common;
use fleet_auth::{PrincipalKind, migrate};
use sqlx::Row as _;

fn admin(pool: &sqlx::PgPool, args: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_fleet-admin"))
        .args(args)
        .env("DATABASE_URL", common::isolated_database_url(pool))
        .output()
        .unwrap()
}

fn run_admin(pool: &sqlx::PgPool, args: &[&str]) -> String {
    let output = admin(pool, args);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{args:?} failed: {stderr}");
    stderr
}

async fn skill_write_registered(store: &fleet_auth::KeyStore) -> bool {
    store
        .is_known_permission("trawl", "skill_write")
        .await
        .unwrap()
}

#[sqlx::test(migrations = false)]
async fn migrator_is_idempotent_on_already_migrated_db(pool: sqlx::PgPool) {
    let store = common::migrated_store(pool).await;

    migrate(store.pool())
        .await
        .expect("second run is a no-op against migrated schema");

    let created = store
        .create_key("post-migrate", PrincipalKind::Human, &[], None)
        .await
        .expect("create_key after second migrate");
    assert!(created.plaintext_token.starts_with("flt_"));
}

#[sqlx::test(migrations = false)]
async fn migrator_creates_expected_tables(pool: sqlx::PgPool) {
    let store = common::migrated_store(pool).await;

    let tables: Vec<String> = sqlx::query(
        "SELECT table_name FROM information_schema.tables
         WHERE table_schema = 'public'
         ORDER BY table_name",
    )
    .fetch_all(store.pool())
    .await
    .expect("query information_schema")
    .iter()
    .map(|r| r.try_get::<String, _>("table_name").unwrap())
    .collect();

    for expected in [
        "api_keys",
        "roles",
        "role_permissions",
        "key_roles",
        "app_permissions",
    ] {
        assert!(
            tables.iter().any(|t| t == expected),
            "missing {expected}; tables: {tables:?}"
        );
    }
    assert!(
        !tables.iter().any(|t| t == "api_key_role_assignment"),
        "initial schema must not create api_key_role_assignment; tables: {tables:?}"
    );
}

#[sqlx::test(migrations = false)]
async fn cli_refuses_old_history_before_role_or_key_writes(pool: sqlx::PgPool) {
    let old = sqlx::migrate::Migrator::new(std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../scripts/schema-baseline/fixtures/fleet"
    )))
    .await
    .unwrap();
    old.run(&pool).await.unwrap();
    let history: Vec<String> =
        sqlx::query_scalar("SELECT to_jsonb(m)::text FROM _sqlx_migrations m ORDER BY version")
            .fetch_all(&pool)
            .await
            .unwrap();
    for args in [
        vec!["roles", "create", "--name", "must-not-exist"],
        vec![
            "keys",
            "create",
            "--name",
            "must-not-exist",
            "--kind",
            "service",
        ],
        vec!["migrate"],
    ] {
        let output = admin(&pool, &args);
        // Do not print stdout: a broken key-create guard could emit a token.
        assert!(
            !output.status.success(),
            "command {args:?} accepted an old schema"
        );
        assert!(String::from_utf8_lossy(&output.stderr).contains("unsupported pre-1.0 migration"));
        assert!(output.stdout.is_empty());
    }
    let counts: (i64, i64) =
        sqlx::query_as("SELECT (SELECT count(*) FROM roles),(SELECT count(*) FROM api_keys)")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(counts, (0, 0));
    let store = fleet_auth::KeyStore::from_pool(pool.clone());
    assert!(!skill_write_registered(&store).await);
    let after: Vec<String> =
        sqlx::query_scalar("SELECT to_jsonb(m)::text FROM _sqlx_migrations m ORDER BY version")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(after, history);
}

#[sqlx::test(migrations = false)]
async fn cli_allows_role_and_key_writes_on_current_history(pool: sqlx::PgPool) {
    let store = common::migrated_store(pool).await;
    for args in [
        vec!["roles", "create", "--name", "current-role"],
        vec![
            "keys",
            "create",
            "--name",
            "current-key",
            "--kind",
            "service",
        ],
    ] {
        run_admin(store.pool(), &args);
    }
    let counts: (i64, i64) =
        sqlx::query_as("SELECT (SELECT count(*) FROM roles),(SELECT count(*) FROM api_keys)")
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(counts, (1, 1));
}

#[sqlx::test(migrations = false)]
async fn fresh_migrate_registers_skill_write_and_requires_explicit_assignment(pool: sqlx::PgPool) {
    let store = fleet_auth::KeyStore::from_pool(pool.clone());
    for _ in 0..2 {
        run_admin(&pool, &["migrate"]);
        assert!(skill_write_registered(&store).await);
        assert!(store.list_roles().await.unwrap().is_empty());
        assert!(store.list_keys(false).await.unwrap().is_empty());
    }
    let role = "skill-publisher";
    let created = run_admin(
        &pool,
        &[
            "roles",
            "create",
            "--name",
            role,
            "--perm",
            "trawl:skill_write",
        ],
    );
    assert!(!created.contains("warning:"), "{created}");

    for kind in [PrincipalKind::Human, PrincipalKind::Service] {
        let key = store
            .create_key("publisher", kind, &[], None)
            .await
            .unwrap();
        let prefix = &key.info.prefix;
        run_admin(&pool, &["keys", "assign-role", "--", prefix, role]);
        let granted = store.verify_key(&key.plaintext_token).await.unwrap();
        assert_eq!(granted.permissions_for("trawl"), ["skill_write"]);

        run_admin(
            &pool,
            &["keys", "unassign-role", "--yes", "--", prefix, role],
        );
        let revoked = store.verify_key(&key.plaintext_token).await.unwrap();
        assert!(revoked.permissions_for("trawl").is_empty());
    }
}

async fn existing_fleet_data(pool: &sqlx::PgPool) -> Vec<String> {
    let mut rows = Vec::new();
    for query in [
        "SELECT to_jsonb(t)::text FROM _sqlx_migrations t ORDER BY 1",
        "SELECT to_jsonb(t)::text FROM api_keys t ORDER BY 1",
        "SELECT to_jsonb(t)::text FROM roles t ORDER BY 1",
        "SELECT to_jsonb(t)::text FROM role_permissions t ORDER BY 1",
        "SELECT to_jsonb(t)::text FROM key_roles t ORDER BY 1",
        "SELECT to_jsonb(t)::text FROM app_permissions t
         WHERE (app, permission) <> ('trawl', 'skill_write') ORDER BY 1",
    ] {
        let table: Vec<String> = sqlx::query_scalar(query).fetch_all(pool).await.unwrap();
        rows.extend(table);
    }
    rows
}

#[sqlx::test(migrations = false)]
async fn current_fleet_registers_only_skill_write_and_preserves_history(pool: sqlx::PgPool) {
    let store = common::migrated_store(pool.clone()).await;
    sqlx::query("INSERT INTO app_permissions VALUES ('coastwatch', 'stories_read')")
        .execute(&pool)
        .await
        .unwrap();
    let warning = run_admin(
        &pool,
        &[
            "roles",
            "create",
            "--name",
            "early",
            "--perm",
            "trawl:skill_write",
        ],
    );
    assert!(warning.contains("warning: trawl:skill_write"));
    run_admin(
        &pool,
        &[
            "roles",
            "create",
            "--name",
            "operator",
            "--perm",
            "trawl:server_manage",
            "--perm",
            "coastwatch:stories_read",
            "--rate-rpm",
            "60",
        ],
    );
    let key = store
        .create_key(
            "standing",
            PrincipalKind::Service,
            &["operator".to_owned()],
            None,
        )
        .await
        .unwrap();

    fleet_auth::validate_schema(&pool).await.unwrap();
    assert!(!skill_write_registered(&store).await);
    let before = existing_fleet_data(&pool).await;
    for _ in 0..2 {
        run_admin(&pool, &["migrate"]);
        fleet_auth::validate_schema(&pool).await.unwrap();
        assert!(skill_write_registered(&store).await);
        assert!(
            existing_fleet_data(&pool).await == before,
            "migration changed existing Fleet data"
        );
    }
    let verified = store.verify_key(&key.plaintext_token).await.unwrap();
    assert_eq!(verified.permissions_for("trawl"), ["server_manage"]);
    assert_eq!(verified.permissions_for("coastwatch"), ["stories_read"]);
}

#[sqlx::test(migrations = false)]
async fn failed_registration_fails_migrate_and_can_be_retried(pool: sqlx::PgPool) {
    let store = common::migrated_store(pool.clone()).await;
    sqlx::query(
        "ALTER TABLE app_permissions ADD CONSTRAINT block_new CHECK (permission <> 'skill_write')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let failed = admin(&pool, &["migrate"]);
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("permission registration failed"));
    assert!(!skill_write_registered(&store).await);
    sqlx::query("ALTER TABLE app_permissions DROP CONSTRAINT block_new")
        .execute(&pool)
        .await
        .unwrap();
    run_admin(&pool, &["migrate"]);
    assert!(skill_write_registered(&store).await);
}
