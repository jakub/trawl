// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Skills are served by the installation. Neither transport caches a catalog
//! or trusts a previous listing as authorization to read a file.

use rmcp::model::{Skill, SkillFrontmatter, SkillResource, SkillResources, validate_skills};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer};
use trawl_api::skills::{SKILL_MAX_BYTES, valid_name};
use trawl_client::ClientError;

use super::{Backend, TrawlServer};

pub(super) const URI_PREFIX: &str = "skill://";

pub(super) fn missing() -> ErrorData {
    ErrorData::resource_not_found("no such resource", None)
}

pub(super) fn name(uri: &str) -> Option<&str> {
    uri.strip_prefix(URI_PREFIX)
        .and_then(|path| path.strip_suffix("/SKILL.md"))
        .filter(|name| valid_name(name))
}

fn unavailable() -> ErrorData {
    ErrorData::internal_error("could not read skills from trawld", None)
}

impl<B: Backend> TrawlServer<B> {
    pub(super) async fn skill_request<T>(
        &self,
        context: &RequestContext<RoleServer>,
        request: impl Future<Output = Result<T, ClientError>>,
        not_found: fn() -> ErrorData,
    ) -> Result<T, ErrorData> {
        // HTTP's service future may be dropped before rmcp's spawned handler.
        // Bound that handler too, so it releases the admission permits.
        let read = async {
            match self.deadline {
                Some(deadline) => tokio::time::timeout_at(deadline, request)
                    .await
                    .map_err(|_| unavailable())?,
                None => request.await,
            }
            .map_err(|error| match error {
                ClientError::Server { status: 404, .. } => not_found(),
                _ => unavailable(),
            })
        };
        tokio::select! {
            result = read => result,
            () = context.ct.cancelled() => Err(unavailable()),
        }
    }

    pub(super) async fn skills(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> Result<Vec<Skill>, ErrorData> {
        // A 404 on the catalog means the installation lacks the route.
        let catalog = self
            .skill_request(context, self.backend.skill_catalog(), unavailable)
            .await?;
        let mut skills = Vec::with_capacity(catalog.skills.len());
        for entry in catalog.skills {
            if !valid_name(&entry.name) || entry.size > SKILL_MAX_BYTES as u64 {
                return Err(unavailable());
            }
            let uri = format!("{URI_PREFIX}{}/SKILL.md", entry.name);
            let file = SkillResource::new(&uri, entry.digest, entry.size);
            skills.push(Skill::new(
                uri,
                SkillFrontmatter::new(entry.name, entry.description),
                SkillResources::Files(vec![file]),
            ));
        }
        validate_skills(&skills).map_err(|_| unavailable())?;
        Ok(skills)
    }
}
