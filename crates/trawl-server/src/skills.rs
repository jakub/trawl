// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The authenticated router checks for a recognized grant on every request.
//! Build the manifest and file from the same definition (ADR-0073).

use axum::Json;
use axum::extract::OriginalUri;
use axum::http::header;
use axum::response::IntoResponse;
use sha2::{Digest, Sha256};
use trawl_api::skills::{SKILL_MAX_BYTES, SkillCatalog, SkillFile, SkillManifest};

use crate::error::ServerError;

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
    fn file(&self) -> Result<SkillFile, ServerError> {
        // JSON strings are double-quoted YAML scalars. No Markdown becomes metadata.
        let description = serde_json::to_string(self.description).expect("serialize a string");
        let text = format!(
            "---\nname: {}\ndescription: {description}\n---\n\n{}",
            self.name, self.body
        );
        if text.len() > SKILL_MAX_BYTES {
            return Err(ServerError::Internal("oversized bundled skill".into()));
        }
        Ok(SkillFile { text })
    }

    fn manifest(&self) -> Result<SkillManifest, ServerError> {
        let file = self.file()?;
        Ok(SkillManifest {
            name: self.name.into(),
            description: self.description.into(),
            digest: format!("sha256:{:x}", Sha256::digest(file.text.as_bytes())),
            size: file.text.len() as u64,
        })
    }
}

const CACHE: [(header::HeaderName, &str); 1] = [(header::CACHE_CONTROL, "private, no-store")];

pub async fn list() -> Result<impl IntoResponse, ServerError> {
    let skills = BUNDLED
        .iter()
        .map(Definition::manifest)
        .collect::<Result<_, _>>()?;
    Ok((CACHE, Json(SkillCatalog { skills })))
}

pub async fn read(OriginalUri(uri): OriginalUri) -> Result<impl IntoResponse, ServerError> {
    // Match the raw segment. Path<String> would also accept percent-encoded aliases.
    let name = uri.path().strip_prefix("/api/v1/skills/");
    let skill = BUNDLED
        .iter()
        .find(|skill| Some(skill.name) == name)
        .ok_or_else(|| ServerError::NotFound("skill not found".into()))?;
    Ok((CACHE, Json(skill.file()?)))
}
