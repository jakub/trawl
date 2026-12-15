// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Published agent skills (ADR-0073). Only a file read carries instructions.

use serde::{Deserialize, Serialize};

pub const SKILL_MAX_BYTES: usize = 32 * 1024;

/// One literal path segment, in the ASCII subset used by trawl.
pub fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillCatalog {
    pub skills: Vec<SkillManifest>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillManifest {
    pub name: String,
    pub description: String,
    /// SHA-256 of the final UTF-8 file, including frontmatter.
    pub digest: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillFile {
    pub text: String,
}

/// UTF-8 bytes. The other half of the file budget belongs to the bundle and heading.
pub const GUIDANCE_MAX_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillOperation {
    Publish,
    Reset,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillDraft {
    pub name: String,
    pub expected_revision: u64,
    pub operation: SkillOperation,
    /// Literal Markdown for publication, empty for reset.
    pub guidance: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillPreview {
    pub text: String,
    pub digest: String,
    pub preview_id: String,
    /// Opaque to clients. A restart requires a fresh preview.
    pub proof: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillCommit<D = SkillDraft> {
    pub draft: D,
    pub preview_id: String,
    pub proof: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillChange<O = SkillOperation> {
    pub revision: u64,
    pub operation: O,
    pub actor: crate::investigations::Actor,
    pub at: String,
    /// The exact file at publication time, even after a bundle upgrade.
    pub digest: String,
    pub preview_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillPublication {
    pub name: String,
    pub bundled: String,
    pub guidance: String,
    pub revision: u64,
    pub last_change: Option<SkillChange>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillPublications {
    pub skills: Vec<SkillPublication>,
}

pub const SKILL_DESCRIPTION_MAX_CHARS: usize = 1024;
pub const SKILL_CATALOG_LIMIT: usize = 100;

pub fn valid_custom_name(name: &str) -> bool {
    valid_name(name) && !name.starts_with("trawl-")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CustomOperation {
    Create,
    Edit,
    Retire,
    Restore,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomDraft {
    pub name: String,
    pub expected_revision: u64,
    pub operation: CustomOperation,
    /// Both fields must be empty for retire and restore. Those operations
    /// always use the retained content at the specified revision.
    pub description: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomSkill {
    pub name: String,
    pub description: String,
    pub body: String,
    pub retired: bool,
    pub revision: u64,
    pub last_change: SkillChange<CustomOperation>,
}

/// The publisher loads one full record on demand. Only the retired list
/// needs a cursor, since active names already have a fixed upper bound.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomSkills {
    pub names: Vec<String>,
    pub next_after: Option<String>,
}
