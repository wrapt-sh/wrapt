//! Library skill delivery (ADR-0094 decision 8): the core serves the files of one pinned skill
//! version to the control plane, which relays them to threadd.

use serde::{Deserialize, Serialize};

/// Query of `GET /sandbox/{id}/skills/{name}/{version}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillQuery {
    /// The sandbox generation; stale -> `409 stale_generation`.
    pub generation: u64,
    /// A plugin id: set only on a harness skill request (PL6); the library route refuses it. On
    /// the harness route it must equal the path's plugin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    /// The plugin version of a harness skill request; as `plugin`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_version: Option<String>,
}

/// One file of a delivered skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxSkillFile {
    /// A relative path (`SKILL.md`, `scripts/run.sh`).
    pub path: String,
    /// Whether the file is executable.
    pub executable: bool,
    /// The content, base64 (standard alphabet, padded).
    pub content_b64: String,
}

/// A pinned skill version with its files. Answered only for a name and version in the thread's
/// own record, also after the skill was deleted; `Cache-Control: no-store`; never logged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxSkill {
    /// The skill name.
    pub name: String,
    /// The content version.
    pub version: i32,
    /// SHA-256 of the canonical file list, lowercase hex; threadd verifies it.
    pub digest: String,
    /// The files, sorted by path.
    pub files: Vec<SandboxSkillFile>,
}

/// A skill of a pinned plugin harness with its files (PL6, `GET /sandbox/{id}/harness-skills/
/// {plugin}/{version}/{name}`). Answered only for a plugin and version in the thread's own pins;
/// `Cache-Control: no-store`; never logged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxHarnessSkill {
    /// The plugin id.
    pub plugin: String,
    /// The plugin version.
    pub plugin_version: String,
    /// The skill name.
    pub name: String,
    /// SHA-256 of the canonical file list, lowercase hex (ADR-0094); threadd verifies it against
    /// the digest in the binding.
    pub digest: String,
    /// The files, sorted by path.
    pub files: Vec<SandboxSkillFile>,
}
