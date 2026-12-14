// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Publication state and durable, body-free receipts (ADR-0073).

use std::collections::HashMap;

use chrono::Utc;
use sqlx::Row as _;
use sqlx::postgres::PgRow;
use trawl_api::investigations::Actor;
use trawl_api::skills::{SkillChange, SkillDraft, SkillOperation};

use super::pooled::PooledTransaction;
use super::results::wire_time;
use super::{StorageState, StoreActor, StoreError};

pub(crate) struct Publication {
    pub guidance: String,
    pub change: SkillChange,
}

pub(crate) struct Write<'a> {
    pub draft: &'a SkillDraft,
    pub actor: StoreActor,
    pub preview_id: &'a str,
    pub bundled_digest: String,
    pub guidance_digest: String,
    pub file_digest: String,
}

fn change(row: &PgRow) -> Result<SkillChange, sqlx::Error> {
    let revision: i64 = row.try_get("revision")?;
    Ok(SkillChange {
        revision: revision.cast_unsigned(),
        operation: match row.try_get::<&str, _>("operation")? {
            "publish" => SkillOperation::Publish,
            "reset" => SkillOperation::Reset,
            _ => return Err(sqlx::Error::Protocol("unknown skill operation".into())),
        },
        actor: Actor {
            prefix: row.try_get("actor_prefix")?,
            name: row.try_get("actor_name")?,
        },
        at: wire_time(row.try_get("changed_at")?),
        digest: row.try_get("file_digest")?,
        preview_id: row.try_get("preview_id")?,
    })
}

impl StorageState {
    /// One statement gives the entire catalog a single snapshot.
    pub(crate) async fn skill_publications(
        &self,
    ) -> Result<HashMap<String, Publication>, StoreError> {
        let rows = sqlx::query(
            "SELECT name, guidance, revision, operation, actor_prefix, actor_name, changed_at,
                    file_digest, preview_id
             FROM skill_guidance JOIN skill_changes USING (name, revision)",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut published = HashMap::new();
        for row in rows {
            published.insert(
                row.try_get("name")?,
                Publication {
                    guidance: row.try_get("guidance")?,
                    change: change(&row)?,
                },
            );
        }
        Ok(published)
    }

    pub(crate) async fn skill_change(
        &self,
        name: &str,
        revision: i64,
    ) -> Result<Option<SkillChange>, StoreError> {
        let row = sqlx::query(
            "SELECT revision, operation, actor_prefix, actor_name, changed_at, file_digest, preview_id
             FROM skill_changes WHERE name = $1 AND revision = $2",
        )
        .bind(name)
        .bind(revision)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.as_ref().map(change).transpose()?)
    }

    /// The first writer claims the primary key. Later writers compare the
    /// revision under PostgreSQL's row lock. Only the winner writes a receipt.
    pub(crate) async fn publish_skill(
        &self,
        write: Write<'_>,
    ) -> Result<Option<SkillChange>, StoreError> {
        let draft = write.draft;
        let Ok(expected) = i64::try_from(draft.expected_revision) else {
            return Ok(None);
        };
        let mut tx = PooledTransaction::begin(self.pool.acquire().await?).await?;
        let revision: Option<i64> = if expected == 0 {
            sqlx::query_scalar(
                "INSERT INTO skill_guidance (name, guidance, revision) VALUES ($1, $2, 1)
                 ON CONFLICT (name) DO NOTHING RETURNING revision",
            )
            .bind(&draft.name)
            .bind(&draft.guidance)
            .fetch_optional(&mut *tx)
            .await?
        } else {
            sqlx::query_scalar(
                "UPDATE skill_guidance SET guidance = $2, revision = revision + 1
                 WHERE name = $1 AND revision = $3 RETURNING revision",
            )
            .bind(&draft.name)
            .bind(&draft.guidance)
            .bind(expected)
            .fetch_optional(&mut *tx)
            .await?
        };
        let Some(revision) = revision else {
            tx.rollback().await?;
            return Ok(None);
        };
        let row = sqlx::query(
            "INSERT INTO skill_changes
             (name, revision, operation, actor_key_id, actor_prefix, actor_name, changed_at,
              preview_id, bundled_digest, guidance_digest, file_digest)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)
             RETURNING revision, operation, actor_prefix, actor_name, changed_at, file_digest, preview_id",
        )
        .bind(&draft.name)
        .bind(revision)
        .bind(match draft.operation {
            SkillOperation::Publish => "publish",
            SkillOperation::Reset => "reset",
        })
        .bind(write.actor.key_id)
        .bind(write.actor.prefix)
        .bind(write.actor.name)
        .bind(Utc::now())
        .bind(write.preview_id)
        .bind(write.bundled_digest)
        .bind(write.guidance_digest)
        .bind(write.file_digest)
        .fetch_one(&mut *tx)
        .await?;
        let receipt = change(&row)?;
        tx.commit().await?;
        Ok(Some(receipt))
    }
}
