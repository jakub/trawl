// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Postgres tests for the investigation store and the kept-evidence side of
//! the captured-result store (ADR-0059).

use std::sync::Arc;

use chrono::{DateTime, Duration, TimeZone as _, Utc};
use sqlx::{Connection as _, PgPool};
use tokio::sync::Barrier;
use trawl_api::ErrorCode;
use trawl_api::investigations::{
    Actor, CreateInvestigation, EntryPayload, EvidenceRef, FindingStatus, InvestigationId,
    InvestigationStatus, StepOutcome, StepOutcomeKind,
};
use trawl_api::results::{
    CaptureKind, ColumnFacts, Correlation, ResultColumn, ResultShape, ResultSource, ResultState,
    SightingsDenominators, SightingsFacts, StoredAs,
};
use trawl_api::value::ColumnType;
use trawl_server::config::CaptureConfig;
use trawl_server::deadline::Deadline;
use trawl_server::results::ResultsClock;
use trawl_server::results::charge::{CaptureGate, EvidenceBudget, EvidenceScope, Refusal};
use trawl_server::results::root::ResultsRoot;
use trawl_server::store::{
    CaptureInsert, Citing, CreateOutcome, DeleteOutcome, FactsDocument, InvestigationStore,
    KeptInsert, KeptStep, NewCapture, NewInvestigation, Overwrite, ResultsStore, RetentionRule,
    StoreActor, StoreError, Usage,
};

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 24, 9, 0, 0).unwrap()
}

const RULE: RetentionRule = RetentionRule {
    idle: Duration::days(7),
};

/// How long a write that admits work waits to commit: far past any wait
/// these tests do not mean to bound.
fn patience() -> Deadline {
    Deadline::after(std::time::Duration::from_mins(1))
}

fn inv(n: u32) -> InvestigationId {
    InvestigationId::parse(&format!("{n:032x}")).unwrap()
}

fn result_id(n: u32) -> String {
    format!("{:032x}", 0xabc0_0000_u32 + n)
}

fn agent() -> StoreActor {
    StoreActor {
        key_id: 7,
        prefix: "AbCd_-12".into(),
        name: "agent".into(),
    }
}

fn human() -> StoreActor {
    StoreActor {
        key_id: 3,
        prefix: "Zy9x8w7v".into(),
        name: "jakub".into(),
    }
}

fn creation(title: &str) -> CreateInvestigation {
    CreateInvestigation {
        title: title.into(),
        question: "Why does checkout return 502?".into(),
        scope: "checkout, last day".into(),
    }
}

fn new_investigation(n: u32, actor: StoreActor, title: &str) -> NewInvestigation {
    NewInvestigation {
        id: inv(n),
        actor,
        creation: creation(title),
        now: t0(),
        retain_until: t0() + Duration::days(7),
        retain_ceiling: t0() + Duration::days(30),
    }
}

async fn create(store: &InvestigationStore, n: u32) -> InvestigationId {
    let outcome = store
        .create_if_absent(&new_investigation(n, agent(), "502s"))
        .await
        .unwrap();
    assert!(matches!(outcome, CreateOutcome::Created(_)), "{outcome:?}");
    inv(n)
}

fn note(text: &str) -> EntryPayload {
    EntryPayload::Note { text: text.into() }
}

fn step(request_id: &str) -> EntryPayload {
    EntryPayload::Step {
        executed: "_service=checkout status>=500".into(),
        bounds: None,
        request_id: request_id.into(),
        query_id: Some(4),
        purpose: Some("find the first 502".into()),
        outcome: None,
    }
}

fn success(result: &str) -> StepOutcome {
    StepOutcome {
        outcome: StepOutcomeKind::Success,
        code: None,
        result_id: Some(result.into()),
        rows: Some(12),
        total_rows: None,
        duration_ms: Some(250),
    }
}

fn finding() -> EntryPayload {
    EntryPayload::Finding {
        statement: "the upstream pool is exhausted".into(),
        status: FindingStatus::Hypothesis,
        references: vec![EvidenceRef {
            result_id: result_id(1),
            row: 3,
        }],
        counterevidence: vec![],
        remaining_question: None,
    }
}

async fn head_seq(store: &InvestigationStore, id: &InvestigationId) -> u64 {
    store.get(id).await.unwrap().expect("the investigation").seq
}

fn capture(n: u32, key_id: i64, age: Duration, file_bytes: u64) -> NewCapture {
    let created_at = t0() - age;
    NewCapture {
        id: result_id(n),
        key_id,
        created_at,
        expires_at: created_at + Duration::minutes(15),
        query: "_service=checkout".into(),
        executed_query: "_service=checkout | sort -_time, -_ingested".into(),
        source: ResultSource::Live,
        shape: ResultShape::Events,
        earliest: Some(created_at - Duration::hours(1)),
        latest: Some(created_at),
        columns: vec![ResultColumn {
            name: "_time".into(),
            ty: ColumnType::Timestamp,
            stored_as: StoredAs::Native,
        }],
        column_facts: vec![ColumnFacts {
            nulls: 0,
            distinct: 0,
            distinct_capped: false,
            values: None,
            min: None,
            max: None,
        }],
        captured_rows: 0,
        total_rows: 0,
        wire_bytes: 0,
        file_bytes,
        digest: (file_bytes > 0).then_some([1; 32]),
        format_version: 1,
        investigation_id: None,
        kind: CaptureKind::Search,
        correlation: None,
    }
}

async fn insert(results: &ResultsStore, row: &NewCapture) {
    let inserted = if row.investigation_id.is_some() {
        results.insert_kept_unlogged(row).await
    } else {
        results.insert(row).await
    };
    assert_eq!(inserted.unwrap(), CaptureInsert::Inserted);
}

async fn state_of(
    pool: &PgPool,
    id: &str,
) -> (String, Option<DateTime<Utc>>, Option<DateTime<Utc>>) {
    sqlx::query_as("SELECT state, expires_at, gone_at FROM captured_results WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// A second writer queues behind the first waiter rather than the holder, so
/// this counts sessions waiting on the investigation row lock's statement,
/// not the holder's blocked pids.
async fn writers_waiting(probe: &PgPool, count: i64) {
    lock_waits(probe, "SELECT status, seq FROM investigations%", count).await;
}

async fn prunes_waiting(probe: &PgPool, count: i64) {
    lock_waits(probe, "SELECT i.id FROM investigations AS i%", count).await;
}

async fn lock_waits(probe: &PgPool, pattern: &str, count: i64) {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity
                 WHERE datname = current_database() AND wait_event_type = 'Lock'
                   AND query LIKE $1",
            )
            .bind(pattern)
            .fetch_one(probe)
            .await
            .unwrap();
            if waiting == count {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the statements queue behind the held lock");
}

#[sqlx::test]
async fn the_attachment_column_is_an_investigation_id_with_a_foreign_key(pool: PgPool) {
    let ty: String = sqlx::query_scalar(
        "SELECT data_type FROM information_schema.columns
         WHERE table_name = 'captured_results' AND column_name = 'investigation_id'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(ty, "text");
    let referenced: Vec<String> = sqlx::query_scalar(
        "SELECT confrelid::regclass::text FROM pg_constraint
         WHERE conrelid = 'captured_results'::regclass AND contype = 'f'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(referenced, ["investigations"]);

    let results = ResultsStore::new(pool.clone());
    let orphan = NewCapture {
        investigation_id: Some(inv(99)),
        ..capture(1, 7, Duration::zero(), 100)
    };
    assert!(matches!(
        results.insert(&orphan).await,
        Err(StoreError::Validation(_))
    ));
    assert!(matches!(
        results.insert_kept_unlogged(&orphan).await,
        Err(StoreError::InvestigationNotFound)
    ));

    let store = InvestigationStore::new(pool.clone());
    let id = create(&store, 1).await;
    let kept = NewCapture {
        investigation_id: Some(id.clone()),
        ..capture(2, 7, Duration::zero(), 100)
    };
    insert(&results, &kept).await;
    let row = results.get(&kept.id, 7).await.unwrap().expect("the row");
    assert_eq!(
        (row.state, row.expires_at, row.investigation_id.as_ref()),
        (ResultState::Kept, None, Some(&id))
    );
}

/// A step payload at the parser's 64 KiB input limit, every byte one
/// JSON escapes into six, fits the payload bound.
#[sqlx::test]
async fn the_largest_step_fits_the_payload_bound(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let id = create(&store, 1).await;
    let worst = EntryPayload::Step {
        executed: "\u{1}".repeat(65_536),
        bounds: None,
        request_id: "r".repeat(64),
        query_id: Some(u64::MAX),
        purpose: Some("\u{1}".repeat(1024)),
        outcome: None,
    };
    let entry = store
        .begin_step(&id, &agent(), &worst, t0(), RULE, patience())
        .await
        .unwrap()
        .entry;
    assert_eq!(entry.seq, 1);
    let failed = StepOutcome {
        outcome: StepOutcomeKind::Failed,
        code: Some(ErrorCode::ExecutionError),
        result_id: None,
        rows: None,
        total_rows: None,
        duration_ms: Some(u64::MAX),
    };
    assert!(
        store
            .complete_step_until(&id, 1, &failed, t0(), RULE, patience())
            .await
            .unwrap()
    );
    let page = store.read_since(&id, 0, 10).await.unwrap().unwrap();
    let EntryPayload::Step { outcome, .. } = &page.entries[0].payload else {
        panic!("{:?}", page.entries[0]);
    };
    assert_eq!(
        outcome.as_ref().and_then(|outcome| outcome.code.clone()),
        Some(ErrorCode::ExecutionError)
    );
}

#[sqlx::test]
async fn every_write_snapshots_the_prefix_and_name_and_the_wire_omits_the_key_id(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let id = create(&store, 1).await;
    let wire = |a: &StoreActor| Actor {
        prefix: a.prefix.clone(),
        name: a.name.clone(),
    };

    let row = store.get(&id).await.unwrap().unwrap();
    assert_eq!((&row.created_by, &row.updated_by), (&agent(), &agent()));
    assert_eq!(row.to_wire().created_by, wire(&agent()));
    assert_eq!(row.to_wire().updated_by, wire(&agent()));
    assert_eq!(row.to_summary().created_by, wire(&agent()));

    let finding_entry = store
        .append(&id, &human(), &finding(), t0(), RULE)
        .await
        .unwrap()
        .entry;
    assert_eq!(finding_entry.actor, wire(&human()));

    let titled = store
        .overwrite(
            &id,
            1,
            &agent(),
            &Overwrite::Title("pool exhaustion".into()),
            t0(),
            RULE,
        )
        .await
        .unwrap();
    assert_eq!(titled.entry.actor, wire(&agent()));
    assert_eq!(titled.investigation.updated_by, agent());

    let status = store
        .set_finding_status(
            &id,
            finding_entry.seq,
            2,
            FindingStatus::Supported,
            &human(),
            t0(),
            RULE,
        )
        .await
        .unwrap();
    assert_eq!(status.actor, wire(&human()));

    let begun = store
        .begin_step(&id, &agent(), &step("req-1"), t0(), RULE, patience())
        .await
        .unwrap()
        .entry;
    assert_eq!(begun.actor, wire(&agent()));
    assert!(
        store
            .complete_step_until(
                &id,
                begun.seq,
                &success(&result_id(1)),
                t0(),
                RULE,
                patience()
            )
            .await
            .unwrap()
    );
    let row = store.get(&id).await.unwrap().unwrap();
    assert_eq!(row.updated_by, agent());
    assert_eq!(row.created_by, agent());

    let page = store.read_since(&id, 0, 20).await.unwrap().unwrap();
    let actors: Vec<_> = page.entries.iter().map(|e| e.actor.clone()).collect();
    assert_eq!(
        actors,
        [
            wire(&human()),
            wire(&agent()),
            wire(&human()),
            wire(&agent())
        ]
    );
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT actor_key_id FROM investigation_log WHERE investigation_id = $1 ORDER BY seq",
    )
    .bind(id.as_str())
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(ids, [3, 7, 3, 7]);
    let text = serde_json::to_string(&page.entries).unwrap()
        + &serde_json::to_string(&row.to_wire()).unwrap();
    assert!(!text.contains("key_id"), "{text}");

    assert!(
        store
            .append(
                &id,
                &StoreActor {
                    key_id: 9,
                    prefix: "123456789".into(),
                    name: "x".into(),
                },
                &note("n"),
                t0(),
                RULE,
            )
            .await
            .is_err()
    );
}

#[sqlx::test]
async fn create_if_absent_replays_only_the_same_creator_and_request(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let first = new_investigation(1, agent(), "502s");
    let CreateOutcome::Created(created) = store.create_if_absent(&first).await.unwrap() else {
        panic!("the first create creates");
    };
    assert_eq!(
        (
            created.seq,
            created.status,
            &created.created_by,
            &created.updated_by
        ),
        (0, InvestigationStatus::Open, &agent(), &agent())
    );
    assert_eq!(
        (created.retain_until, created.retain_ceiling),
        (t0() + Duration::days(7), t0() + Duration::days(30))
    );

    store
        .overwrite(
            &first.id,
            0,
            &human(),
            &Overwrite::Title("pool exhaustion".into()),
            t0(),
            RULE,
        )
        .await
        .unwrap();
    let replay = NewInvestigation {
        now: t0() + Duration::days(1),
        retain_until: t0() + Duration::days(8),
        retain_ceiling: t0() + Duration::days(31),
        ..first.clone()
    };
    let CreateOutcome::Existing(existing) = store.create_if_absent(&replay).await.unwrap() else {
        panic!("the replay finds the investigation");
    };
    assert_eq!(existing.seq, 1);
    assert_eq!(existing.title, "pool exhaustion");
    assert_eq!(existing.retain_until, t0() + Duration::days(7));
    assert_eq!(existing.created_at, t0());

    let other_payload = new_investigation(1, agent(), "other title");
    assert_eq!(
        store.create_if_absent(&other_payload).await.unwrap(),
        CreateOutcome::Mismatch
    );
    let other_creator = new_investigation(1, human(), "502s");
    assert_eq!(
        store.create_if_absent(&other_creator).await.unwrap(),
        CreateOutcome::Mismatch
    );
    assert_eq!(head_seq(&store, &first.id).await, 1);
}

#[sqlx::test]
async fn concurrent_identical_creates_create_once(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let barrier = Arc::new(Barrier::new(2));
    let racers: Vec<_> = (0..2)
        .map(|_| {
            let store = store.clone();
            let barrier = Arc::clone(&barrier);
            tokio::spawn(async move {
                barrier.wait().await;
                store
                    .create_if_absent(&new_investigation(1, agent(), "502s"))
                    .await
                    .unwrap()
            })
        })
        .collect();
    let mut created = 0;
    let mut existing = 0;
    for racer in racers {
        match racer.await.unwrap() {
            CreateOutcome::Created(_) => created += 1,
            CreateOutcome::Existing(_) => existing += 1,
            CreateOutcome::Mismatch => panic!("an identical create is no mismatch"),
        }
    }
    assert_eq!((created, existing), (1, 1));
}

#[sqlx::test]
async fn concurrent_appends_both_commit_in_sequence(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let id = create(&store, 1).await;

    let mut holder = pool.acquire().await.unwrap().detach();
    let mut held = holder.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM investigations WHERE id = $1 FOR UPDATE")
        .bind(id.as_str())
        .execute(&mut *held)
        .await
        .unwrap();

    let writers: Vec<_> = [agent(), human()]
        .into_iter()
        .map(|actor| {
            let store = store.clone();
            let id = id.clone();
            tokio::spawn(async move {
                store
                    .append(&id, &actor, &note(&actor.name), t0(), RULE)
                    .await
            })
        })
        .collect();
    writers_waiting(&pool, 2).await;
    held.commit().await.unwrap();

    let mut seqs = Vec::new();
    for writer in writers {
        let entry = writer.await.unwrap().expect("both appends commit").entry;
        assert_eq!(entry.updated_seq, entry.seq);
        seqs.push(entry.seq);
    }
    seqs.sort_unstable();
    assert_eq!(seqs, [1, 2]);
    assert_eq!(head_seq(&store, &id).await, 2);
    let page = store.read_since(&id, 0, 10).await.unwrap().unwrap();
    assert_eq!(page.entries.len(), 2);
}

#[sqlx::test]
async fn a_stale_overwrite_conflicts_with_expected_and_current(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let id = create(&store, 1).await;
    store
        .append(&id, &human(), &note("paged"), t0(), RULE)
        .await
        .unwrap();

    let stale = store
        .overwrite(
            &id,
            0,
            &agent(),
            &Overwrite::Status(InvestigationStatus::Closed),
            t0(),
            RULE,
        )
        .await;
    assert!(
        matches!(
            stale,
            Err(StoreError::SequenceConflict {
                expected: 0,
                current: 1
            })
        ),
        "{stale:?}"
    );
    let row = store.get(&id).await.unwrap().unwrap();
    assert_eq!((row.seq, row.status), (1, InvestigationStatus::Open));

    let closed = store
        .overwrite(
            &id,
            1,
            &agent(),
            &Overwrite::Status(InvestigationStatus::Closed),
            t0(),
            RULE,
        )
        .await
        .unwrap();
    assert_eq!(
        (closed.entry.seq, closed.entry.payload),
        (
            2,
            EntryPayload::Status {
                status: InvestigationStatus::Closed
            }
        )
    );
    let row = store.get(&id).await.unwrap().unwrap();
    assert_eq!(
        (row.seq, row.status, &row.updated_by),
        (2, InvestigationStatus::Closed, &agent())
    );
    assert_eq!(closed.investigation, row);

    store
        .overwrite(
            &id,
            2,
            &human(),
            &Overwrite::Status(InvestigationStatus::Open),
            t0(),
            RULE,
        )
        .await
        .unwrap();
    store
        .overwrite(
            &id,
            3,
            &human(),
            &Overwrite::Question("What exhausts the pool?".into()),
            t0(),
            RULE,
        )
        .await
        .unwrap();
    let row = store.get(&id).await.unwrap().unwrap();
    assert_eq!(
        (row.seq, row.question.as_str()),
        (4, "What exhausts the pool?")
    );
}

#[sqlx::test]
async fn append_refuses_the_kinds_with_their_own_path(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let id = create(&store, 1).await;
    for payload in [
        step("r"),
        EntryPayload::Status {
            status: InvestigationStatus::Closed,
        },
        EntryPayload::Title { title: "t".into() },
        EntryPayload::FindingStatus {
            finding_seq: 1,
            status: FindingStatus::Refuted,
        },
    ] {
        assert!(
            matches!(
                store.append(&id, &agent(), &payload, t0(), RULE).await,
                Err(StoreError::Validation(_))
            ),
            "{payload:?}"
        );
    }
    let mut finished = step("r");
    if let EntryPayload::Step { outcome, .. } = &mut finished {
        *outcome = Some(success(&result_id(1)));
    }
    assert!(matches!(
        store
            .begin_step(&id, &agent(), &finished, t0(), RULE, patience())
            .await,
        Err(StoreError::Validation(_))
    ));
    assert_eq!(head_seq(&store, &id).await, 0);
    assert!(matches!(
        store
            .append(&inv(9), &agent(), &note("n"), t0(), RULE)
            .await,
        Err(StoreError::InvestigationNotFound)
    ));
}

#[sqlx::test]
async fn a_finding_status_names_a_finding_of_this_investigation(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let id = create(&store, 1).await;
    let other = create(&store, 2).await;
    let written = store
        .append(&id, &agent(), &finding(), t0(), RULE)
        .await
        .unwrap()
        .entry;
    store
        .append(&id, &human(), &note("n"), t0(), RULE)
        .await
        .unwrap();
    store
        .append(&other, &agent(), &finding(), t0(), RULE)
        .await
        .unwrap();

    for not_a_finding in [2, 9] {
        assert!(matches!(
            store
                .set_finding_status(
                    &id,
                    not_a_finding,
                    2,
                    FindingStatus::Supported,
                    &human(),
                    t0(),
                    RULE
                )
                .await,
            Err(StoreError::NotFound {
                resource: "finding",
                ..
            })
        ));
    }
    assert!(matches!(
        store
            .set_finding_status(
                &id,
                written.seq,
                1,
                FindingStatus::Supported,
                &human(),
                t0(),
                RULE
            )
            .await,
        Err(StoreError::SequenceConflict {
            expected: 1,
            current: 2
        })
    ));
    let entry = store
        .set_finding_status(
            &id,
            written.seq,
            2,
            FindingStatus::Supported,
            &human(),
            t0(),
            RULE,
        )
        .await
        .unwrap();
    assert_eq!(
        (entry.seq, entry.payload),
        (
            3,
            EntryPayload::FindingStatus {
                finding_seq: 1,
                status: FindingStatus::Supported
            }
        )
    );
}

#[sqlx::test]
async fn a_closed_investigation_refuses_new_work_and_completes_admitted_work(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let id = create(&store, 1).await;
    let running = store
        .begin_step(&id, &agent(), &step("r1"), t0(), RULE, patience())
        .await
        .unwrap()
        .entry;
    let found = store
        .append(&id, &agent(), &finding(), t0(), RULE)
        .await
        .unwrap()
        .entry;
    store
        .overwrite(
            &id,
            2,
            &human(),
            &Overwrite::Status(InvestigationStatus::Closed),
            t0(),
            RULE,
        )
        .await
        .unwrap();

    assert!(matches!(
        store.append(&id, &agent(), &note("late"), t0(), RULE).await,
        Err(StoreError::InvestigationClosed)
    ));
    assert!(matches!(
        store
            .begin_step(&id, &agent(), &step("r2"), t0(), RULE, patience())
            .await,
        Err(StoreError::InvestigationClosed)
    ));
    assert!(matches!(
        store
            .overwrite(&id, 3, &agent(), &Overwrite::Title("t".into()), t0(), RULE)
            .await,
        Err(StoreError::InvestigationClosed)
    ));
    assert!(matches!(
        store
            .set_finding_status(
                &id,
                found.seq,
                3,
                FindingStatus::Refuted,
                &agent(),
                t0(),
                RULE
            )
            .await,
        Err(StoreError::InvestigationClosed)
    ));
    assert_eq!(head_seq(&store, &id).await, 3);

    assert!(
        store
            .complete_step_until(
                &id,
                running.seq,
                &success(&result_id(1)),
                t0(),
                RULE,
                patience()
            )
            .await
            .unwrap()
    );
    assert_eq!(head_seq(&store, &id).await, 4);

    let later = t0() + Duration::days(2);
    let before = store.get(&id).await.unwrap().expect("the investigation");
    let log = store
        .read_since(&id, 0, 100)
        .await
        .unwrap()
        .unwrap()
        .entries;
    for expected in [4, 0] {
        assert!(matches!(
            store
                .overwrite(
                    &id,
                    expected,
                    &human(),
                    &Overwrite::Status(InvestigationStatus::Closed),
                    later,
                    RULE,
                )
                .await,
            Err(StoreError::InvestigationClosed)
        ));
    }
    assert_eq!(store.get(&id).await.unwrap(), Some(before));
    assert_eq!(
        store
            .read_since(&id, 0, 100)
            .await
            .unwrap()
            .unwrap()
            .entries,
        log
    );

    let reopened = store
        .overwrite(
            &id,
            4,
            &human(),
            &Overwrite::Status(InvestigationStatus::Open),
            later,
            RULE,
        )
        .await
        .unwrap();
    assert_eq!(reopened.entry.seq, 5);
    let closed = store
        .overwrite(
            &id,
            5,
            &human(),
            &Overwrite::Status(InvestigationStatus::Closed),
            later,
            RULE,
        )
        .await
        .unwrap();
    assert_eq!(closed.entry.seq, 6);
    let row = store.get(&id).await.unwrap().expect("the investigation");
    assert_eq!(row.status, InvestigationStatus::Closed);
    assert_eq!(row.retain_until, later + RULE.idle);
    assert_eq!(closed.investigation, row);
}

#[sqlx::test]
async fn read_since_pages_the_interval_with_more(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let id = create(&store, 1).await;
    for n in 1..=5 {
        store
            .append(&id, &agent(), &note(&format!("n{n}")), t0(), RULE)
            .await
            .unwrap();
    }

    let first = store.read_since(&id, 0, 2).await.unwrap().unwrap();
    let seqs = |page: &trawl_server::store::LogPage| {
        page.entries.iter().map(|e| e.seq).collect::<Vec<_>>()
    };
    assert_eq!(
        (seqs(&first), first.through_seq, first.more),
        (vec![1, 2], 2, true)
    );
    assert_eq!(first.investigation.seq, 5);
    assert_eq!(first.entries[0].payload, note("n1"));
    assert_eq!(first.entries[0].at, "2026-10-24T09:00:00.000000Z");

    let rest = store.read_since(&id, 2, 10).await.unwrap().unwrap();
    assert_eq!(
        (seqs(&rest), rest.through_seq, rest.more),
        (vec![3, 4, 5], 5, false)
    );
    let exact = store.read_since(&id, 2, 3).await.unwrap().unwrap();
    assert_eq!(
        (seqs(&exact), exact.through_seq, exact.more),
        (vec![3, 4, 5], 5, false)
    );
    let none = store.read_since(&id, 5, 10).await.unwrap().unwrap();
    assert_eq!(
        (seqs(&none), none.through_seq, none.more),
        (vec![], 5, false)
    );

    assert_eq!(store.read_since(&inv(9), 0, 10).await.unwrap(), None);
}

#[sqlx::test]
async fn activity_excludes_the_callers_own_entries(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let id = create(&store, 1).await;
    store
        .append(&id, &agent(), &note("a1"), t0(), RULE)
        .await
        .unwrap();
    store
        .append(&id, &human(), &note("h2"), t0(), RULE)
        .await
        .unwrap();
    store
        .append(&id, &agent(), &note("a3"), t0(), RULE)
        .await
        .unwrap();
    store
        .append(&id, &human(), &note("h4"), t0(), RULE)
        .await
        .unwrap();

    let for_agent = store
        .activity(&id, 0, agent().key_id, 10)
        .await
        .unwrap()
        .unwrap();
    let texts: Vec<_> = for_agent
        .entries
        .iter()
        .map(|e| e.payload.clone())
        .collect();
    assert_eq!(texts, [note("h2"), note("h4")]);
    assert_eq!((for_agent.through_seq, for_agent.more), (4, false));

    let bounded = store
        .activity(&id, 0, agent().key_id, 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(bounded.entries[0].payload, note("h2"));
    assert_eq!((bounded.through_seq, bounded.more), (2, true));

    let for_human = store
        .activity(&id, 1, human().key_id, 10)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(for_human.entries[0].payload, note("a3"));
    assert_eq!((for_human.entries.len(), for_human.through_seq), (1, 4));
}

#[sqlx::test]
async fn list_puts_open_first_then_most_recently_changed(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    for n in 1..=4 {
        create(&store, n).await;
    }
    for (n, hours) in [(1, 4), (2, 1), (3, 3), (4, 2)] {
        store
            .append(
                &inv(n),
                &agent(),
                &note("n"),
                t0() + Duration::hours(hours),
                RULE,
            )
            .await
            .unwrap();
    }
    store
        .overwrite(
            &inv(1),
            1,
            &agent(),
            &Overwrite::Status(InvestigationStatus::Closed),
            t0() + Duration::hours(5),
            RULE,
        )
        .await
        .unwrap();
    let listed: Vec<_> = store
        .list(10)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.id)
        .collect();
    assert_eq!(listed, [inv(3), inv(4), inv(2), inv(1)]);
    assert_eq!(store.list(2).await.unwrap().len(), 2);
}

#[sqlx::test]
async fn a_step_admission_waits_no_later_than_its_deadline(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let id = create(&store, 1).await;
    let mut held = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM investigations WHERE id = $1 FOR UPDATE")
        .bind(id.as_str())
        .execute(&mut *held)
        .await
        .unwrap();

    let soon = Deadline::after(std::time::Duration::from_millis(300));
    let refused = store
        .begin_step(&id, &agent(), &step("r1"), t0(), RULE, soon)
        .await;
    assert!(
        matches!(refused, Err(StoreError::WaitExpired)),
        "{refused:?}"
    );
    let stopped = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity
                 WHERE datname = current_database() AND wait_event_type = 'Lock'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            if waiting == 0 {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(stopped.is_ok(), "a session still waits on the lock");
    held.rollback().await.unwrap();
    assert_eq!(store.get(&id).await.unwrap().unwrap().seq, 0);

    let a_year = Deadline::after(std::time::Duration::from_hours(365 * 24));
    let begun = store
        .begin_step(&id, &agent(), &step("r2"), t0(), RULE, a_year)
        .await
        .unwrap()
        .entry;
    assert_eq!(begun.seq, 1);
}

#[path = "../../../fleet-auth/tests/support/answer_hold.rs"]
mod answer_hold;

#[sqlx::test]
async fn a_bounded_writes_begin_held_past_its_deadline_closes_its_session(pool: PgPool) {
    held_past_the_deadline(pool, b"BEGIN", false).await;
}

/// The same for the answer to the write's first statement after `BEGIN`:
/// the `set_config` that bounds the investigation's lock in Postgres.
#[sqlx::test]
async fn a_bounded_writes_statement_held_past_its_deadline_closes_its_session(pool: PgPool) {
    held_past_the_deadline(pool, b"set_config", false).await;
}

#[sqlx::test]
async fn a_bounded_writes_rollback_held_past_its_deadline_closes_its_session(pool: PgPool) {
    held_past_the_deadline(pool, b"ROLLBACK", true).await;
}

async fn held_past_the_deadline(pool: PgPool, pattern: &'static [u8], refused: bool) {
    let id = create(&InvestigationStore::new(pool.clone()), 1).await;
    let proxy = answer_hold::Proxy::start(&pool.connect_options()).await;
    let mut options = proxy.options(&pool.connect_options());
    let mut locked = None;
    if refused {
        options = options.options([("lock_timeout", "50ms")]);
        let mut holder = pool.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM investigations WHERE id = $1 FOR UPDATE")
            .bind(id.as_str())
            .execute(&mut *holder)
            .await
            .unwrap();
        locked = Some(holder);
    }
    #[expect(
        clippy::disallowed_methods,
        reason = "this pool is one session through the answer-hold proxy, which fixture_pool cannot build (ADR-0021 ruling 3)"
    )]
    let through = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    let held: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&through)
        .await
        .unwrap();
    let store = InvestigationStore::new(through.clone());

    proxy.hold_next(pattern);
    let deadline = Deadline::after(std::time::Duration::from_millis(500));
    let admission = {
        let id = id.clone();
        tokio::spawn(async move {
            store
                .begin_step(&id, &agent(), &step("r1"), t0(), RULE, deadline)
                .await
        })
    };
    proxy.holding().await;
    let answer = tokio::time::timeout_at(
        deadline.instant() + std::time::Duration::from_secs(1),
        admission,
    )
    .await
    .expect("the write awaited the held answer past its deadline")
    .unwrap();
    assert!(matches!(answer, Err(StoreError::WaitExpired)), "{answer:?}");
    tokio::time::timeout(std::time::Duration::from_secs(5), proxy.closed())
        .await
        .expect("the write's session was not closed while its answer was held");
    let give_up = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let alive: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE pid = $1)")
                .bind(held)
                .fetch_one(&pool)
                .await
                .unwrap();
        if !alive {
            break;
        }
        assert!(
            std::time::Instant::now() < give_up,
            "Postgres kept the closed session"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    proxy.release();
    if let Some(holder) = locked {
        holder.rollback().await.unwrap();
    }

    // One simple-protocol query: it starts the transaction it runs in
    // unless one is open already. (The extended protocol stamps a new
    // statement time at each message.)
    let row =
        sqlx::raw_sql("SELECT pg_backend_pid(), transaction_timestamp() = statement_timestamp()")
            .fetch_one(&through)
            .await
            .unwrap();
    let (pid, outside): (i32, bool) = (sqlx::Row::get(&row, 0), sqlx::Row::get(&row, 1));
    assert_ne!(pid, held, "the closed session came back to the pool");
    assert!(
        outside,
        "the pool's next statement ran inside a transaction"
    );
    let store = InvestigationStore::new(pool.clone());
    assert_eq!(
        store.get(&id).await.unwrap().unwrap().seq,
        0,
        "nothing written"
    );
}

#[sqlx::test]
async fn a_step_completes_once(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let id = create(&store, 1).await;
    let begun = store
        .begin_step(&id, &agent(), &step("r1"), t0(), RULE, patience())
        .await
        .unwrap()
        .entry;
    assert_eq!((begun.seq, begun.updated_seq), (1, 1));
    store
        .append(&id, &human(), &note("n"), t0(), RULE)
        .await
        .unwrap();

    let later = t0() + Duration::minutes(1);
    assert!(
        store
            .complete_step_until(&id, 1, &success(&result_id(1)), later, RULE, patience())
            .await
            .unwrap()
    );
    let row = store.get(&id).await.unwrap().unwrap();
    assert_eq!(
        (row.seq, row.updated_at, row.updated_by),
        (3, later, agent())
    );

    let since = store.read_since(&id, 2, 10).await.unwrap().unwrap();
    assert_eq!(since.entries.len(), 1);
    let entry = &since.entries[0];
    assert_eq!((entry.seq, entry.updated_seq), (1, 3));
    assert_eq!(entry.at, "2026-10-24T09:00:00.000000Z");
    let EntryPayload::Step {
        outcome,
        request_id,
        ..
    } = &entry.payload
    else {
        panic!("{entry:?}");
    };
    assert_eq!(
        (outcome.as_ref(), request_id.as_str()),
        (Some(&success(&result_id(1))), "r1")
    );
    let columns: (Option<String>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT outcome, outcome_code, result_id FROM investigation_log
         WHERE investigation_id = $1 AND seq = 1",
    )
    .bind(id.as_str())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(columns, (Some("success".into()), None, Some(result_id(1))));

    let refused = StepOutcome {
        outcome: StepOutcomeKind::Refused,
        code: Some(ErrorCode::EvidenceBudgetExceeded),
        result_id: None,
        rows: None,
        total_rows: None,
        duration_ms: None,
    };
    assert!(
        !store
            .complete_step_until(&id, 1, &refused, later, RULE, patience())
            .await
            .unwrap()
    );
    assert!(
        !store
            .complete_step_until(&id, 2, &refused, later, RULE, patience())
            .await
            .unwrap()
    );
    assert!(
        !store
            .complete_step_until(&id, 9, &refused, later, RULE, patience())
            .await
            .unwrap()
    );
    assert!(
        !store
            .complete_step_until(&inv(9), 1, &refused, later, RULE, patience())
            .await
            .unwrap()
    );
    assert_eq!(head_seq(&store, &id).await, 3);
}

#[sqlx::test]
async fn boot_interrupts_every_running_step_once(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let a = create(&store, 1).await;
    let b = create(&store, 2).await;
    for (id, request) in [(&a, "a1"), (&a, "a2"), (&b, "b1")] {
        store
            .begin_step(id, &agent(), &step(request), t0(), RULE, patience())
            .await
            .unwrap();
    }
    assert!(
        store
            .complete_step_until(&a, 1, &success(&result_id(1)), t0(), RULE, patience())
            .await
            .unwrap()
    );

    let boot = t0() + Duration::hours(1);
    assert_eq!(store.interrupt_running_steps(boot).await.unwrap(), 2);
    assert_eq!(store.interrupt_running_steps(boot).await.unwrap(), 0);
    let outcomes: Vec<(String, i64, Option<String>)> = sqlx::query_as(
        "SELECT investigation_id, seq, outcome FROM investigation_log ORDER BY 1, 2",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        outcomes,
        [
            (a.to_string(), 1, Some("success".into())),
            (a.to_string(), 2, Some("interrupted".into())),
            (b.to_string(), 1, Some("interrupted".into())),
        ]
    );
    assert_eq!(
        (head_seq(&store, &a).await, head_seq(&store, &b).await),
        (4, 2)
    );
}

#[sqlx::test]
async fn a_boot_interruption_leaves_the_evidence_clock_where_it_was(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let id = create(&store, 1).await;
    store
        .begin_step(&id, &agent(), &step("r1"), t0(), RULE, patience())
        .await
        .unwrap();
    let before = store.get(&id).await.unwrap().unwrap();

    let boot = t0() + Duration::days(1);
    assert_eq!(store.interrupt_running_steps(boot).await.unwrap(), 1);
    let after = store.get(&id).await.unwrap().unwrap();
    assert_eq!(after.seq, before.seq + 1);
    assert_eq!(
        (after.retain_until, after.retain_ceiling),
        (before.retain_until, before.retain_ceiling),
        "an interruption slid the evidence clock"
    );
    let outcome: Option<String> =
        sqlx::query_scalar("SELECT outcome FROM investigation_log WHERE seq = 1")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(outcome.as_deref(), Some("interrupted"));
}

#[sqlx::test]
async fn retention_slides_with_changes_stops_at_the_ceiling_and_extends(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let id = create(&store, 1).await;
    let deadlines = |store: InvestigationStore, id: InvestigationId| async move {
        let row = store.get(&id).await.unwrap().unwrap();
        (row.retain_until - t0(), row.retain_ceiling - t0())
    };

    store
        .append(&id, &agent(), &note("d1"), t0() + Duration::days(1), RULE)
        .await
        .unwrap();
    assert_eq!(
        deadlines(store.clone(), id.clone()).await,
        (Duration::days(8), Duration::days(30))
    );
    store
        .append(&id, &agent(), &note("d25"), t0() + Duration::days(25), RULE)
        .await
        .unwrap();
    assert_eq!(
        deadlines(store.clone(), id.clone()).await,
        (Duration::days(30), Duration::days(30))
    );
    store
        .append(&id, &agent(), &note("d2"), t0() + Duration::days(2), RULE)
        .await
        .unwrap();
    assert_eq!(
        deadlines(store.clone(), id.clone()).await,
        (Duration::days(30), Duration::days(30))
    );

    let operator = StoreActor {
        key_id: 1,
        prefix: "Op3rat0r".into(),
        name: "operator".into(),
    };
    assert!(matches!(
        store
            .extend(
                &id,
                2,
                t0() + Duration::days(40),
                &operator,
                t0() + Duration::days(26)
            )
            .await,
        Err(StoreError::SequenceConflict {
            expected: 2,
            current: 3
        })
    ));
    let extended = store
        .extend(
            &id,
            3,
            t0() + Duration::days(40),
            &operator,
            t0() + Duration::days(26),
        )
        .await
        .unwrap();
    assert_eq!((extended.seq, extended.updated_by), (4, operator.clone()));
    assert_eq!(
        deadlines(store.clone(), id.clone()).await,
        (Duration::days(40), Duration::days(40))
    );
    store
        .extend(
            &id,
            4,
            t0() + Duration::days(35),
            &operator,
            t0() + Duration::days(26),
        )
        .await
        .unwrap();
    assert_eq!(
        deadlines(store.clone(), id.clone()).await,
        (Duration::days(40), Duration::days(40))
    );
    store
        .append(&id, &agent(), &note("d36"), t0() + Duration::days(36), RULE)
        .await
        .unwrap();
    assert_eq!(
        deadlines(store.clone(), id.clone()).await,
        (Duration::days(40), Duration::days(40))
    );

    let before = store.get(&id).await.unwrap().unwrap();
    store.read_since(&id, 0, 10).await.unwrap();
    let _ = store
        .overwrite(
            &id,
            0,
            &agent(),
            &Overwrite::Title("x".into()),
            t0() + Duration::days(37),
            RULE,
        )
        .await
        .unwrap_err();
    assert_eq!(store.get(&id).await.unwrap().unwrap(), before);
}

fn keep(result: &str) -> EntryPayload {
    EntryPayload::Keep {
        result_id: result.into(),
        rows: vec![0],
        reason: "the first 502".into(),
    }
}

#[sqlx::test]
async fn promote_succeeds_once_and_only_for_the_owners_live_temporary_result(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let results = ResultsStore::new(pool.clone());
    let a = create(&store, 1).await;
    let b = create(&store, 2).await;
    let live = capture(1, 7, Duration::minutes(1), 100);
    let due = capture(2, 7, Duration::minutes(15), 100); // expires exactly at T0
    for row in [&live, &due] {
        insert(&results, row).await;
    }
    let other_key = StoreActor {
        key_id: 8,
        ..agent()
    };
    let cite = |actor: StoreActor, into: InvestigationId, result: String| {
        let store = store.clone();
        async move {
            store
                .append_citing(
                    &into,
                    &actor,
                    &keep(&result),
                    &[&result],
                    t0(),
                    RULE,
                    patience(),
                )
                .await
        }
    };

    assert_eq!(
        cite(other_key, a.clone(), live.id.clone()).await.unwrap(),
        Citing::NotCitable(live.id.clone())
    );
    assert_eq!(
        cite(agent(), a.clone(), due.id.clone()).await.unwrap(),
        Citing::NotCitable(due.id.clone())
    );
    assert!(matches!(
        cite(agent(), inv(9), live.id.clone()).await,
        Err(StoreError::InvestigationNotFound)
    ));
    assert_eq!(
        store.get(&a).await.unwrap().unwrap().seq,
        0,
        "nothing written"
    );

    let Citing::Appended(first) = cite(agent(), a.clone(), live.id.clone()).await.unwrap() else {
        panic!("the owner's live result is promoted");
    };
    assert_eq!(first.entry.seq, 1);
    let Citing::Appended(second) = cite(agent(), a.clone(), live.id.clone()).await.unwrap() else {
        panic!("a result kept by this investigation is cited as it is");
    };
    assert_eq!(second.entry.seq, 2);
    assert_eq!(
        cite(agent(), b.clone(), live.id.clone()).await.unwrap(),
        Citing::KeptElsewhere(live.id.clone())
    );
    assert_eq!(store.get(&b).await.unwrap().unwrap().seq, 0);

    let row = results.get(&live.id, 7).await.unwrap().unwrap();
    assert_eq!(
        (row.state, row.expires_at, row.investigation_id),
        (ResultState::Kept, None, Some(a))
    );
    assert_eq!(state_of(&pool, &due.id).await.0, "temporary");
}

fn finding_citing(results: &[&str]) -> EntryPayload {
    EntryPayload::Finding {
        statement: "the upstream pool is exhausted".into(),
        status: FindingStatus::Hypothesis,
        references: results
            .iter()
            .map(|result| EvidenceRef {
                result_id: (*result).into(),
                row: 0,
            })
            .collect(),
        counterevidence: vec![],
        remaining_question: None,
    }
}

async fn hold_result(pool: &PgPool, id: &str) -> (sqlx::PgConnection, i32) {
    let mut holder = pool.acquire().await.unwrap().detach();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut holder)
        .await
        .unwrap();
    sqlx::query("BEGIN").execute(&mut holder).await.unwrap();
    sqlx::query("SELECT 1 FROM captured_results WHERE id = $1 FOR UPDATE")
        .bind(id)
        .execute(&mut holder)
        .await
        .unwrap();
    (holder, pid)
}

/// Wait, bounded, until `count` promotions wait on a result's row lock
/// that session `released` no longer holds: each has moved past the row
/// that session held and waits on another.
async fn promotions_waiting_past(probe: &PgPool, released: i32, count: i64) {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity
                 WHERE datname = current_database() AND wait_event_type = 'Lock'
                   AND query LIKE 'UPDATE captured_results%'
                   AND cardinality(pg_blocking_pids(pid)) > 0
                   AND NOT $1 = ANY(pg_blocking_pids(pid))",
            )
            .bind(released)
            .fetch_one(probe)
            .await
            .unwrap();
            if waiting == count {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the promotions queue behind the remaining lock");
}

/// The held rows choose the interleaving a caller-order lock would
/// deadlock in: the `[a, b]` writer takes `a` and waits on `b` while the
/// `[b, a]` writer waits to take `b` first.
#[sqlx::test]
async fn citations_in_opposite_orders_lock_their_results_in_one_order(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let results = ResultsStore::new(pool.clone());
    let first = create(&store, 1).await;
    let second = create(&store, 2).await;
    let a = capture(1, 7, Duration::minutes(1), 100);
    let b = capture(2, 7, Duration::minutes(1), 100);
    for row in [&a, &b] {
        insert(&results, row).await;
    }
    let cite = |into: InvestigationId, order: [String; 2]| {
        let store = store.clone();
        async move {
            let order: Vec<&str> = order.iter().map(String::as_str).collect();
            store
                .append_citing(
                    &into,
                    &agent(),
                    &finding_citing(&order),
                    &order,
                    t0(),
                    RULE,
                    patience(),
                )
                .await
        }
    };

    let (mut holds_a, a_holder) = hold_result(&pool, &a.id).await;
    let (mut holds_b, _) = hold_result(&pool, &b.id).await;
    let forward = tokio::spawn(cite(first.clone(), [a.id.clone(), b.id.clone()]));
    lock_waits(&pool, "UPDATE captured_results%", 1).await;
    let reversed = tokio::spawn(cite(second.clone(), [b.id.clone(), a.id.clone()]));
    lock_waits(&pool, "UPDATE captured_results%", 2).await;
    sqlx::query("COMMIT").execute(&mut holds_a).await.unwrap();
    promotions_waiting_past(&pool, a_holder, 2).await;
    sqlx::query("COMMIT").execute(&mut holds_b).await.unwrap();

    let forward = forward.await.unwrap();
    let reversed = reversed.await.unwrap();
    assert!(
        matches!(forward, Ok(Citing::Appended(_))),
        "the first writer commits: {forward:?}"
    );
    assert_eq!(
        reversed.expect("the second writer is refused, not a deadlock victim"),
        Citing::KeptElsewhere(a.id.clone())
    );
    for result in [&a.id, &b.id] {
        let row = results.get(result, 7).await.unwrap().unwrap();
        assert_eq!(
            (row.state, row.investigation_id),
            (ResultState::Kept, Some(first.clone()))
        );
    }
    assert_eq!(head_seq(&store, &second).await, 0, "nothing written");
}

/// Run a bulk expiry at `now` beside a promotion that waits on a held
/// result, then release the hold. Both answers are returned with whether the
/// expiry finished before the release.
async fn expiry_beside_a_waiting_promotion(
    pool: &PgPool,
    results: &ResultsStore,
    mut holder: sqlx::PgConnection,
    cite: tokio::task::JoinHandle<Result<Citing, StoreError>>,
    now: DateTime<Utc>,
) -> (
    bool,
    Result<Vec<String>, StoreError>,
    Result<Citing, StoreError>,
) {
    lock_waits(pool, "UPDATE captured_results%", 1).await;
    let mut expiry = tokio::spawn({
        let results = results.clone();
        async move { results.expire_due(now).await }
    });
    let finished = tokio::select! {
        expired = &mut expiry => Some(expired.unwrap()),
        () = lock_waits(pool, "%captured_results%", 2) => None,
    };
    let before_release = finished.is_some();
    sqlx::query("COMMIT").execute(&mut holder).await.unwrap();
    let expired = match finished {
        Some(expired) => expired,
        None => expiry.await.unwrap(),
    };
    let expired = expired.map(|files| files.into_iter().map(|file| file.id).collect());
    (before_release, expired, cite.await.unwrap())
}

fn spawn_cite(
    store: &InvestigationStore,
    into: &InvestigationId,
    a: &str,
    b: &str,
) -> tokio::task::JoinHandle<Result<Citing, StoreError>> {
    let store = store.clone();
    let into = into.clone();
    let order = [a.to_owned(), b.to_owned()];
    tokio::spawn(async move {
        let order: Vec<&str> = order.iter().map(String::as_str).collect();
        store
            .append_citing(
                &into,
                &agent(),
                &finding_citing(&order),
                &order,
                t0(),
                RULE,
                patience(),
            )
            .await
    })
}

/// The held row chooses the interleaving an expiry that locks in scan
/// order deadlocks in: a promotion of `[a, b]` queues on `a`, and the
/// expiry reaches `b` first (made first, so first on the heap, and due
/// first) and takes it before it reaches `a`.
#[sqlx::test]
async fn bulk_expiry_never_deadlocks_a_sorted_promotion(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let results = ResultsStore::new(pool.clone());
    let into = create(&store, 1).await;
    let b = capture(2, 7, Duration::minutes(2), 100);
    let a = capture(1, 7, Duration::minutes(1), 100);
    for row in [&b, &a] {
        insert(&results, row).await;
    }
    let due = t0() + Duration::minutes(15);

    let (holds_a, _) = hold_result(&pool, &a.id).await;
    let cite = spawn_cite(&store, &into, &a.id, &b.id);
    let (_, expired, cited) =
        expiry_beside_a_waiting_promotion(&pool, &results, holds_a, cite, due).await;

    assert_eq!(
        expired.expect("the expiry is no deadlock victim"),
        std::slice::from_ref(&b.id)
    );
    assert_eq!(
        cited.expect("the promotion is no deadlock victim"),
        Citing::NotCitable(b.id.clone())
    );
    assert_eq!(head_seq(&store, &into).await, 0, "nothing written");
    let next: Vec<String> = results
        .expire_due(due)
        .await
        .unwrap()
        .into_iter()
        .map(|file| file.id)
        .collect();
    assert_eq!(
        next,
        std::slice::from_ref(&a.id),
        "the skipped row goes at the next pass"
    );
}

#[sqlx::test]
async fn bulk_expiry_skips_the_rows_a_promotion_holds(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let results = ResultsStore::new(pool.clone());
    let into = create(&store, 1).await;
    let c = capture(3, 7, Duration::minutes(3), 100);
    let b = capture(2, 7, Duration::minutes(2), 100);
    let a = capture(1, 7, Duration::minutes(1), 100);
    for row in [&c, &b, &a] {
        insert(&results, row).await;
    }
    let due = t0() + Duration::minutes(15);

    let (holds_b, _) = hold_result(&pool, &b.id).await;
    let cite = spawn_cite(&store, &into, &a.id, &b.id);
    let (before_release, expired, cited) =
        expiry_beside_a_waiting_promotion(&pool, &results, holds_b, cite, due).await;

    assert!(before_release, "the expiry waits on no promotion");
    assert_eq!(expired.unwrap(), std::slice::from_ref(&c.id));
    assert!(
        matches!(cited, Ok(Citing::Appended(_))),
        "the promotion commits: {cited:?}"
    );
    for result in [&a.id, &b.id] {
        let row = results.get(result, 7).await.unwrap().unwrap();
        assert_eq!(
            (row.state, row.investigation_id),
            (ResultState::Kept, Some(into.clone()))
        );
    }
    assert!(results.expire_due(due).await.unwrap().is_empty());
}

#[sqlx::test]
async fn a_result_whose_file_is_missing_is_not_promoted(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let results = ResultsStore::new(pool.clone());
    let id = create(&store, 1).await;
    let missing = capture(1, 7, Duration::minutes(1), 100);
    insert(&results, &missing).await;
    assert!(results.mark_file_missing(&missing.id).await.unwrap());

    let cited = store
        .append_citing(
            &id,
            &agent(),
            &keep(&missing.id),
            &[&missing.id],
            t0(),
            RULE,
            patience(),
        )
        .await
        .unwrap();
    assert_eq!(cited, Citing::NotCitable(missing.id.clone()));
    assert_eq!(head_seq(&store, &id).await, 0, "nothing written");
    let row = results.get(&missing.id, 7).await.unwrap().unwrap();
    assert_eq!(
        (row.state, row.investigation_id, row.file_missing),
        (ResultState::Temporary, None, true)
    );
}

#[sqlx::test]
async fn kept_rows_leave_the_quota_and_stay_live_for_reconciliation(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let results = ResultsStore::new(pool.clone());
    let id = create(&store, 1).await;
    let kept = capture(1, 7, Duration::minutes(1), 1000);
    let temporary = capture(2, 7, Duration::minutes(2), 10);
    let attached = NewCapture {
        investigation_id: Some(id.clone()),
        ..capture(3, 9, Duration::zero(), 500)
    };
    for row in [&kept, &temporary, &attached] {
        insert(&results, row).await;
    }
    assert!(
        results
            .promote_unlogged(&kept.id, 7, &id, t0())
            .await
            .unwrap()
    );

    assert_eq!(
        results.usage(7, t0()).await.unwrap(),
        Usage {
            results: 1,
            bytes: 10
        }
    );
    assert_eq!(results.usage(9, t0()).await.unwrap(), Usage::default());
    assert_eq!(
        results.installation_usage(t0()).await.unwrap(),
        Usage {
            results: 1,
            bytes: 10
        }
    );
    let listed: Vec<_> = results
        .list(7, t0())
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.id)
        .collect();
    assert_eq!(listed, [temporary.id.as_str()]);
    assert_eq!(results.live_keys(t0()).await.unwrap(), [7]);
    let pruned = results.prune_oldest(7, 0, 0, t0()).await.unwrap();
    assert_eq!(pruned.len(), 1);
    assert_eq!(pruned[0].id, temporary.id);
    assert!(
        results
            .prune_oldest_installation(0, 0, t0())
            .await
            .unwrap()
            .is_empty()
    );
    let mut live = results.live_ids().await.unwrap();
    live.sort();
    assert_eq!(live, [(kept.id.clone(), 1000), (attached.id.clone(), 500)]);
    assert!(
        results
            .expire_due(t0() + Duration::days(1))
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(results.live_ids().await.unwrap().len(), 2);
}

#[sqlx::test]
async fn evidence_usage_counts_each_kept_file_once(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let results = ResultsStore::new(pool.clone());
    let a = create(&store, 1).await;
    let b = create(&store, 2).await;
    let rows = [
        (1, Some(&a), 100),
        (2, Some(&a), 200),
        (3, Some(&b), 400),
        (4, None, 800),
    ];
    for (n, investigation, bytes) in rows {
        insert(
            &results,
            &NewCapture {
                investigation_id: investigation.cloned(),
                ..capture(n, 7, Duration::zero(), bytes)
            },
        )
        .await;
    }
    assert_eq!(store.evidence_usage(&a).await.unwrap(), 300);
    assert_eq!(store.evidence_usage(&b).await.unwrap(), 400);
    assert_eq!(store.evidence_usage(&inv(9)).await.unwrap(), 0);
    assert_eq!(store.installation_evidence_usage().await.unwrap(), 700);

    let pruned = results
        .prune_evidence(t0() + Duration::days(7))
        .await
        .unwrap();
    let mut ids: Vec<_> = pruned.iter().map(|file| file.id.clone()).collect();
    ids.sort();
    assert_eq!(ids, [result_id(1), result_id(2), result_id(3)]);
    assert_eq!(store.installation_evidence_usage().await.unwrap(), 0);
}

#[sqlx::test]
async fn live_evidence_usage_skips_a_due_investigations_rows(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let results = ResultsStore::new(pool.clone());
    // Due at T0 + 7 days.
    let a = create(&store, 1).await;
    let outcome = store
        .create_if_absent(&NewInvestigation {
            retain_until: t0() + Duration::days(8),
            ..new_investigation(2, agent(), "504s")
        })
        .await
        .unwrap();
    assert!(matches!(outcome, CreateOutcome::Created(_)), "{outcome:?}");
    let b = inv(2);
    for (n, investigation, bytes) in [(1, &a, 100), (2, &b, 400)] {
        insert(
            &results,
            &NewCapture {
                investigation_id: Some(investigation.clone()),
                ..capture(n, 7, Duration::zero(), bytes)
            },
        )
        .await;
    }

    let before = t0() + Duration::days(7) - Duration::microseconds(1);
    assert_eq!(store.live_evidence_usage(&a, before).await.unwrap(), 100);
    assert_eq!(store.live_evidence_usage(&b, before).await.unwrap(), 400);
    assert_eq!(
        store
            .live_installation_evidence_usage(before)
            .await
            .unwrap(),
        500
    );

    let due = t0() + Duration::days(7);
    assert_eq!(
        store.live_evidence_usage(&a, due).await.unwrap(),
        0,
        "due at its deadline"
    );
    assert_eq!(store.live_evidence_usage(&b, due).await.unwrap(), 400);
    assert_eq!(
        store.live_installation_evidence_usage(due).await.unwrap(),
        400
    );
    assert_eq!(store.evidence_usage(&a).await.unwrap(), 100, "not pruned");
    assert_eq!(store.installation_evidence_usage().await.unwrap(), 500);

    results.prune_evidence(due).await.unwrap();
    assert_eq!(store.evidence_usage(&a).await.unwrap(), 0);
    assert_eq!(store.installation_evidence_usage().await.unwrap(), 400);
}

#[sqlx::test]
async fn a_read_ends_one_investigation_s_evidence_only_once_its_deadline_passed(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let results = ResultsStore::new(pool.clone());
    let id = create(&store, 1).await;
    let other = create(&store, 2).await;
    let row = NewCapture {
        investigation_id: Some(id.clone()),
        ..capture(1, 7, Duration::zero(), 100)
    };
    let beside = NewCapture {
        investigation_id: Some(other.clone()),
        ..capture(2, 7, Duration::zero(), 100)
    };
    insert(&results, &row).await;
    insert(&results, &beside).await;
    let first = t0() + Duration::days(7);
    store
        .append(&id, &agent(), &note("n"), t0() + Duration::days(1), RULE)
        .await
        .unwrap();

    assert_eq!(store.end_evidence_if_due(&id, first).await.unwrap(), None);
    assert_eq!(state_of(&pool, &row.id).await.0, "kept");

    let slid = t0() + Duration::days(8);
    let files = store.end_evidence_if_due(&id, slid).await.unwrap().unwrap();
    assert_eq!(
        files
            .iter()
            .map(|f| (f.id.as_str(), f.file_bytes))
            .collect::<Vec<_>>(),
        [(row.id.as_str(), 100)]
    );
    assert_eq!(
        state_of(&pool, &row.id).await,
        ("pruned".into(), Some(slid), Some(slid))
    );
    assert_eq!(state_of(&pool, &beside.id).await.0, "kept");
    assert_eq!(
        store.end_evidence_if_due(&id, slid).await.unwrap(),
        Some(vec![])
    );
    assert_eq!(
        store.end_evidence_if_due(&inv(9), slid).await.unwrap(),
        None
    );
}

#[sqlx::test]
async fn pruned_evidence_stays_with_its_investigation_until_deleted(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let results = ResultsStore::new(pool.clone());
    let stale = create(&store, 1).await;
    let fresh = create(&store, 2).await;
    store
        .append(&fresh, &agent(), &note("n"), t0() + Duration::days(3), RULE)
        .await
        .unwrap();
    let old = NewCapture {
        investigation_id: Some(stale.clone()),
        ..capture(1, 7, Duration::zero(), 100)
    };
    let young = NewCapture {
        investigation_id: Some(fresh.clone()),
        ..capture(2, 7, Duration::zero(), 200)
    };
    let tombstone = capture(3, 7, Duration::minutes(20), 10);
    for row in [&old, &young, &tombstone] {
        insert(&results, row).await;
    }
    assert!(results.mark_expired(&tombstone.id, t0()).await.unwrap());

    let deadline = t0() + Duration::days(7);
    assert!(
        results
            .prune_evidence(deadline - Duration::seconds(1))
            .await
            .unwrap()
            .is_empty()
    );
    let pruned = results.prune_evidence(deadline).await.unwrap();
    assert_eq!(
        pruned
            .iter()
            .map(|f| (f.id.as_str(), f.file_bytes))
            .collect::<Vec<_>>(),
        [(old.id.as_str(), 100)]
    );
    assert_eq!(
        state_of(&pool, &old.id).await,
        ("pruned".into(), Some(deadline), Some(deadline))
    );
    assert!(results.prune_evidence(deadline).await.unwrap().is_empty());
    assert_eq!(state_of(&pool, &young.id).await.0, "kept");

    let much_later = t0() + Duration::days(365);
    assert_eq!(results.delete_tombstones(much_later).await.unwrap(), 1);
    assert_eq!(state_of(&pool, &old.id).await.0, "pruned");
    let row = results.get(&old.id, 7).await.unwrap().unwrap();
    assert_eq!(row.investigation_id.as_ref(), Some(&stale));

    store
        .begin_step(&fresh, &agent(), &step("r"), t0(), RULE, patience())
        .await
        .unwrap();
    assert_eq!(
        store.delete(&fresh, much_later).await.unwrap(),
        DeleteOutcome::StepsRunning
    );
    assert_eq!(state_of(&pool, &young.id).await.0, "kept");
    store
        .complete_step_until(&fresh, 2, &success(&young.id), t0(), RULE, patience())
        .await
        .unwrap();

    let DeleteOutcome::Deleted(files) = store.delete(&fresh, much_later).await.unwrap() else {
        panic!("the delete runs");
    };
    assert_eq!(
        files
            .iter()
            .map(|f| (f.id.as_str(), f.file_bytes))
            .collect::<Vec<_>>(),
        [(young.id.as_str(), 200)]
    );
    assert_eq!(
        state_of(&pool, &young.id).await,
        ("pruned".into(), Some(much_later), Some(much_later))
    );
    assert_eq!(store.get(&fresh).await.unwrap(), None);
    let log: i64 =
        sqlx::query_scalar("SELECT count(*) FROM investigation_log WHERE investigation_id = $1")
            .bind(fresh.as_str())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(log, 0);
    assert_eq!(
        store.delete(&fresh, much_later).await.unwrap(),
        DeleteOutcome::NotFound
    );

    assert_eq!(
        results.delete_tombstones(much_later).await.unwrap(),
        1,
        "the deleted investigation's row is gone at its own gone_at"
    );
    assert_eq!(
        store.delete(&stale, much_later).await.unwrap(),
        DeleteOutcome::Deleted(vec![])
    );
    assert_eq!(results.delete_tombstones(much_later).await.unwrap(), 1);
}

/// The extension is made a second before the deadline: one made at it is
/// itself due, and the due-write rule prunes first.
#[sqlx::test]
async fn an_extension_committed_while_the_prune_waits_keeps_the_evidence(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let results = ResultsStore::new(pool.clone());
    let extended = create(&store, 1).await;
    let due = create(&store, 2).await;
    let kept = NewCapture {
        investigation_id: Some(extended.clone()),
        ..capture(1, 7, Duration::zero(), 100)
    };
    let other = NewCapture {
        investigation_id: Some(due.clone()),
        ..capture(2, 7, Duration::zero(), 200)
    };
    insert(&results, &kept).await;
    insert(&results, &other).await;
    let deadline = t0() + Duration::days(7);
    let later = t0() + Duration::days(60);

    let mut holder = pool.acquire().await.unwrap().detach();
    let mut held = holder.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM investigations WHERE id = $1 FOR UPDATE")
        .bind(extended.as_str())
        .execute(&mut *held)
        .await
        .unwrap();
    let extending = tokio::spawn({
        let store = store.clone();
        let extended = extended.clone();
        let before = deadline - Duration::seconds(1);
        async move { store.extend(&extended, 0, later, &human(), before).await }
    });
    writers_waiting(&pool, 1).await;
    let pruning = tokio::spawn({
        let results = results.clone();
        async move { results.prune_evidence(deadline).await }
    });
    prunes_waiting(&pool, 1).await;
    held.commit().await.unwrap();

    let row = extending.await.unwrap().expect("the extension commits");
    assert_eq!(row.retain_until, later);
    let pruned = pruning.await.unwrap().expect("the prune commits");
    assert_eq!(
        pruned
            .iter()
            .map(|f| (f.id.as_str(), f.file_bytes))
            .collect::<Vec<_>>(),
        [(other.id.as_str(), 200)]
    );
    assert_eq!(state_of(&pool, &kept.id).await, ("kept".into(), None, None));
    assert_eq!(
        state_of(&pool, &other.id).await,
        ("pruned".into(), Some(deadline), Some(deadline))
    );
}

#[sqlx::test]
async fn an_extension_behind_the_prune_arrives_too_late(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let results = ResultsStore::new(pool.clone());
    let id = create(&store, 1).await;
    let kept = NewCapture {
        investigation_id: Some(id.clone()),
        ..capture(1, 7, Duration::zero(), 100)
    };
    insert(&results, &kept).await;
    let deadline = t0() + Duration::days(7);
    let later = t0() + Duration::days(60);

    let mut holder = pool.acquire().await.unwrap().detach();
    let mut held = holder.begin().await.unwrap();
    let pruned = ResultsStore::prune_evidence_in(&mut held, deadline)
        .await
        .unwrap();
    assert_eq!(
        pruned
            .iter()
            .map(|f| (f.id.as_str(), f.file_bytes))
            .collect::<Vec<_>>(),
        [(kept.id.as_str(), 100)]
    );
    let extending = tokio::spawn({
        let store = store.clone();
        let id = id.clone();
        async move { store.extend(&id, 0, later, &human(), deadline).await }
    });
    writers_waiting(&pool, 1).await;
    held.commit().await.unwrap();

    let row = extending.await.unwrap().expect("the extension commits");
    assert_eq!(row.retain_until, later);
    assert_eq!(
        state_of(&pool, &kept.id).await,
        ("pruned".into(), Some(deadline), Some(deadline))
    );
    assert!(results.prune_evidence(later).await.unwrap().is_empty());
}

fn deadline() -> DateTime<Utc> {
    t0() + Duration::days(7)
}

async fn kept_past_deadline(pool: &PgPool, at: DateTime<Utc>) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM captured_results c JOIN investigations i
           ON c.investigation_id = i.id
         WHERE c.state = 'kept' AND i.retain_until <= $1",
    )
    .bind(at)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[sqlx::test]
async fn a_note_on_a_due_investigation_prunes_its_evidence_before_it_slides(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let results = ResultsStore::new(pool.clone());
    let id = create(&store, 1).await;
    let old = NewCapture {
        investigation_id: Some(id.clone()),
        ..capture(1, 7, Duration::zero(), 100)
    };
    insert(&results, &old).await;

    let later = deadline() + Duration::days(1);
    let appended = store
        .append(&id, &agent(), &note("late"), later, RULE)
        .await
        .unwrap();
    assert_eq!(
        appended
            .pruned
            .iter()
            .map(|f| (f.id.as_str(), f.file_bytes))
            .collect::<Vec<_>>(),
        [(old.id.as_str(), 100)]
    );
    assert_eq!(
        state_of(&pool, &old.id).await,
        ("pruned".into(), Some(deadline()), Some(deadline()))
    );
    let row = store.get(&id).await.unwrap().unwrap();
    assert_eq!(row.retain_until, later + Duration::days(7));
    assert!(results.prune_evidence(later).await.unwrap().is_empty());
}

#[sqlx::test]
async fn a_promotion_behind_the_prune_attaches_into_the_window_it_slides(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let results = ResultsStore::new(pool.clone());
    let id = create(&store, 1).await;
    let old = NewCapture {
        investigation_id: Some(id.clone()),
        ..capture(1, 7, Duration::zero(), 100)
    };
    let fresh = capture(2, 7, -Duration::days(7), 200); // live at the deadline
    insert(&results, &old).await;
    insert(&results, &fresh).await;

    let mut holder = pool.acquire().await.unwrap().detach();
    let mut held = holder.begin().await.unwrap();
    let pruned = ResultsStore::prune_evidence_in(&mut held, deadline())
        .await
        .unwrap();
    assert_eq!(
        pruned
            .iter()
            .map(|f| (f.id.as_str(), f.file_bytes))
            .collect::<Vec<_>>(),
        [(old.id.as_str(), 100)]
    );
    let promoting = tokio::spawn({
        let store = store.clone();
        let (id, fresh) = (id.clone(), fresh.id.clone());
        async move {
            store
                .append_citing(
                    &id,
                    &agent(),
                    &keep(&fresh),
                    &[&fresh],
                    deadline(),
                    RULE,
                    patience(),
                )
                .await
        }
    });
    writers_waiting(&pool, 1).await;
    held.commit().await.unwrap();

    let Citing::Appended(appended) = promoting.await.unwrap().unwrap() else {
        panic!("the promotion commits");
    };
    assert!(
        appended.pruned.is_empty(),
        "the prune took the old evidence"
    );
    assert_eq!(
        state_of(&pool, &old.id).await,
        ("pruned".into(), Some(deadline()), Some(deadline()))
    );
    assert_eq!(
        state_of(&pool, &fresh.id).await,
        ("kept".into(), None, None)
    );
    let row = store.get(&id).await.unwrap().unwrap();
    assert_eq!(row.retain_until, deadline() + Duration::days(7));
    assert_eq!(kept_past_deadline(&pool, deadline()).await, 0);
}

#[sqlx::test]
async fn a_kept_insert_behind_the_prune_attaches_into_the_window_it_slides(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let results = ResultsStore::new(pool.clone());
    let id = create(&store, 1).await;
    store
        .begin_step(&id, &agent(), &step("r1"), t0(), RULE, patience())
        .await
        .unwrap();
    let old = NewCapture {
        investigation_id: Some(id.clone()),
        ..capture(1, 7, Duration::zero(), 100)
    };
    insert(&results, &old).await;
    let new = NewCapture {
        investigation_id: Some(id.clone()),
        ..capture(2, 7, -Duration::days(7), 300) // created at the deadline
    };

    let mut holder = pool.acquire().await.unwrap().detach();
    let mut held = holder.begin().await.unwrap();
    let pruned = ResultsStore::prune_evidence_in(&mut held, deadline())
        .await
        .unwrap();
    assert_eq!(pruned.len(), 1);
    let inserting = tokio::spawn({
        let results = results.clone();
        let new = new.clone();
        async move {
            let outcome = success(&new.id);
            let step = KeptStep {
                seq: 1,
                outcome: &outcome,
                retention: RULE,
            };
            results.insert_kept(&new, step).await
        }
    });
    writers_waiting(&pool, 1).await;
    held.commit().await.unwrap();

    assert_eq!(
        inserting.await.unwrap().unwrap(),
        KeptInsert::Inserted { pruned: vec![] }
    );
    assert_eq!(
        state_of(&pool, &old.id).await,
        ("pruned".into(), Some(deadline()), Some(deadline()))
    );
    assert_eq!(state_of(&pool, &new.id).await, ("kept".into(), None, None));
    let row = store.get(&id).await.unwrap().unwrap();
    assert_eq!(
        (row.seq, row.retain_until),
        (2, deadline() + Duration::days(7))
    );
    let page = store.read_since(&id, 0, 10).await.unwrap().unwrap();
    let EntryPayload::Step { outcome, .. } = &page.entries[0].payload else {
        panic!("the step");
    };
    assert_eq!(
        outcome.as_ref().map(|o| o.outcome),
        Some(StepOutcomeKind::Success)
    );
    assert_eq!(kept_past_deadline(&pool, deadline()).await, 0);
}

/// The investigation's deadline is pinned at its ceiling, so the promotion's
/// write cannot slide it.
#[sqlx::test]
async fn a_promotion_ahead_of_the_prune_at_its_ceiling_is_pruned_with_the_rest(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let results = ResultsStore::new(pool.clone());
    let pinned = NewInvestigation {
        retain_until: deadline(),
        retain_ceiling: deadline(),
        ..new_investigation(1, agent(), "502s")
    };
    assert!(matches!(
        store.create_if_absent(&pinned).await.unwrap(),
        CreateOutcome::Created(_)
    ));
    let id = inv(1);
    let old = NewCapture {
        investigation_id: Some(id.clone()),
        ..capture(1, 7, Duration::zero(), 100)
    };
    let fresh = capture(2, 7, -Duration::days(7), 200);
    insert(&results, &old).await;
    insert(&results, &fresh).await;

    let mut holder = pool.acquire().await.unwrap().detach();
    let mut held = holder.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM investigations WHERE id = $1 FOR UPDATE")
        .bind(id.as_str())
        .execute(&mut *held)
        .await
        .unwrap();
    let before = deadline() - Duration::seconds(1);
    let promoting = tokio::spawn({
        let store = store.clone();
        let (id, fresh) = (id.clone(), fresh.id.clone());
        async move {
            store
                .append_citing(
                    &id,
                    &agent(),
                    &keep(&fresh),
                    &[&fresh],
                    before,
                    RULE,
                    patience(),
                )
                .await
        }
    });
    writers_waiting(&pool, 1).await;
    let pruning = tokio::spawn({
        let results = results.clone();
        async move { results.prune_evidence(deadline()).await }
    });
    prunes_waiting(&pool, 1).await;
    held.commit().await.unwrap();

    let Citing::Appended(appended) = promoting.await.unwrap().unwrap() else {
        panic!("the promotion commits first");
    };
    assert!(appended.pruned.is_empty());
    assert_eq!(
        store.get(&id).await.unwrap().unwrap().retain_until,
        deadline(),
        "the ceiling holds the deadline"
    );
    let mut pruned: Vec<_> = pruning
        .await
        .unwrap()
        .unwrap()
        .into_iter()
        .map(|f| (f.id, f.file_bytes))
        .collect();
    pruned.sort();
    assert_eq!(pruned, [(old.id.clone(), 100), (fresh.id.clone(), 200)]);
    assert_eq!(
        state_of(&pool, &fresh.id).await,
        ("pruned".into(), Some(deadline()), Some(deadline()))
    );
    assert_eq!(kept_past_deadline(&pool, deadline()).await, 0);
}

fn gate_at(results: &ResultsStore, now: DateTime<Utc>) -> (CaptureGate, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let root = Arc::new(ResultsRoot::open_apart_from(&dir.path().join("results"), &[]).unwrap());
    let gate = CaptureGate::new(
        &CaptureConfig::default(),
        results.clone(),
        root,
        ResultsClock::fixed(now),
    );
    (gate, dir)
}

async fn kept_bytes(pool: &PgPool, investigation: &InvestigationId) -> i64 {
    sqlx::query_scalar(
        "SELECT COALESCE(sum(file_bytes), 0)::bigint FROM captured_results
         WHERE state = 'kept' AND investigation_id = $1",
    )
    .bind(investigation.as_str())
    .fetch_one(pool)
    .await
    .unwrap()
}

#[sqlx::test]
async fn a_promotion_dated_before_the_deadline_the_gate_has_crossed_stays_within_budget(
    pool: PgPool,
) {
    let store = InvestigationStore::new(pool.clone());
    let results = ResultsStore::new(pool.clone());
    let id = create(&store, 1).await;
    let bytes = 1_000;
    let old = capture(1, 7, Duration::zero(), bytes);
    // Made a minute before the deadline, so live at it.
    let fresh = capture(2, 7, Duration::minutes(1) - Duration::days(7), bytes);
    insert(&results, &old).await;
    insert(&results, &fresh).await;
    let kept = store
        .append_citing(
            &id,
            &agent(),
            &keep(&old.id),
            &[&old.id],
            t0(),
            RULE,
            patience(),
        )
        .await
        .unwrap();
    assert!(matches!(kept, Citing::Appended(_)), "{kept:?}");
    assert_eq!(
        store.get(&id).await.unwrap().unwrap().retain_until,
        deadline()
    );

    let budget = EvidenceBudget {
        per_investigation: bytes,
        installation: 10 * bytes,
    };
    let (gate, _root) = gate_at(&results, deadline());
    let now = deadline() - Duration::microseconds(1);
    let reservation = gate
        .reserve_evidence(&id, &[&fresh.id], bytes, budget, patience())
        .await
        .expect("the old evidence is dead at the gate's clock, so the fresh result fits");
    let promoted = store
        .append_citing(
            &id,
            &agent(),
            &keep(&fresh.id),
            &[&fresh.id],
            now,
            RULE,
            patience(),
        )
        .await
        .unwrap();
    reservation.settle();
    let Citing::Appended(appended) = promoted else {
        panic!("the promotion commits: {promoted:?}");
    };

    let used = kept_bytes(&pool, &id).await;
    assert!(
        used <= i64::try_from(bytes).unwrap(),
        "committed evidence {used} against a budget of {bytes}"
    );
    assert!(
        appended.pruned.is_empty(),
        "nothing is due at the write's now"
    );
    assert_eq!(
        state_of(&pool, &old.id).await,
        ("pruned".into(), Some(deadline()), Some(deadline())),
        "the pass pruned the old evidence, and the slide left it pruned"
    );
    assert_eq!(
        state_of(&pool, &fresh.id).await,
        ("kept".into(), None, None)
    );
    assert_eq!(
        store.get(&id).await.unwrap().unwrap().retain_until,
        now + Duration::days(7)
    );
}

#[sqlx::test]
async fn the_binding_pass_waits_for_a_held_due_investigation_no_later_than_its_deadline(
    pool: PgPool,
) {
    let store = InvestigationStore::new(pool.clone());
    let results = ResultsStore::new(pool.clone());
    let id = create(&store, 1).await;
    let old = NewCapture {
        investigation_id: Some(id.clone()),
        ..capture(1, 7, Duration::zero(), 100)
    };
    insert(&results, &old).await;
    let budget = EvidenceBudget {
        per_investigation: 1_000,
        installation: 1_000,
    };
    let (gate, _root) = gate_at(&results, deadline());
    let gate = Arc::new(gate);

    let mut holder = pool.acquire().await.unwrap().detach();
    let mut held = holder.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM investigations WHERE id = $1 FOR UPDATE")
        .bind(id.as_str())
        .execute(&mut *held)
        .await
        .unwrap();
    let reserving = tokio::spawn({
        let (gate, id) = (Arc::clone(&gate), id.clone());
        async move {
            gate.reserve_evidence(
                &id,
                &[],
                100,
                budget,
                Deadline::after(std::time::Duration::from_secs(2)),
            )
            .await
        }
    });
    prunes_waiting(&pool, 1).await;
    let refused = reserving.await.unwrap();
    assert!(
        matches!(
            refused,
            Err(Refusal::Busy {
                retry_after_secs: 1
            })
        ),
        "{refused:?}"
    );
    prunes_waiting(&pool, 0).await;
    assert_eq!(state_of(&pool, &old.id).await.0, "kept");
    held.commit().await.unwrap();

    let reservation = gate
        .reserve_evidence(&id, &[], 100, budget, patience())
        .await
        .expect("the pass prunes, then counts");
    assert_eq!(
        state_of(&pool, &old.id).await,
        ("pruned".into(), Some(deadline()), Some(deadline()))
    );
    drop(reservation);
}

#[sqlx::test]
async fn the_binding_pass_never_waits_on_a_due_investigation_with_nothing_left_to_prune(
    pool: PgPool,
) {
    let store = InvestigationStore::new(pool.clone());
    let results = ResultsStore::new(pool.clone());
    let id = create(&store, 1).await;
    let old = NewCapture {
        investigation_id: Some(id.clone()),
        ..capture(1, 7, Duration::zero(), 100)
    };
    insert(&results, &old).await;
    let budget = EvidenceBudget {
        per_investigation: 1_000,
        installation: 1_000,
    };
    let (gate, _root) = gate_at(&results, deadline());
    let first = gate
        .reserve_evidence(&id, &[], 100, budget, patience())
        .await
        .expect("the first pass prunes, then counts");
    drop(first);
    assert_eq!(state_of(&pool, &old.id).await.0, "pruned");

    let mut holder = pool.acquire().await.unwrap().detach();
    let mut held = holder.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM investigations WHERE id = $1 FOR UPDATE")
        .bind(id.as_str())
        .execute(&mut *held)
        .await
        .unwrap();
    let started = std::time::Instant::now();
    let second = gate
        .reserve_evidence(
            &id,
            &[],
            100,
            budget,
            Deadline::after(std::time::Duration::from_secs(5)),
        )
        .await;
    let waited = started.elapsed();
    assert!(second.is_ok(), "{second:?}");
    assert!(
        waited < std::time::Duration::from_secs(2),
        "the pass waited {waited:?} on an investigation with nothing to prune"
    );
    drop(second);
    held.rollback().await.unwrap();
}

/// The text `refuse_evidence_prune` raises when a prune tries to mark
/// kept evidence pruned: what no event at INFO or above may carry.
const PRUNE_FAULT: &str = "trawl-411-evidence-prune-fault-sentinel";

#[derive(Debug)]
struct SeenEvent {
    level: tracing::Level,
    fields: Vec<(String, String)>,
}

impl SeenEvent {
    fn field(&self, name: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(field, _)| field == name)
            .map(|(_, value)| value.as_str())
    }
}

#[derive(Clone, Default)]
struct EventCapture(Arc<std::sync::Mutex<Vec<SeenEvent>>>);

impl EventCapture {
    fn dispatch(&self) -> tracing::Dispatch {
        use tracing_subscriber::layer::SubscriberExt as _;
        tracing::Dispatch::new(tracing_subscriber::registry().with(self.clone()))
    }

    fn take(&self) -> Vec<SeenEvent> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

struct FieldText<'a>(&'a mut Vec<(String, String)>);

impl tracing::field::Visit for FieldText<'_> {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0.push((field.name().to_owned(), value.to_owned()));
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.push((field.name().to_owned(), format!("{value:?}")));
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for EventCapture {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut fields = Vec::new();
        event.record(&mut FieldText(&mut fields));
        self.0.lock().unwrap().push(SeenEvent {
            level: *event.metadata().level(),
            fields,
        });
    }
}

/// Every record the `log` facade carried in this process, at any level.
/// `trawld` bridges `log` into its subscriber. No test here does, so a
/// record written through `log` reaches no [`EventCapture`], and
/// [`LogCapture`] holds it instead.
static LOG_RECORDS: std::sync::Mutex<Vec<(log::Level, String)>> = std::sync::Mutex::new(Vec::new());

struct LogCapture;

impl log::Log for LogCapture {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        LOG_RECORDS
            .lock()
            .unwrap()
            .push((record.level(), record.args().to_string()));
    }

    fn flush(&self) {}
}

/// [`LogCapture`] must be this process's logger.
async fn a_failed_prune_counts_in_full(
    pool: &PgPool,
    gate: &CaptureGate,
    reserving: &InvestigationId,
    due: &NewCapture,
    budget: EvidenceBudget,
    scope: EvidenceScope,
) {
    use tracing::instrument::WithSubscriber as _;

    let holder = due.investigation_id.clone().expect("kept evidence");
    let held = kept_bytes(pool, &holder).await;
    sqlx::query(
        "CREATE TRIGGER refuse_evidence_prune BEFORE UPDATE ON captured_results
         FOR EACH ROW WHEN (OLD.state = 'kept' AND NEW.state = 'pruned')
         EXECUTE FUNCTION refuse_evidence_prune()",
    )
    .execute(pool)
    .await
    .unwrap();

    let capture = EventCapture::default();
    LOG_RECORDS.lock().unwrap().clear();
    log::info!("the log capture is live");
    let refused = gate
        .reserve_evidence(reserving, &[], 100, budget, patience())
        .with_subscriber(capture.dispatch())
        .await;
    match refused {
        Err(Refusal::EvidenceBudgetExceeded {
            scope: refused_by,
            used,
            limit,
        }) => assert_eq!((refused_by, used, limit), (scope, 100, 150)),
        other => panic!("the {scope:?} budget refuses with every kept byte counted: {other:?}"),
    }
    let seen = capture.take();
    let failures: Vec<_> = seen
        .iter()
        .filter(|event| {
            event.field("event_type") == Some("results_evidence_prune_at_reservation_error")
        })
        .collect();
    assert_eq!(failures.len(), 1, "{seen:#?}");
    assert_eq!(failures[0].level, tracing::Level::WARN);
    assert_eq!(
        failures[0].field("error_class"),
        Some("unavailable_database")
    );
    let leaked: Vec<_> = seen
        .iter()
        .filter(|event| {
            event.level <= tracing::Level::INFO
                && event
                    .fields
                    .iter()
                    .any(|(_, value)| value.contains(PRUNE_FAULT))
        })
        .collect();
    assert!(leaked.is_empty(), "{leaked:#?}");
    let logged = std::mem::take(&mut *LOG_RECORDS.lock().unwrap());
    assert!(
        logged.contains(&(log::Level::Info, "the log capture is live".into())),
        "{logged:#?}"
    );
    let leaked: Vec<_> = logged
        .iter()
        .filter(|(level, text)| *level <= log::Level::Info && text.contains(PRUNE_FAULT))
        .collect();
    assert!(leaked.is_empty(), "{leaked:#?}");
    assert_eq!(state_of(pool, &due.id).await.0, "kept");
    assert_eq!(kept_bytes(pool, &holder).await, held);

    sqlx::query("DROP TRIGGER refuse_evidence_prune ON captured_results")
        .execute(pool)
        .await
        .unwrap();
    let admitted = gate
        .reserve_evidence(reserving, &[], 100, budget, patience())
        .await
        .expect("the pass prunes, then counts");
    assert_eq!(state_of(pool, &due.id).await.0, "pruned");
    drop(admitted);
}

#[sqlx::test]
async fn the_binding_pass_counts_every_kept_byte_when_pruning_fails(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let results = ResultsStore::new(pool.clone());
    sqlx::query(
        "CREATE FUNCTION refuse_evidence_prune() RETURNS trigger LANGUAGE plpgsql
         AS $$ BEGIN RAISE EXCEPTION 'trawl-411-evidence-prune-fault-sentinel'; END $$",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (gate, _root) = gate_at(&results, deadline());
    log::set_logger(&LogCapture).expect("no other test in this binary installs a logger");
    log::set_max_level(log::LevelFilter::Trace);

    let a = create(&store, 1).await;
    let a_old = NewCapture {
        investigation_id: Some(a.clone()),
        ..capture(1, 7, Duration::zero(), 100)
    };
    insert(&results, &a_old).await;
    a_failed_prune_counts_in_full(
        &pool,
        &gate,
        &a,
        &a_old,
        EvidenceBudget {
            per_investigation: 150,
            installation: 10_000,
        },
        EvidenceScope::Investigation,
    )
    .await;

    let b = create(&store, 2).await;
    let b_old = NewCapture {
        investigation_id: Some(b.clone()),
        ..capture(2, 7, Duration::zero(), 100)
    };
    insert(&results, &b_old).await;
    assert_eq!(kept_bytes(&pool, &a).await, 0);
    a_failed_prune_counts_in_full(
        &pool,
        &gate,
        &a,
        &b_old,
        EvidenceBudget {
            per_investigation: 10_000,
            installation: 150,
        },
        EvidenceScope::Installation,
    )
    .await;
}

fn kept_correlation(n: u32, investigation: &InvestigationId, file_bytes: u64) -> NewCapture {
    let facts = Correlation::Sightings(SightingsFacts {
        literal: "10.0.4.17".into(),
        matches_total: 2,
        captured: 2,
        attribution_fields: vec!["client_ip".into()],
        groups: vec![],
        fields: vec![],
        fields_omitted: 0,
        raw_only_rows: 0,
        denominators: SightingsDenominators {
            field_counts_over: 2,
            service_counts_over: 2,
        },
        follow_ups: vec![],
    });
    NewCapture {
        investigation_id: Some(investigation.clone()),
        kind: CaptureKind::Sightings,
        correlation: Some(FactsDocument::encode(facts).unwrap()),
        ..capture(n, 7, Duration::zero(), file_bytes)
    }
}

async fn facts_of(pool: &PgPool, id: &str) -> (Option<String>, i64) {
    sqlx::query_as("SELECT correlation, metadata_bytes FROM captured_results WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[sqlx::test]
async fn a_due_writes_prune_drops_the_facts_document(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let results = ResultsStore::new(pool.clone());
    let id = create(&store, 1).await;
    let row = kept_correlation(1, &id, 100);
    insert(&results, &row).await;
    assert_eq!(
        store.evidence_usage(&id).await.unwrap(),
        100 + row.metadata_bytes()
    );

    let appended = store
        .append(&id, &agent(), &note("late"), deadline(), RULE)
        .await
        .unwrap();
    assert_eq!(
        appended
            .pruned
            .iter()
            .map(|f| (f.id.as_str(), f.file_bytes))
            .collect::<Vec<_>>(),
        [(row.id.as_str(), 100)]
    );
    assert_eq!(facts_of(&pool, &row.id).await, (None, 0));
    assert_eq!(state_of(&pool, &row.id).await.0, "pruned");
    assert_eq!(store.evidence_usage(&id).await.unwrap(), 0);
}

#[sqlx::test]
async fn an_investigation_delete_drops_the_facts_document(pool: PgPool) {
    let store = InvestigationStore::new(pool.clone());
    let results = ResultsStore::new(pool.clone());
    let id = create(&store, 1).await;
    let row = kept_correlation(1, &id, 100);
    insert(&results, &row).await;
    assert_eq!(
        store.installation_evidence_usage().await.unwrap(),
        100 + row.metadata_bytes()
    );

    let DeleteOutcome::Deleted(files) = store.delete(&id, t0()).await.unwrap() else {
        panic!("the delete runs");
    };
    assert_eq!(
        files
            .iter()
            .map(|f| (f.id.as_str(), f.file_bytes))
            .collect::<Vec<_>>(),
        [(row.id.as_str(), 100)]
    );
    assert_eq!(facts_of(&pool, &row.id).await, (None, 0));
    assert_eq!(state_of(&pool, &row.id).await.0, "pruned");
    assert_eq!(store.installation_evidence_usage().await.unwrap(), 0);
}
