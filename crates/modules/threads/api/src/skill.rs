//! The skills library (ADR-0094, PRD-04 THR-FR-160 to 169): Agent Skills folders that threads
//! can start with. Everyone signed in (not agents, not guests) reads; administrators write.
//! Every save is an immutable numbered version.

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp, Version};

use crate::{SkillId, ThreadsError};

/// Where a listed skill comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SkillSource {
    /// Part of the thread image: read-only, always present.
    BuiltIn,
    /// Stored in the library: administrators edit it.
    Library,
}

/// Who ships a built-in skill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BuiltInOrigin {
    /// The Wrapt plugin (`sdks/agent-plugin`). The pre-rename wire name stays this release
    /// (ADR-0113, RN3).
    #[serde(rename = "harness")]
    Wrapt,
}

/// One file of a skill. `SKILL.md` is required; the others are UTF-8 text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SkillFile {
    /// A relative path, at most 4 segments deep (`SKILL.md`, `scripts/run.sh`).
    pub path: String,
    /// The text content.
    pub content: String,
    /// Whether the file is executable on the machine.
    #[serde(default)]
    pub executable: bool,
}

/// A skill in the list: a built-in or a library skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SkillSummary {
    /// The id; absent for a built-in.
    pub id: Option<SkillId>,
    /// The name (`^[a-z0-9]+(-[a-z0-9]+)*$`, at most 64 characters).
    pub name: String,
    /// What the skill is for (the frontmatter `description` of its latest version).
    pub description: String,
    /// Built-in or library.
    pub source: SkillSource,
    /// Who ships a built-in; absent for a library skill.
    pub origin: Option<BuiltInOrigin>,
    /// The latest content version number (`v1`, `v2`, ...); absent for a built-in.
    pub latest_version: Option<i32>,
    /// The entity version (the ETag); absent for a built-in.
    pub version: Option<Version>,
    /// When the latest version was saved; absent for a built-in.
    pub updated_at: Option<Timestamp>,
    /// The name of the person who saved the latest version; absent for a built-in.
    pub updated_by: Option<String>,
    /// When it was deleted, if it was (administrators only).
    pub deleted_at: Option<Timestamp>,
}

/// A library skill with the files of one version (the latest unless said otherwise).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Skill {
    /// The id.
    pub id: SkillId,
    /// The name.
    pub name: String,
    /// The description of this version.
    pub description: String,
    /// The entity version (also the ETag).
    pub version: Version,
    /// The content version number of the files below.
    pub content_version: i32,
    /// The latest content version number.
    pub latest_version: i32,
    /// SHA-256 of the canonical file list of this version, lowercase hex.
    pub digest: String,
    /// The note saved with this version.
    pub change_note: String,
    /// The files, sorted by path.
    pub files: Vec<SkillFile>,
    /// When this version was saved.
    pub updated_at: Timestamp,
    /// The name of the person who saved this version.
    pub updated_by: String,
    /// When it was deleted, if it was (administrators only).
    pub deleted_at: Option<Timestamp>,
}

/// A row of a skill's history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SkillVersionSummary {
    /// The version number, from 1.
    pub version: i32,
    /// The description of this version.
    pub description: String,
    /// SHA-256 of the canonical file list, lowercase hex.
    pub digest: String,
    /// The note saved with it.
    pub change_note: String,
    /// The total size of the files in bytes.
    pub size_bytes: i64,
    /// How many files it has.
    pub file_count: i32,
    /// When it was saved.
    pub created_at: Timestamp,
    /// The name of the person who saved it.
    pub created_by: String,
}

/// One content version with its files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SkillVersion {
    /// The history row.
    #[serde(flatten)]
    pub summary: SkillVersionSummary,
    /// The files, sorted by path.
    pub files: Vec<SkillFile>,
}

/// Creates a library skill. The `name` equals the `name` in the SKILL.md frontmatter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateSkill {
    /// The library name.
    pub name: String,
    /// The files, `SKILL.md` among them; its frontmatter carries the description.
    pub files: Vec<SkillFile>,
    /// A note for the history.
    #[serde(default)]
    pub change_note: Option<String>,
}

/// Saves new content of a skill as the next version. The files replace the old ones.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateSkill {
    /// The full new file list.
    pub files: Vec<SkillFile>,
    /// A note for the history.
    #[serde(default)]
    pub change_note: Option<String>,
}

/// Creates a skill from a zip of a skill folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportSkill {
    /// The library name; the frontmatter `name` of the zip's SKILL.md when absent.
    #[serde(default)]
    pub name: Option<String>,
    /// The zip, base64 (standard alphabet), at most 512 KiB decoded.
    pub zip_base64: String,
}

/// `threads.skill.created`, `threads.skill.updated` and `threads.skill.deleted`: names and
/// versions only, never content, so the events are organisation-visible.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillEventV1 {
    /// The skill id.
    #[schemars(with = "String")]
    pub id: Uuid,
    /// The name.
    pub name: String,
    /// The latest content version number after the change.
    pub version: i32,
    /// Who made the change.
    #[schemars(with = "String")]
    pub actor: Uuid,
}

/// The skills service: members read, administrators write; agents and guests are refused.
#[wrapt_core::contract]
#[async_trait]
pub trait SkillsService: Send + Sync {
    /// Lists built-in and live library skills, by name. An administrator may add deleted ones.
    async fn list(&self, cx: &Ctx, deleted: bool) -> Result<Vec<SkillSummary>, ThreadsError>;
    /// One library skill, latest version.
    async fn get(&self, cx: &Ctx, id: SkillId) -> Result<Skill, ThreadsError>;
    /// Creates a skill (administrators).
    async fn create(&self, cx: &Ctx, input: CreateSkill) -> Result<Skill, ThreadsError>;
    /// Creates a skill from a zip (administrators).
    async fn import(&self, cx: &Ctx, input: ImportSkill) -> Result<Skill, ThreadsError>;
    /// Saves a new version (administrators); a stale `expected` is a version conflict.
    async fn update(
        &self,
        cx: &Ctx,
        id: SkillId,
        input: UpdateSkill,
        expected: Option<Version>,
    ) -> Result<Skill, ThreadsError>;
    /// Deletes a skill softly (administrators); versions stay for threads that pinned them. A
    /// stale `expected` is a version conflict and deletes nothing.
    async fn delete(
        &self,
        cx: &Ctx,
        id: SkillId,
        expected: Option<Version>,
    ) -> Result<(), ThreadsError>;
    /// The history of a skill, newest first.
    async fn versions(
        &self,
        cx: &Ctx,
        id: SkillId,
    ) -> Result<Vec<SkillVersionSummary>, ThreadsError>;
    /// One version with its files.
    async fn version(
        &self,
        cx: &Ctx,
        id: SkillId,
        version: i32,
    ) -> Result<SkillVersion, ThreadsError>;
    /// Saves the files of an old version as a new version (administrators).
    async fn restore_version(
        &self,
        cx: &Ctx,
        id: SkillId,
        version: i32,
        expected: Option<Version>,
    ) -> Result<Skill, ThreadsError>;
}

/// A live library skill a person may pick in the start dialog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SkillOption {
    /// The name.
    pub name: String,
    /// What the skill is for.
    pub description: String,
    /// The latest content version number, the one a new thread pins.
    pub latest_version: i32,
}

/// A skill of a thread, by name: a library skill with the version the thread pinned, or a
/// built-in image skill (no version).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ThreadSkillView {
    /// The name.
    pub name: String,
    /// The pinned content version; absent for a built-in.
    pub version: Option<i32>,
    /// Whether it is a built-in image skill.
    pub builtin: bool,
}
