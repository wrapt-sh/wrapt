//! Folders: the workspace collections of the Boards list (plan BD7b, ADR-0101 section 3). A
//! folder has no owner and no permissions; a board is in zero or one folder.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::Version;
use wrapt_core::time::Timestamp;

/// The longest folder name, in characters.
pub const MAX_FOLDER_NAME: usize = 80;

/// The most folders a workspace holds.
pub const MAX_FOLDERS: usize = 200;

/// A folder, as the API returns it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct BoardFolder {
    /// The id (UUIDv7).
    #[schema(value_type = String)]
    pub id: Uuid,
    /// The name, 1 to 80 characters, unique ignoring case.
    pub name: String,
    /// The optimistic-concurrency version (the `ETag`).
    pub version: Version,
    /// How many boards the caller can see in the folder: live boards, not archived, trashed or
    /// templates.
    pub board_count: i64,
    /// When the folder was created.
    pub created_at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,
    /// The platform project the folder belongs to (ADR-0112); a folder the backfill has not
    /// reached reads as the first project.
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub project_id: Option<Uuid>,
}

/// The body of `POST /api/v1/board-folders`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateBoardFolder {
    /// The name, 1 to 80 characters.
    pub name: String,
    /// The platform project to create the folder in, by slug or id (ADR-0112); absent is the
    /// caller's only project (the first project while isolation is off).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

/// The body of `PATCH /api/v1/board-folders/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BoardFolderPatch {
    /// The new name, 1 to 80 characters.
    pub name: String,
}

/// Which folder a board list shows: the boards in one folder, or the boards in none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FolderFilter {
    /// Boards that are in no folder (`folder=none`).
    Unfiled,
    /// Boards in this folder (`folder=<id>`).
    In(Uuid),
}

impl FolderFilter {
    /// The wire text: `none` or the folder id.
    #[must_use]
    pub fn as_text(self) -> String {
        match self {
            Self::Unfiled => "none".to_owned(),
            Self::In(id) => id.to_string(),
        }
    }

    /// Parses `none` or a folder id.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        if text == "none" {
            return Some(Self::Unfiled);
        }
        Uuid::parse_str(text).ok().map(Self::In)
    }
}

impl Serialize for FolderFilter {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.as_text())
    }
}

impl<'de> Deserialize<'de> for FolderFilter {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        Self::parse(&text).ok_or_else(|| serde::de::Error::custom("expected `none` or a folder id"))
    }
}
