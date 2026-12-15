// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Custom skill lifecycle. Only create and edit accept new content.

use std::fmt::Write as _;

use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{OriginalUri, Path, Query, State};
use axum::response::IntoResponse;
use axum::{Extension, Json};
use serde::Deserialize;
use trawl_api::skills::{
    CustomDraft, CustomOperation, CustomSkill, SKILL_CATALOG_LIMIT, SKILL_DESCRIPTION_MAX_CHARS,
    SKILL_MAX_BYTES, SkillCommit, SkillFile, SkillManifest, valid_custom_name,
};

use super::{BUNDLED, CACHE, PreviewKey, digest, input};
use crate::error::ServerError;
use crate::policy::{Authorized, needs};
use crate::shape::shaped;
use crate::state::AppState;
use crate::store::StoreActor;
use crate::store::skills::{CustomWrite, Procedure};

impl Procedure {
    pub(super) fn file(&self) -> Result<SkillFile, ServerError> {
        // Quote even a numeric or boolean-looking name. JSON already escapes
        // C0, quotes and backslashes. Escape the additional YAML line breaks
        // and non-printable scalars so parsers cannot fold or reject them.
        let json = serde_json::to_string(&self.description).expect("serialize a string");
        let mut description = String::with_capacity(json.len());
        for ch in json.chars() {
            match ch {
                '\u{7f}'..='\u{9f}' | '\u{2028}' | '\u{2029}' | '\u{fffe}' | '\u{ffff}' => {
                    write!(description, "\\u{:04x}", u32::from(ch)).expect("write to string");
                }
                _ => description.push(ch),
            }
        }
        let text = format!(
            "---\nname: \"{}\"\ndescription: {description}\n---\n\n{}",
            self.name, self.body
        );
        if text.len() > SKILL_MAX_BYTES {
            return Err(ServerError::BadRequest(format!(
                "The complete SKILL.md exceeds {SKILL_MAX_BYTES} UTF-8 bytes. Shorten the description or body."
            )));
        }
        Ok(SkillFile { text })
    }

    pub(super) fn manifest(self) -> Result<SkillManifest, ServerError> {
        let file = self.file()?;
        Ok(SkillManifest {
            name: self.name,
            description: self.description,
            digest: digest(&file.text),
            size: file.text.len() as u64,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Listing {
    #[serde(default)]
    retired: bool,
    after: Option<String>,
}

pub async fn names(
    State(state): State<AppState>,
    _publisher: Authorized<needs::SkillWrite>,
    query: Result<Query<Listing>, QueryRejection>,
) -> Result<impl IntoResponse, ServerError> {
    let Query(listing) = shaped("skill list", query)?;
    if listing
        .after
        .as_deref()
        .is_some_and(|name| !listing.retired || !valid_custom_name(name))
    {
        return Err(ServerError::BadRequest(
            "Invalid retired skill cursor.".into(),
        ));
    }
    let names = state
        .storage
        .custom_names(listing.retired, listing.after.as_deref().unwrap_or(""))
        .await?;
    Ok((CACHE, Json(names)))
}

fn missing() -> ServerError {
    ServerError::NotFound("custom skill not found".into())
}

pub async fn record(
    State(state): State<AppState>,
    _publisher: Authorized<needs::SkillWrite>,
    OriginalUri(uri): OriginalUri,
) -> Result<impl IntoResponse, ServerError> {
    let name = uri
        .path()
        .rsplit('/')
        .next()
        .filter(|name| valid_custom_name(name))
        .ok_or_else(missing)?;
    let skill = state
        .storage
        .custom_skill(name)
        .await?
        .ok_or_else(missing)?;
    Ok((CACHE, Json(skill)))
}

pub async fn receipt(
    State(state): State<AppState>,
    _publisher: Authorized<needs::SkillWrite>,
    path: Result<Path<(String, i64)>, PathRejection>,
) -> Result<impl IntoResponse, ServerError> {
    let Path((name, revision)) = shaped("custom skill revision", path)?;
    if !valid_custom_name(&name) {
        return Err(missing());
    }
    let change = state
        .storage
        .custom_receipt(&name, revision)
        .await?
        .ok_or_else(missing)?;
    Ok((CACHE, Json(change)))
}

async fn proposal(state: &AppState, draft: &CustomDraft) -> Result<Procedure, ServerError> {
    if !valid_custom_name(&draft.name) {
        return Err(ServerError::BadRequest(
            "Use 1–64 lowercase ASCII letters or digits with single internal hyphens. The trawl- prefix is reserved.".into(),
        ));
    }
    let writing = matches!(
        draft.operation,
        CustomOperation::Create | CustomOperation::Edit
    );
    if writing {
        if draft.description.trim().is_empty()
            || draft.description.chars().count() > SKILL_DESCRIPTION_MAX_CHARS
            || draft.description.contains('\0')
        {
            return Err(ServerError::BadRequest(
                "Provide a nonblank description of at most 1,024 characters without NUL.".into(),
            ));
        }
        if draft.body.trim().is_empty() || draft.body.contains('\0') {
            return Err(ServerError::BadRequest(
                "Provide nonblank Markdown without NUL.".into(),
            ));
        }
    } else if !draft.description.is_empty() || !draft.body.is_empty() {
        return Err(ServerError::BadRequest(
            "Retire and restore require empty description and body fields.".into(),
        ));
    }
    let current = state.storage.custom_skill(&draft.name).await?;
    if draft.expected_revision != current.as_ref().map_or(0, |s| s.revision) {
        return Err(ServerError::SkillConflict);
    }
    let (description, body) = match (draft.operation, current) {
        (CustomOperation::Create, None)
        | (CustomOperation::Edit, Some(CustomSkill { retired: false, .. })) => {
            (draft.description.clone(), draft.body.clone())
        }
        (CustomOperation::Retire, Some(skill)) if !skill.retired => (skill.description, skill.body),
        (CustomOperation::Restore, Some(skill)) if skill.retired => (skill.description, skill.body),
        _ => return Err(ServerError::SkillConflict),
    };
    Ok(Procedure {
        name: draft.name.clone(),
        description,
        body,
    })
}

pub async fn preview(
    State(state): State<AppState>,
    actor: Authorized<needs::SkillWrite>,
    Extension(key): Extension<PreviewKey>,
    body: Result<Json<CustomDraft>, JsonRejection>,
) -> Result<impl IntoResponse, ServerError> {
    let draft = input(body)?;
    let text = proposal(&state, &draft).await?.file()?.text;
    Ok((CACHE, Json(key.preview(actor.id, &draft, text))))
}

pub async fn commit(
    State(state): State<AppState>,
    actor: Authorized<needs::SkillWrite>,
    Extension(key): Extension<PreviewKey>,
    body: Result<Json<SkillCommit<CustomDraft>>, JsonRejection>,
) -> Result<impl IntoResponse, ServerError> {
    let SkillCommit {
        draft,
        preview_id,
        proof,
    } = input(body)?;
    let proposal = proposal(&state, &draft).await?;
    let file_digest = digest(&proposal.file()?.text);
    key.verify(actor.id, &preview_id, &draft, &file_digest, &proof)?;
    let last_change = state
        .storage
        .publish_custom(
            CustomWrite {
                draft: &draft,
                actor: StoreActor {
                    key_id: actor.id,
                    prefix: actor.prefix.clone(),
                    name: actor.name.clone(),
                },
                preview_id: &preview_id,
                file_digest,
            },
            SKILL_CATALOG_LIMIT - BUNDLED.len(),
        )
        .await?
        .ok_or(ServerError::SkillConflict)?;
    Ok((
        CACHE,
        Json(CustomSkill {
            name: proposal.name,
            description: proposal.description,
            body: proposal.body,
            retired: draft.operation == CustomOperation::Retire,
            revision: last_change.revision,
            last_change,
        }),
    ))
}
