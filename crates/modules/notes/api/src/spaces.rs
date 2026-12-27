//! Spaces and members (plan D3, D16).

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_core::Version;
use wrapt_core::id::UserId;
use wrapt_core::time::Timestamp;

use crate::SpaceId;

/// Who can see a space and how its pages are protected (plan D3).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema, ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SpaceKind {
    /// Everyone in the organisation (pages are `org`).
    Workspace,
    /// Members only (pages are `restricted` to the space).
    Restricted,
    /// One person's own space; no other members.
    Private,
}

impl SpaceKind {
    /// The wire and database string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Workspace => "workspace",
            Self::Restricted => "restricted",
            Self::Private => "private",
        }
    }

    /// Parses the wire and database string.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "workspace" => Some(Self::Workspace),
            "restricted" => Some(Self::Restricted),
            "private" => Some(Self::Private),
            _ => None,
        }
    }
}

/// A role in a space, ordered from the least to the most powerful (NTS-FR-90).
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
    ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SpaceRole {
    /// Reads.
    Viewer,
    /// Reads and comments.
    Commenter,
    /// Reads, comments and edits.
    Editor,
    /// Edits and manages the space and its members.
    Admin,
}

impl SpaceRole {
    /// The wire and database string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Commenter => "commenter",
            Self::Editor => "editor",
            Self::Admin => "admin",
        }
    }

    /// Parses the wire and database string.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "viewer" => Some(Self::Viewer),
            "commenter" => Some(Self::Commenter),
            "editor" => Some(Self::Editor),
            "admin" => Some(Self::Admin),
            _ => None,
        }
    }
}

/// What agents may do to a page without review (ADR-0034).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema, ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AgentPolicy {
    /// Agents' edits apply at once.
    Direct,
    /// Agents' edits wait for review.
    Review,
    /// Agents may only read.
    ReadOnly,
}

impl AgentPolicy {
    /// The wire and database string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Review => "review",
            Self::ReadOnly => "read_only",
        }
    }

    /// Parses the wire and database string.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "direct" => Some(Self::Direct),
            "review" => Some(Self::Review),
            "read_only" => Some(Self::ReadOnly),
            _ => None,
        }
    }
}

/// A space, as the API returns it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Space {
    /// The id (UUIDv7).
    pub id: SpaceId,
    /// The external reference, `notes_space:<id>`.
    #[serde(rename = "ref")]
    #[schema(rename = "ref")]
    pub reference: String,
    /// The optimistic-concurrency version (the `ETag`).
    pub version: Version,
    /// The name, 1 to 100 characters.
    pub name: String,
    /// An emoji or icon name.
    pub icon: Option<String>,
    /// The kind; fixed at creation.
    pub kind: SpaceKind,
    /// The owner of a private space.
    pub owner_id: Option<UserId>,
    /// The order among spaces.
    pub rank: String,
    /// The role every member of the organisation holds in a workspace space without a member
    /// row.
    pub default_role: SpaceRole,
    /// The agent policy pages inherit.
    pub default_agent_policy: AgentPolicy,
    /// The workspace project of the space (ADR-0112); absent for a space with none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<crate::ProjectRef>,
    /// The caller's effective role in the space, `null` when none.
    pub my_role: Option<SpaceRole>,
    /// How many people are in a restricted space; `null` for a workspace space (everyone in its
    /// project) and a private one.
    #[serde(default)]
    pub member_count: Option<i64>,
    /// When the space was created.
    pub created_at: Timestamp,
    /// When the space last changed.
    pub updated_at: Timestamp,
    /// When the space was archived; `null` unless archived.
    pub archived_at: Option<Timestamp>,
}

/// The body of `POST /api/v1/notes/spaces`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateSpace {
    /// The name, 1 to 100 characters.
    pub name: String,
    /// An emoji or icon name.
    #[serde(default)]
    pub icon: Option<String>,
    /// `workspace` (admins) or `restricted` (members); a private space is never created here.
    pub kind: SpaceKind,
    /// The default role; `editor` when absent.
    #[serde(default)]
    pub default_role: Option<SpaceRole>,
    /// The default agent policy; `direct` when absent.
    #[serde(default)]
    pub default_agent_policy: Option<AgentPolicy>,
    /// The workspace project, by slug or id (ADR-0112); absent: the caller's only project (the
    /// Default project while isolation is off), else `422 project.required`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

/// The body of `PATCH /api/v1/notes/spaces/{id}` (JSON merge patch).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SpacePatch {
    /// A new name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// A new icon; `null` clears it.
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = Option<String>)]
    pub icon: Option<Option<String>>,
    /// A new default role (`viewer`, `commenter` or `editor`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_role: Option<SpaceRole>,
    /// A new default agent policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_agent_policy: Option<AgentPolicy>,
}

/// A supplied nullable member becomes `Some(None)` for `null`; absence stays `None`.
pub(crate) fn nullable<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

/// A member of a space.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SpaceMember {
    /// The member.
    pub user_id: UserId,
    /// Their role.
    pub role: SpaceRole,
    /// When they were added.
    pub created_at: Timestamp,
    /// Who added them.
    pub created_by: UserId,
}

/// The body of `POST /api/v1/notes/spaces/{id}/members`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AddMember {
    /// The user to add (a guest is refused).
    pub user_id: UserId,
    /// Their role.
    pub role: SpaceRole,
}

/// The body of `PATCH /api/v1/notes/spaces/{id}/members/{user_id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MemberPatch {
    /// The new role.
    pub role: SpaceRole,
}

#[cfg(test)]
mod wire_roles_tests {
    use super::*;

    /// Adding a variant breaks this match: extend the list in the test below and the fixture.
    #[allow(dead_code)]
    fn every_variant_is_listed(role: SpaceRole) {
        match role {
            SpaceRole::Viewer | SpaceRole::Commenter | SpaceRole::Editor | SpaceRole::Admin => {}
        }
    }

    /// The collab socket's `joined.role` is this enum's wire string; the editor package pins the same
    /// list (`packages/editor/src/provider/wire-roles.json`) so the two sides cannot drift.
    #[test]
    fn wire_names_match_the_editor_fixture() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../packages/editor/src/provider/wire-roles.json"
        ))
        .expect("fixture parses");
        let emitted: Vec<&str> = [
            SpaceRole::Viewer,
            SpaceRole::Commenter,
            SpaceRole::Editor,
            SpaceRole::Admin,
        ]
        .iter()
        .map(|r| r.as_str())
        .collect();
        let pinned: Vec<&str> = fixture["notes"]
            .as_array()
            .expect("array")
            .iter()
            .map(|v| v.as_str().expect("string"))
            .collect();
        assert_eq!(emitted, pinned);
    }
}
