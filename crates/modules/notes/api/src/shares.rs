//! Sharing one page with people (NTS-FR-91): a share gives one person a role on a page and its
//! sub-pages. It only adds access.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_core::id::UserId;
use wrapt_core::time::Timestamp;

use crate::{Breadcrumb, NoteId, SpaceId, SpaceRole};

/// What a share lets a person do on the page and its sub-pages.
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
pub enum ShareRole {
    /// Reads.
    Viewer,
    /// Reads and comments.
    Commenter,
    /// Reads, comments, edits and adds sub-pages.
    Editor,
}

impl ShareRole {
    /// The wire and database string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.role().as_str()
    }

    /// Parses the wire and database string.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "viewer" => Some(Self::Viewer),
            "commenter" => Some(Self::Commenter),
            "editor" => Some(Self::Editor),
            _ => None,
        }
    }

    /// The same role in the terms of a space. A share never gives `admin`.
    #[must_use]
    pub const fn role(self) -> SpaceRole {
        match self {
            Self::Viewer => SpaceRole::Viewer,
            Self::Commenter => SpaceRole::Commenter,
            Self::Editor => SpaceRole::Editor,
        }
    }
}

/// One person a page is shared with, here or on a page above.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct NoteShare {
    /// The person.
    pub user_id: UserId,
    /// Their role.
    pub role: ShareRole,
    /// When the page was shared with them.
    pub created_at: Timestamp,
    /// Who shared it.
    pub created_by: UserId,
    /// Whether the share is on a page above and comes down to this one. It is changed there.
    pub inherited: bool,
    /// The page above, when the caller can read it; `null` for a share on this page, and when
    /// `inherited` comes from a page the caller cannot open.
    pub from: Option<Breadcrumb>,
}

/// The answer of `GET /api/v1/notes/{key}/shares`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct NoteShares {
    /// The people, those of this page first, then those of the pages above, nearest first.
    pub items: Vec<NoteShare>,
    /// Whether the caller may share the page, change a role and remove a share.
    pub can_manage: bool,
    /// Whose private space the page is in; `null` in a teamspace.
    pub private_owner_id: Option<UserId>,
}

/// The body of `POST /api/v1/notes/{key}/shares`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AddShare {
    /// The person: an active member of the page's project, not a guest.
    pub user_id: UserId,
    /// Their role.
    pub role: ShareRole,
}

/// The body of `PATCH /api/v1/notes/{key}/shares/{user_id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SharePatch {
    /// The new role.
    pub role: ShareRole,
}

/// How a page at the top of the Shared section got there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SharedBy {
    /// Who shared it.
    pub by: UserId,
    /// When (of several, the latest).
    pub at: Timestamp,
    /// How many people it is shared with.
    pub people: i64,
}

/// One page of the Shared section (`GET /api/v1/notes/shared`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SharedNode {
    /// The id.
    pub id: NoteId,
    /// The key.
    pub key: String,
    /// The title.
    pub title: String,
    /// The icon.
    pub icon: Option<String>,
    /// The parent's key when the parent is in this list too; `null` for a page at the top.
    pub parent: Option<String>,
    /// The order among siblings.
    pub rank: String,
    /// The number of live children.
    pub child_count: i64,
    /// The space the page is in, for a new sub-page. Its name is never told here.
    pub space_id: SpaceId,
    /// The caller's role on the page.
    pub role: SpaceRole,
    /// Whether it is the caller's own private page, shared with others.
    pub mine: bool,
    /// Who shared it and when; `null` for a page that only comes with the page above it.
    pub share: Option<SharedBy>,
}
