// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Publication state and durable, body-free receipts (ADR-0073).

use std::collections::HashMap;

use chrono::Utc;
use sqlx::Row as _;
use sqlx::postgres::PgRow;
use trawl_api::investigations::Actor;
use trawl_api::skills::{
    CustomDraft, CustomOperation, CustomSkill, CustomSkills, SkillChange, SkillDraft,
    SkillOperation,
};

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
    let operation = match row.try_get::<&str, _>("operation")? {
        "publish" => SkillOperation::Publish,
        "reset" => SkillOperation::Reset,
        _ => return Err(sqlx::Error::Protocol("unknown skill operation".into())),
    };
    receipt(row, operation)
}

fn custom_change(row: &PgRow) -> Result<SkillChange<CustomOperation>, sqlx::Error> {
    let operation = match row.try_get::<&str, _>("operation")? {
        "create" => CustomOperation::Create,
        "edit" => CustomOperation::Edit,
        "retire" => CustomOperation::Retire,
        "restore" => CustomOperation::Restore,
        _ => {
            return Err(sqlx::Error::Protocol(
                "unknown custom skill operation".into(),
            ));
        }
    };
    receipt(row, operation)
}

fn receipt<O>(row: &PgRow, operation: O) -> Result<SkillChange<O>, sqlx::Error> {
    let revision: i64 = row.try_get("revision")?;
    Ok(SkillChange {
        revision: revision.cast_unsigned(),
        operation,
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
    /// Bundled editor state, including attribution for each local addition.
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

#[derive(Default)]
pub(crate) struct Published {
    pub guidance: HashMap<String, String>,
    pub custom: Vec<Procedure>,
}

pub(crate) struct Procedure {
    pub name: String,
    pub description: String,
    pub body: String,
}

pub(crate) struct CustomWrite<'a> {
    pub draft: &'a CustomDraft,
    pub actor: StoreActor,
    pub preview_id: &'a str,
    pub file_digest: String,
}

impl StorageState {
    /// One statement sees both kinds of publication at the same instant.
    /// A direct read needs only the named file, never the retired archive.
    pub(crate) async fn published_skills(
        &self,
        name: Option<&str>,
    ) -> Result<Published, StoreError> {
        let rows = sqlx::query(
            r#"SELECT name COLLATE "C", NULL::text AS description, guidance AS body
               FROM skill_guidance WHERE ($1::text IS NULL OR name = $1)
               UNION ALL
               SELECT name, description, body FROM custom_skills
               WHERE NOT retired AND ($1::text IS NULL OR name = $1)
               ORDER BY name"#,
        )
        .bind(name)
        .fetch_all(&self.pool)
        .await?;
        let mut published = Published::default();
        for row in rows {
            let name = row.try_get("name")?;
            let body = row.try_get("body")?;
            if let Some(description) = row.try_get("description")? {
                published.custom.push(Procedure {
                    name,
                    description,
                    body,
                });
            } else {
                published.guidance.insert(name, body);
            }
        }
        Ok(published)
    }

    pub(crate) async fn custom_names(
        &self,
        retired: bool,
        after: &str,
    ) -> Result<CustomSkills, StoreError> {
        const PAGE: usize = 25;
        let mut names = sqlx::query_scalar::<_, String>(
            "SELECT name FROM custom_skills WHERE retired = $1 AND name > $2
             ORDER BY name LIMIT $3",
        )
        .bind(retired)
        .bind(after)
        .bind(retired.then_some(i64::try_from(PAGE + 1).expect("fixed page size")))
        .fetch_all(&self.pool)
        .await?;
        let next_after = if retired && names.len() > PAGE {
            names.truncate(PAGE);
            names.last().cloned()
        } else {
            None
        };
        Ok(CustomSkills { names, next_after })
    }

    pub(crate) async fn custom_skill(&self, name: &str) -> Result<Option<CustomSkill>, StoreError> {
        let row = sqlx::query(
            "SELECT name, description, body, retired, revision, operation, actor_prefix,
                    actor_name, changed_at, file_digest, preview_id
             FROM custom_skills JOIN custom_skill_changes USING (name, revision) WHERE name = $1",
        )
        .bind(name)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else { return Ok(None) };
        let last_change = custom_change(&row)?;
        Ok(Some(CustomSkill {
            name: row.try_get("name")?,
            description: row.try_get("description")?,
            body: row.try_get("body")?,
            retired: row.try_get("retired")?,
            revision: last_change.revision,
            last_change,
        }))
    }

    pub(crate) async fn custom_receipt(
        &self,
        name: &str,
        revision: i64,
    ) -> Result<Option<SkillChange<CustomOperation>>, StoreError> {
        let row = sqlx::query(
            "SELECT revision, operation, actor_prefix, actor_name, changed_at, file_digest, preview_id
             FROM custom_skill_changes WHERE name = $1 AND revision = $2",
        )
        .bind(name)
        .bind(revision)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.as_ref().map(custom_change).transpose()?)
    }

    pub(crate) async fn publish_custom(
        &self,
        write: CustomWrite<'_>,
        capacity: usize,
    ) -> Result<Option<SkillChange<CustomOperation>>, StoreError> {
        let draft = write.draft;
        let Ok(expected) = i64::try_from(draft.expected_revision) else {
            return Ok(None);
        };
        let mut tx = PooledTransaction::begin(self.pool.acquire().await?).await?;
        // Serialize these infrequent writes, including two distinct names
        // competing for the last slot. Ordinary readers can still proceed.
        sqlx::query("LOCK TABLE custom_skills IN SHARE ROW EXCLUSIVE MODE")
            .execute(&mut *tx)
            .await?;
        let revision: Option<i64> =
            match draft.operation {
                CustomOperation::Create => {
                    sqlx::query_scalar(
                        "INSERT INTO custom_skills (name, revision, description, body, retired)
                 VALUES ($1, 1, $2, $3, false) ON CONFLICT (name) DO NOTHING RETURNING revision",
                    )
                    .bind(&draft.name)
                    .bind(&draft.description)
                    .bind(&draft.body)
                    .fetch_optional(&mut *tx)
                    .await?
                }
                CustomOperation::Edit => sqlx::query_scalar(
                    "UPDATE custom_skills SET description = $3, body = $4, revision = revision + 1
                 WHERE name = $1 AND revision = $2 AND NOT retired RETURNING revision",
                )
                .bind(&draft.name)
                .bind(expected)
                .bind(&draft.description)
                .bind(&draft.body)
                .fetch_optional(&mut *tx)
                .await?,
                CustomOperation::Retire | CustomOperation::Restore => {
                    sqlx::query_scalar(
                        "UPDATE custom_skills SET retired = NOT retired, revision = revision + 1
                 WHERE name = $1 AND revision = $2 AND retired = $3 RETURNING revision",
                    )
                    .bind(&draft.name)
                    .bind(expected)
                    .bind(draft.operation == CustomOperation::Restore)
                    .fetch_optional(&mut *tx)
                    .await?
                }
            };
        let Some(revision) = revision else {
            tx.rollback().await?;
            return Ok(None);
        };
        if matches!(
            draft.operation,
            CustomOperation::Create | CustomOperation::Restore
        ) {
            let count: i64 =
                sqlx::query_scalar("SELECT count(*) FROM custom_skills WHERE NOT retired")
                    .fetch_one(&mut *tx)
                    .await?;
            if count.cast_unsigned() > capacity as u64 {
                tx.rollback().await?;
                return Err(StoreError::Validation(format!(
                    "The catalog is full ({} active skills including bundled skills). Retire a skill to make room.",
                    trawl_api::skills::SKILL_CATALOG_LIMIT
                )));
            }
        }
        let row = sqlx::query(
            "INSERT INTO custom_skill_changes
             (name, revision, operation, actor_key_id, actor_prefix, actor_name, changed_at, preview_id, file_digest)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)
             RETURNING revision, operation, actor_prefix, actor_name, changed_at, file_digest, preview_id",
        )
        .bind(&draft.name)
        .bind(revision)
        .bind(match draft.operation {
            CustomOperation::Create => "create",
            CustomOperation::Edit => "edit",
            CustomOperation::Retire => "retire",
            CustomOperation::Restore => "restore",
        })
        .bind(write.actor.key_id)
        .bind(write.actor.prefix)
        .bind(write.actor.name)
        .bind(Utc::now())
        .bind(write.preview_id)
        .bind(write.file_digest)
        .fetch_one(&mut *tx)
        .await?;
        let change = custom_change(&row)?;
        tx.commit().await?;
        Ok(Some(change))
    }
}
