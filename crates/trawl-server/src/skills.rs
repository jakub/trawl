// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The authenticated router checks for a recognized grant on every request.
//! Build the manifest and file from the same definition (ADR-0073).

pub(crate) mod custom;

use axum::extract::rejection::{JsonRejection, PathRejection};
use axum::extract::{OriginalUri, Path, State};
use axum::http::header;
use axum::response::IntoResponse;
use axum::{Extension, Json};
use fleet_auth::VerifiedKey;
use sha2::{Digest, Sha256};
use trawl_api::skills::{
    GUIDANCE_MAX_BYTES, SKILL_MAX_BYTES, SkillCatalog, SkillChange, SkillCommit, SkillDraft,
    SkillFile, SkillManifest, SkillOperation, SkillPreview, SkillPublication, SkillPublications,
};

use crate::error::ServerError;
use crate::policy::{Authorized, Permission, TrawlAuthz, needs};
use crate::shape::shaped;
use crate::state::AppState;
use crate::store::StoreActor;
use crate::store::skills::{Publication, Published, Write};
use crate::transport::body_limit::OverLimit;

const LOCAL_HEADING: &str = "\n## Local guidance\n\n";

struct Definition {
    name: &'static str,
    description: &'static str,
    body: &'static str,
}

const BUNDLED: &[Definition] = &[
    Definition {
        name: "trawl-environment",
        description: "Start here to check this installation's permissions, time zone, service inventory and data coverage before searching.",
        body: include_str!("skills/trawl-environment.md"),
    },
    Definition {
        name: "trawl-search",
        description: "Find events in a bounded window, discover fields, check the query and inspect more rows or an abbreviated cell from the same capture.",
        body: include_str!("skills/trawl-search.md"),
    },
    Definition {
        name: "trawl-correlate",
        description: "Trace a known literal such as a request ID across services and inspect events around a matching row on its host.",
        body: include_str!("skills/trawl-correlate.md"),
    },
    Definition {
        name: "trawl-compare",
        description: "Compare event rates across two windows, rank changes by group and check whether missing history could explain a spike or disappearance.",
        body: include_str!("skills/trawl-compare.md"),
    },
    Definition {
        name: "trawl-investigate",
        description: "Resume a shared investigation, follow other writers' updates, attach a capture as evidence and record a finding with row references.",
        body: include_str!("skills/trawl-investigate.md"),
    },
];

impl Definition {
    fn file(&self, guidance: &str) -> Result<SkillFile, ServerError> {
        // JSON strings are double-quoted YAML scalars. No Markdown becomes metadata.
        let description = serde_json::to_string(self.description).expect("serialize a string");
        let mut text = format!(
            "---\nname: {}\ndescription: {description}\n---\n\n{}",
            self.name, self.body
        );
        if !guidance.is_empty() {
            text.push_str(LOCAL_HEADING);
            text.push_str(guidance);
        }
        if text.len() > SKILL_MAX_BYTES {
            return Err(ServerError::Internal("oversized skill".into()));
        }
        Ok(SkillFile { text })
    }

    fn manifest(&self, guidance: &str) -> Result<SkillManifest, ServerError> {
        let file = self.file(guidance)?;
        Ok(SkillManifest {
            name: self.name.into(),
            description: self.description.into(),
            digest: digest(&file.text),
            size: file.text.len() as u64,
        })
    }
}

const CACHE: [(header::HeaderName, &str); 1] = [(header::CACHE_CONTROL, "private, no-store")];

fn digest(text: &str) -> String {
    format!("sha256:{:x}", Sha256::digest(text.as_bytes()))
}

fn definition(name: &str) -> Result<&'static Definition, ServerError> {
    BUNDLED
        .iter()
        .find(|skill| skill.name == name)
        .ok_or_else(|| ServerError::NotFound("skill not found".into()))
}

// A defaults-only request never touches the local publications. A query
// request must fail if the installation cannot tell us what it published.
async fn visible(
    state: &AppState,
    key: &VerifiedKey,
    name: Option<&str>,
) -> Result<Published, ServerError> {
    if key.has_permission(Permission::Query) {
        Ok(state.storage.published_skills(name).await?)
    } else {
        Ok(Published::default())
    }
}

fn guidance<'a>(published: &'a Published, name: &str) -> &'a str {
    published.guidance.get(name).map_or("", String::as_str)
}

pub async fn list(
    State(state): State<AppState>,
    Extension(key): Extension<VerifiedKey>,
) -> Result<impl IntoResponse, ServerError> {
    let published = visible(&state, &key, None).await?;
    let mut skills = BUNDLED
        .iter()
        .map(|skill| skill.manifest(guidance(&published, skill.name)))
        .collect::<Result<Vec<_>, _>>()?;
    for skill in published.custom {
        skills.push(skill.manifest()?);
    }
    Ok((CACHE, Json(SkillCatalog { skills })))
}

pub async fn read(
    State(state): State<AppState>,
    Extension(key): Extension<VerifiedKey>,
    OriginalUri(uri): OriginalUri,
) -> Result<impl IntoResponse, ServerError> {
    // Match the raw segment. Path<String> would also accept percent-encoded aliases.
    let name = uri
        .path()
        .strip_prefix("/api/v1/skills/")
        .unwrap_or_default();
    if !trawl_api::skills::valid_name(name) {
        return Err(ServerError::NotFound("skill not found".into()));
    }
    let published = visible(&state, &key, Some(name)).await?;
    let file = if let Some(skill) = published.custom.first() {
        skill.file()?
    } else {
        definition(name)?.file(guidance(&published, name))?
    };
    Ok((CACHE, Json(file)))
}

impl Definition {
    fn publication(&self, current: Option<Publication>) -> Result<SkillPublication, ServerError> {
        let (guidance, last_change) =
            current.map_or_else(|| (String::new(), None), |p| (p.guidance, Some(p.change)));
        Ok(SkillPublication {
            name: self.name.into(),
            bundled: self.file("")?.text,
            guidance,
            revision: last_change.as_ref().map_or(0, |c| c.revision),
            last_change,
        })
    }
}

pub async fn publications(
    State(state): State<AppState>,
    _publisher: Authorized<needs::SkillWrite>,
) -> Result<impl IntoResponse, ServerError> {
    let mut published = state.storage.skill_publications().await?;
    let skills = BUNDLED
        .iter()
        .map(|skill| skill.publication(published.remove(skill.name)))
        .collect::<Result<_, _>>()?;
    Ok((CACHE, Json(SkillPublications { skills })))
}

pub async fn receipt(
    State(state): State<AppState>,
    _publisher: Authorized<needs::SkillWrite>,
    path: Result<Path<(String, i64)>, PathRejection>,
) -> Result<impl IntoResponse, ServerError> {
    let Path((name, revision)) = shaped("skill revision", path)?;
    let skill = definition(&name)?;
    let change: SkillChange = state
        .storage
        .skill_change(skill.name, revision)
        .await?
        .ok_or_else(|| ServerError::NotFound("skill change not found".into()))?;
    Ok((CACHE, Json(change)))
}

// A fresh router invalidates outstanding previews. The durable preview ID
// still identifies a committed change after a restart.
#[derive(Clone)]
pub(crate) struct PreviewKey([u8; 32]);

impl PreviewKey {
    pub(crate) fn new() -> Self {
        Self(rand::random())
    }

    fn preview(&self, actor: i64, draft: &impl serde::Serialize, text: String) -> SkillPreview {
        let digest = digest(&text);
        let preview_id = format!("{:032x}", rand::random::<u128>());
        let proof = self.proof(actor, &preview_id, draft, &digest).to_string();
        SkillPreview {
            text,
            digest,
            preview_id,
            proof,
        }
    }

    fn verify(
        &self,
        actor: i64,
        id: &str,
        draft: &impl serde::Serialize,
        file_digest: &str,
        proof: &str,
    ) -> Result<(), ServerError> {
        let supplied = blake3::Hash::from_hex(proof).map_err(|_| ServerError::SkillConflict)?;
        if supplied != self.proof(actor, id, draft, file_digest) {
            return Err(ServerError::SkillConflict);
        }
        Ok(())
    }

    fn proof(
        &self,
        actor: i64,
        id: &str,
        draft: &impl serde::Serialize,
        file_digest: &str,
    ) -> blake3::Hash {
        let bytes = serde_json::to_vec(&(actor, id, draft, file_digest))
            .expect("skill preview has only scalar fields");
        blake3::keyed_hash(&self.0, &bytes)
    }
}

// A JSON rejection can quote the submitted text. Keep it out of the
// response and the failure recorder, including for unknown fields.
fn input<T>(body: Result<Json<T>, JsonRejection>) -> Result<T, ServerError> {
    body.map(|Json(value)| value)
        .map_err(|e| match OverLimit::find(&e) {
            Some(limit) => limit.into(),
            None => ServerError::BadRequest("invalid skill publication request".into()),
        })
}

fn proposal(draft: &SkillDraft) -> Result<&'static Definition, ServerError> {
    let skill = definition(&draft.name)?;
    match draft.operation {
        SkillOperation::Publish if draft.guidance.len() > GUIDANCE_MAX_BYTES => {
            return Err(ServerError::BadRequest(format!(
                "guidance exceeds {GUIDANCE_MAX_BYTES} UTF-8 bytes"
            )));
        }
        SkillOperation::Publish
            if draft.guidance.trim().is_empty() || draft.guidance.contains('\0') =>
        {
            return Err(ServerError::BadRequest(
                "guidance must be nonblank and contain no NUL".into(),
            ));
        }
        SkillOperation::Reset if !draft.guidance.is_empty() => {
            return Err(ServerError::BadRequest(
                "reset requires empty guidance".into(),
            ));
        }
        _ => {}
    }
    Ok(skill)
}

pub async fn preview(
    State(state): State<AppState>,
    actor: Authorized<needs::SkillWrite>,
    Extension(key): Extension<PreviewKey>,
    body: Result<Json<SkillDraft>, JsonRejection>,
) -> Result<impl IntoResponse, ServerError> {
    let draft = input(body)?;
    let skill = proposal(&draft)?;
    let published = state.storage.skill_publications().await?;
    let revision = published.get(skill.name).map_or(0, |p| p.change.revision);
    if draft.expected_revision != revision {
        return Err(ServerError::SkillConflict);
    }
    let text = skill.file(&draft.guidance)?.text;
    Ok((CACHE, Json(key.preview(actor.id, &draft, text))))
}

pub async fn commit(
    State(state): State<AppState>,
    actor: Authorized<needs::SkillWrite>,
    Extension(key): Extension<PreviewKey>,
    body: Result<Json<SkillCommit>, JsonRejection>,
) -> Result<impl IntoResponse, ServerError> {
    let SkillCommit {
        draft,
        preview_id,
        proof,
    } = input(body)?;
    let skill = proposal(&draft)?;
    let file_digest = digest(&skill.file(&draft.guidance)?.text);
    key.verify(actor.id, &preview_id, &draft, &file_digest, &proof)?;
    let mut publication = skill.publication(None)?;
    let change = state
        .storage
        .publish_skill(Write {
            draft: &draft,
            actor: StoreActor {
                key_id: actor.id,
                prefix: actor.prefix.clone(),
                name: actor.name.clone(),
            },
            preview_id: &preview_id,
            bundled_digest: digest(&publication.bundled),
            guidance_digest: digest(&draft.guidance),
            file_digest,
        })
        .await?
        .ok_or(ServerError::SkillConflict)?;
    publication.revision = change.revision;
    publication.last_change = Some(change);
    publication.guidance = draft.guidance;
    Ok((CACHE, Json(publication)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_bundle_reserves_the_full_guidance_budget() {
        let local = "é".repeat(GUIDANCE_MAX_BYTES / 2);
        for skill in BUNDLED {
            let shipped = skill.file("").unwrap().text;
            let combined = skill.file(&local).unwrap().text;
            assert_eq!(combined, format!("{shipped}{LOCAL_HEADING}{local}"));
            assert!(combined.len() <= SKILL_MAX_BYTES);
        }
    }

    #[test]
    fn changed_bundle_retains_guidance_once_and_invalidates_preview() {
        let original = definition("trawl-compare").unwrap();
        let upgraded = Definition {
            body: "# Improved\n",
            ..*original
        };
        let draft = SkillDraft {
            name: original.name.into(),
            expected_revision: 3,
            operation: SkillOperation::Publish,
            guidance: "---\nname: other\n---\n<img src='https://invalid.example'>".into(),
        };
        let key = PreviewKey::new();
        let old = original.file(&draft.guidance).unwrap().text;
        let new = upgraded.file(&draft.guidance).unwrap().text;
        assert_eq!(
            new,
            format!(
                "{}{LOCAL_HEADING}{}",
                upgraded.file("").unwrap().text,
                draft.guidance
            )
        );
        assert_eq!(new.matches(&draft.guidance).count(), 1);
        assert_eq!(
            upgraded.manifest(&draft.guidance).unwrap().description,
            original.description
        );
        assert_ne!(
            key.proof(1, "id", &draft, &digest(&old)),
            key.proof(1, "id", &draft, &digest(&new)),
        );
    }
}
