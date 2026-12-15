//! Fresh schema equivalence and admission through the operational runner.
use sqlx::PgPool;
use trawl_server::store::migrations::{BASELINE_VERSION, SchemaError, migrate};
const BASELINE: i64 = BASELINE_VERSION;
const OLD_DIR: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../scripts/schema-baseline/fixtures/trawl"
);
const NEW_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/migrations");
// Intentional fresh-schema differences from the immutable historical fixtures.
// Keep these statements explicit so the remaining catalog comparison is strict.
const REFERENCE_AMENDMENT: &str = "
ALTER TABLE catalog_state DROP COLUMN services_backfilled_at;
ALTER TABLE repin_jobs
    ADD CONSTRAINT repin_jobs_accepted_nulled_plan
    CHECK ((accepted_max_nulled_rows IS NOT NULL) = (force AND planned_at IS NOT NULL)),
    ADD CONSTRAINT repin_jobs_accepted_ambiguous_plan
    CHECK ((accepted_max_ambiguous_rows IS NOT NULL) = (force AND planned_at IS NOT NULL)),
    ADD CONSTRAINT repin_jobs_requested_force
    CHECK (force OR (max_nulled_rows IS NULL AND max_ambiguous_rows IS NULL));
ALTER TABLE report_runs
    ADD COLUMN origin TEXT,
    ADD CONSTRAINT report_runs_origin
    CHECK (origin IS NULL OR origin IN ('scheduled', 'manual'));
ALTER TABLE repin_jobs
    ADD COLUMN requested_by_key_id BIGINT;
CREATE TABLE captured_results (
    id TEXT NOT NULL, key_id BIGINT NOT NULL, created_at TIMESTAMPTZ NOT NULL,
    expires_at TIMESTAMPTZ, gone_at TIMESTAMPTZ,
    state TEXT NOT NULL CONSTRAINT captured_results_state_check
        CHECK (state IN ('temporary', 'kept', 'expired', 'pruned')),
    query TEXT NOT NULL, executed_query TEXT NOT NULL,
    source TEXT NOT NULL CONSTRAINT captured_results_source_check
        CHECK (source IN ('live', 'stored')),
    shape TEXT NOT NULL CONSTRAINT captured_results_shape_check
        CHECK (shape IN ('events', 'whole')),
    earliest TIMESTAMPTZ, latest TIMESTAMPTZ,
    columns TEXT NOT NULL, column_facts TEXT NOT NULL,
    captured_rows BIGINT NOT NULL, total_rows BIGINT NOT NULL,
    wire_bytes BIGINT NOT NULL, file_bytes BIGINT NOT NULL, digest BYTEA,
    file_missing BOOLEAN NOT NULL DEFAULT FALSE, format_version SMALLINT NOT NULL,
    investigation_id BIGINT,
    CONSTRAINT captured_results_pkey PRIMARY KEY (id),
    CONSTRAINT captured_results_id_hex CHECK (id ~ '^[0-9a-f]{32}$'),
    CONSTRAINT captured_results_deadline_state CHECK ((expires_at IS NULL) = (state = 'kept')),
    CONSTRAINT captured_results_gone_state CHECK (
        (gone_at IS NOT NULL) = (state IN ('expired', 'pruned'))),
    CONSTRAINT captured_results_bounds CHECK (
        CASE WHEN source = 'stored' THEN earliest IS NULL AND latest IS NULL
             ELSE earliest IS NOT NULL AND latest IS NOT NULL AND earliest <= latest
        END),
    CONSTRAINT captured_results_rows CHECK (captured_rows >= 0 AND captured_rows <= total_rows),
    CONSTRAINT captured_results_sizes CHECK (wire_bytes >= 0 AND file_bytes >= 0),
    CONSTRAINT captured_results_digest_iff_file CHECK ((digest IS NULL) = (file_bytes = 0)),
    CONSTRAINT captured_results_digest_len CHECK (digest IS NULL OR octet_length(digest) = 32),
    CONSTRAINT captured_results_format_version CHECK (format_version > 0)
);
CREATE INDEX captured_results_key_live ON captured_results (key_id, expires_at)
    WHERE state = 'temporary';
CREATE INDEX captured_results_sweep ON captured_results (state, expires_at);
CREATE INDEX captured_results_gone ON captured_results (gone_at) WHERE gone_at IS NOT NULL;
CREATE TABLE investigations (
    id TEXT NOT NULL, title TEXT NOT NULL, question TEXT NOT NULL, scope TEXT NOT NULL,
    status TEXT NOT NULL CONSTRAINT investigations_status_check
        CHECK (status IN ('open', 'closed')),
    seq BIGINT NOT NULL, created_at TIMESTAMPTZ NOT NULL, updated_at TIMESTAMPTZ NOT NULL,
    retain_until TIMESTAMPTZ NOT NULL, retain_ceiling TIMESTAMPTZ NOT NULL,
    created_by_key_id BIGINT NOT NULL, created_by_prefix TEXT NOT NULL,
    created_by_name TEXT NOT NULL,
    updated_by_key_id BIGINT NOT NULL, updated_by_prefix TEXT NOT NULL,
    updated_by_name TEXT NOT NULL,
    creation TEXT NOT NULL,
    CONSTRAINT investigations_pkey PRIMARY KEY (id),
    CONSTRAINT investigations_id_hex CHECK (id ~ '^[0-9a-f]{32}$'),
    CONSTRAINT investigations_seq CHECK (seq >= 0),
    CONSTRAINT investigations_created_by_prefix_len
        CHECK (octet_length(created_by_prefix) <= 8),
    CONSTRAINT investigations_updated_by_prefix_len
        CHECK (octet_length(updated_by_prefix) <= 8),
    CONSTRAINT investigations_title_len CHECK (octet_length(title) <= 200),
    CONSTRAINT investigations_question_len CHECK (octet_length(question) <= 2048),
    CONSTRAINT investigations_scope_len CHECK (octet_length(scope) <= 2048),
    CONSTRAINT investigations_creation_len CHECK (octet_length(creation) <= 32768),
    CONSTRAINT investigations_retention CHECK (retain_until <= retain_ceiling)
);
CREATE INDEX investigations_listing ON investigations (status DESC, updated_at DESC);
CREATE TABLE investigation_log (
    investigation_id TEXT NOT NULL, seq BIGINT NOT NULL, updated_seq BIGINT NOT NULL,
    kind TEXT NOT NULL CONSTRAINT investigation_log_kind_check
        CHECK (kind IN ('step', 'keep', 'finding', 'finding_status', 'note', 'status',
                        'title', 'question')),
    actor_key_id BIGINT NOT NULL, actor_prefix TEXT NOT NULL, actor_name TEXT NOT NULL,
    at TIMESTAMPTZ NOT NULL,
    payload TEXT NOT NULL,
    outcome TEXT CONSTRAINT investigation_log_outcome_check
        CHECK (outcome IN ('success', 'refused', 'timeout', 'failed', 'aborted',
                           'interrupted')),
    outcome_code TEXT, result_id TEXT,
    CONSTRAINT investigation_log_pkey PRIMARY KEY (investigation_id, seq),
    CONSTRAINT investigation_log_investigation_fk FOREIGN KEY (investigation_id)
        REFERENCES investigations (id) ON DELETE CASCADE,
    CONSTRAINT investigation_log_actor_prefix_len CHECK (octet_length(actor_prefix) <= 8),
    CONSTRAINT investigation_log_seq CHECK (seq > 0 AND updated_seq >= seq),
    CONSTRAINT investigation_log_payload_len CHECK (octet_length(payload) <= 524288),
    CONSTRAINT investigation_log_step_columns CHECK (
        kind = 'step' OR (outcome IS NULL AND outcome_code IS NULL AND result_id IS NULL)),
    CONSTRAINT investigation_log_outcome_facts CHECK (
        outcome IS NOT NULL OR (outcome_code IS NULL AND result_id IS NULL)),
    CONSTRAINT investigation_log_result_hex CHECK (
        result_id IS NULL OR result_id ~ '^[0-9a-f]{32}$')
);
CREATE INDEX investigation_log_updated ON investigation_log (investigation_id, updated_seq);
CREATE INDEX investigation_log_running ON investigation_log (investigation_id, seq)
    WHERE kind = 'step' AND outcome IS NULL;
ALTER TABLE captured_results
    ALTER COLUMN investigation_id TYPE TEXT USING NULL,
    ADD CONSTRAINT captured_results_investigation_fk FOREIGN KEY (investigation_id)
        REFERENCES investigations (id) ON DELETE SET NULL;
CREATE INDEX captured_results_investigation ON captured_results (investigation_id, state)
    WHERE investigation_id IS NOT NULL;
ALTER TABLE captured_results
    ADD COLUMN kind TEXT NOT NULL DEFAULT 'search' CONSTRAINT captured_results_kind_check
        CHECK (kind IN ('search', 'context', 'sightings', 'compare')),
    ADD COLUMN correlation TEXT,
    ADD COLUMN metadata_bytes BIGINT NOT NULL DEFAULT 0
        CONSTRAINT captured_results_metadata_bytes CHECK (metadata_bytes >= 0);
ALTER TABLE schedules
    ADD COLUMN runs_claimed BIGINT NOT NULL DEFAULT 0
        CONSTRAINT schedules_runs_claimed_nonneg CHECK (runs_claimed >= 0);
CREATE INDEX schedules_due_idx ON schedules (next_fire_at, id)
    WHERE enabled AND (max_runs IS NULL OR runs_claimed < max_runs);
CREATE TABLE skill_changes (
    name TEXT NOT NULL, revision BIGINT NOT NULL, operation TEXT NOT NULL,
    actor_key_id BIGINT NOT NULL, actor_prefix TEXT NOT NULL, actor_name TEXT NOT NULL,
    changed_at TIMESTAMPTZ NOT NULL, preview_id TEXT NOT NULL,
    bundled_digest TEXT NOT NULL, guidance_digest TEXT NOT NULL, file_digest TEXT NOT NULL,
    CONSTRAINT skill_changes_pk PRIMARY KEY (name, revision),
    CONSTRAINT skill_changes_positive_revision CHECK (revision > 0),
    CONSTRAINT skill_changes_operation CHECK (operation IN ('publish', 'reset'))
);
CREATE TABLE skill_guidance (
    name TEXT NOT NULL, revision BIGINT NOT NULL, guidance TEXT NOT NULL,
    CONSTRAINT skill_guidance_pk PRIMARY KEY (name),
    CONSTRAINT skill_guidance_size CHECK (octet_length(guidance) <= 16384),
    CONSTRAINT skill_guidance_receipt FOREIGN KEY (name, revision)
        REFERENCES skill_changes (name, revision) DEFERRABLE INITIALLY DEFERRED
);
CREATE TABLE custom_skill_changes (
    name TEXT COLLATE \"C\" NOT NULL, revision BIGINT NOT NULL, operation TEXT NOT NULL,
    actor_key_id BIGINT NOT NULL, actor_prefix TEXT NOT NULL, actor_name TEXT NOT NULL,
    changed_at TIMESTAMPTZ NOT NULL, preview_id TEXT NOT NULL, file_digest TEXT NOT NULL,
    CONSTRAINT custom_skill_changes_pk PRIMARY KEY (name, revision),
    CONSTRAINT custom_skill_changes_revision CHECK (revision > 0),
    CONSTRAINT custom_skill_changes_operation CHECK (operation IN ('create', 'edit', 'retire', 'restore'))
);
CREATE TABLE custom_skills (
    name TEXT COLLATE \"C\" NOT NULL, revision BIGINT NOT NULL,
    description TEXT NOT NULL, body TEXT NOT NULL, retired BOOLEAN NOT NULL,
    CONSTRAINT custom_skills_pk PRIMARY KEY (name),
    CONSTRAINT custom_skills_name CHECK (
        octet_length(name) BETWEEN 1 AND 64 AND name ~ '^[a-z0-9]+(-[a-z0-9]+)*$'
        AND name NOT LIKE 'trawl-%'
    ),
    CONSTRAINT custom_skills_description CHECK (char_length(description) BETWEEN 1 AND 1024),
    CONSTRAINT custom_skills_body CHECK (octet_length(body) BETWEEN 1 AND 32768),
    CONSTRAINT custom_skills_receipt FOREIGN KEY (name, revision)
        REFERENCES custom_skill_changes (name, revision) DEFERRABLE INITIALLY DEFERRED
);
CREATE INDEX custom_skills_listing ON custom_skills (retired, name);
";
const RUNS_CLAIMED_MIGRATION: &str = "20261106000001_schedule_runs_claimed.sql";
async fn seed_old(pool: &PgPool) {
    sqlx::query("INSERT INTO saved_queries(key_id,name,query,created_at,updated_at) VALUES (1,'retained query','service=test',now(),now())")
        .execute(pool).await.unwrap();
}
#[path = "../../../../scripts/schema-baseline/cases.rs"]
mod cases;

async fn migrate_before(pool: &PgPool, cutoff: &str) {
    let previous = tempfile::tempdir().unwrap();
    let mut found = false;
    for entry in std::fs::read_dir(NEW_DIR).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap();
        // Fixed-width version prefixes: name order is version order. A later
        // migration may read the column this one adds, so it stays out too.
        match name.cmp(cutoff.as_ref()) {
            std::cmp::Ordering::Less => {
                std::fs::copy(&path, previous.path().join(name)).unwrap();
            }
            std::cmp::Ordering::Equal => found = true,
            std::cmp::Ordering::Greater => {}
        }
    }
    assert!(found, "{cutoff} is one of the embedded migrations");
    sqlx::migrate::Migrator::new(previous.path())
        .await
        .unwrap()
        .run(pool)
        .await
        .unwrap();
}

#[sqlx::test(migrations = false)]
async fn custom_skills_preserve_guidance_and_receipts(pool: PgPool) {
    migrate_before(&pool, "20261214000002_custom_skills.sql").await;
    let previous: i64 = sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(previous, 20_261_214_000_001);
    sqlx::raw_sql(
        "INSERT INTO skill_changes VALUES ('trawl-search', 1, 'publish', 42, 'key', 'operator',
             now(), 'the-preview', 'bundle', 'addition', 'file');
         INSERT INTO skill_guidance VALUES ('trawl-search', 1, 'Keep this guidance.');",
    )
    .execute(&pool)
    .await
    .unwrap();
    let published = || {
        sqlx::query_scalar::<_, String>(
            "SELECT row_to_json(p)::text FROM
           (SELECT * FROM skill_guidance JOIN skill_changes USING (name, revision)) p",
        )
        .fetch_one(&pool)
    };
    let before = published().await.unwrap();
    migrate(&pool).await.unwrap();
    migrate(&pool).await.unwrap();
    assert_eq!(published().await.unwrap(), before);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM custom_skills")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[sqlx::test(migrations = false)]
async fn runs_claimed_backfill_counts_retained_runs(pool: PgPool) {
    migrate_before(&pool, RUNS_CLAIMED_MIGRATION).await;
    let mut schedules = Vec::new();
    for (name, kept) in [("none kept", 0), ("two kept", 2), ("five kept", 5)] {
        let saved_query: i64 = sqlx::query_scalar(
            "INSERT INTO saved_queries (key_id, name, query, created_at, updated_at)
             VALUES (1, $1, 'service=test', now(), now()) RETURNING id",
        )
        .bind(name)
        .fetch_one(&pool)
        .await
        .unwrap();
        let schedule: i64 = sqlx::query_scalar(
            "INSERT INTO schedules
                 (saved_query_id, key_id, interval_secs, max_runs, created_at, updated_at,
                  next_fire_at)
             VALUES ($1, 1, 3600, 3, now(), now(), now()) RETURNING id",
        )
        .bind(saved_query)
        .fetch_one(&pool)
        .await
        .unwrap();
        for run in 0..kept {
            let status = match (kept - 1 - run, run % 3) {
                (0, _) => "running",
                (_, 0) => "success",
                (_, 1) => "error",
                _ => "timeout",
            };
            sqlx::query(
                "INSERT INTO report_runs
                     (schedule_id, saved_query_id, query, status, started_at, finished_at)
                 VALUES ($1, $2, 'service=test', $3, now() - make_interval(hours => $4),
                         CASE WHEN $3 = 'running' THEN NULL ELSE now() END)",
            )
            .bind(schedule)
            .bind(saved_query)
            .bind(status)
            .bind(kept - run)
            .execute(&pool)
            .await
            .unwrap();
        }
        schedules.push((schedule, i64::from(kept)));
    }
    let running: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM report_runs WHERE status = 'running'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        running, 2,
        "the seeded schedules with runs each have one running"
    );

    migrate(&pool).await.unwrap();

    for (schedule, kept) in schedules {
        let runs_claimed: i64 =
            sqlx::query_scalar("SELECT runs_claimed FROM schedules WHERE id = $1")
                .bind(schedule)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(runs_claimed, kept, "schedule {schedule}");
    }
}

#[sqlx::test(migrations = false)]
async fn failed_boot_retains_old_data_and_releases_the_sole_writer_lock(pool: PgPool) {
    use trawl_server::store::{StorageState, StoreError};
    let old = sqlx::migrate::Migrator::new(std::path::Path::new(OLD_DIR))
        .await
        .unwrap();
    old.run(&pool).await.unwrap();
    seed_old(&pool).await;
    let before = cases::snapshot(&pool).await;
    for _ in 0..2 {
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                match StorageState::from_pool(pool.clone()).await {
                    Err(StoreError::Migration(SchemaError::LegacyHistory { .. })) => break,
                    Err(StoreError::LockHeld) => tokio::task::yield_now().await,
                    Err(error) => panic!("unexpected failed-boot result: {error}"),
                    Ok(_) => panic!("old history booted"),
                }
            }
        })
        .await
        .expect("failed boot released its sole-writer lock");
        assert_eq!(cases::snapshot(&pool).await, before);
    }
}
