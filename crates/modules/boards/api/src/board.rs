//! Boards, members, versions and the list query (PRD-11, ADR-0101 section 1).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::Version;
use wrapt_core::id::UserId;
use wrapt_core::time::Timestamp;

use crate::{BoardId, BoardItem, FolderFilter};

macro_rules! text_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident => $text:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(
            Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
            schemars::JsonSchema, ToSchema,
        )]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($(#[$vmeta])* $variant,)+
        }

        impl $name {
            /// The wire and database string.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text,)+ }
            }

            /// Parses the wire and database string.
            #[must_use]
            pub fn parse(text: &str) -> Option<Self> {
                match text { $($text => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}

text_enum! {
    /// A role on a board, ordered from the least to the most powerful (PRD-11, ADR-0101).
    BoardRole {
        /// Reads.
        Viewer => "viewer",
        /// Reads and comments.
        Commenter => "commenter",
        /// Reads, comments and edits.
        Editor => "editor",
        /// Edits and manages the board: sharing, archive, delete.
        Owner => "owner",
    }
}

text_enum! {
    /// Who can see a board (ADR-0009): everyone in the organisation, or only the listed people.
    BoardVisibility {
        /// Every non-guest holds the board's `org_role`.
        Org => "org",
        /// Only the owner and the members.
        Restricted => "restricted",
    }
}

text_enum! {
    /// What agents may do to a board without review (ADR-0103).
    AgentPolicy {
        /// Agents' edits apply at once.
        Direct => "direct",
        /// Agents' edits wait for review.
        Review => "review",
        /// Agents may only read.
        ReadOnly => "read_only",
    }
}

text_enum! {
    /// Which boards a list shows.
    BoardFilter {
        /// Live boards that are not templates and not archived.
        All => "all",
        /// Live boards the caller owns.
        Mine => "mine",
        /// Boards the caller starred.
        Starred => "starred",
        /// Templates.
        Templates => "templates",
        /// Archived boards.
        Archived => "archived",
        /// Boards in the trash the caller may restore.
        Trash => "trash",
    }
}

text_enum! {
    /// What a company template holds (ADR-0101): a whole board, or one frame.
    TemplateShape {
        /// A whole board; the new-board picker lists these.
        Board => "board",
        /// One frame with its children, inserted into an existing board.
        Frame => "frame",
    }
}

text_enum! {
    /// The order of a board list.
    BoardSort {
        /// The caller's last opened first (boards never opened by them fall back to their last
        /// edit).
        Opened => "opened",
        /// The last edited first.
        Edited => "edited",
        /// The newest first.
        Created => "created",
        /// By title, A to Z.
        Title => "title",
    }
}

text_enum! {
    /// How a version came to be.
    VersionKind {
        /// Saved by a person, with a name.
        Manual => "manual",
        /// Taken by the system (daily, before an import or an agent's first write).
        Auto => "auto",
    }
}

impl BoardRole {
    /// Whether the role may be a board's `org_role` (everyone's role): viewer, commenter or
    /// editor.
    #[must_use]
    pub const fn is_org_role(self) -> bool {
        !matches!(self, Self::Owner)
    }
}

/// A board, as the API returns it. The document is not part of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct BoardRecord {
    /// The id (UUIDv7).
    pub id: BoardId,
    /// The key, `B-12`.
    pub key: String,
    /// The reference, the same as the key.
    #[serde(rename = "ref")]
    #[schema(rename = "ref")]
    pub reference: String,
    /// The optimistic-concurrency version (the `ETag`).
    pub version: Version,
    /// The title, 1 to 255 characters.
    pub title: String,
    /// The description, up to 10,000 characters.
    pub description: String,
    /// The owner.
    pub owner_id: UserId,
    /// Who can see the board.
    pub visibility: BoardVisibility,
    /// The role everyone holds when the board is `org`.
    pub org_role: BoardRole,
    /// What agents may do.
    pub agent_policy: AgentPolicy,
    /// The data class gating the content, if any.
    pub data_class: Option<String>,
    /// Whether the board is a template.
    pub is_template: bool,
    /// The scope of a company template.
    pub template_scope: Option<String>,
    /// The category of a template.
    pub template_category: Option<String>,
    /// Where the board came from: `{kind: template | copy | miro | agent, ref, ...}`.
    #[schema(value_type = Option<Object>)]
    pub source: Option<Value>,
    /// The thumbnail file, when one was rendered.
    #[schema(value_type = Option<String>)]
    pub thumbnail_file_id: Option<Uuid>,
    /// The folder the board is filed in; `null` when it is in none.
    #[schema(value_type = Option<String>)]
    pub folder_id: Option<Uuid>,
    /// How many items the document holds, as of the last projection.
    pub item_count: i32,
    /// The caller's effective role, `null` when none (only an unreadable board has none).
    pub my_role: Option<BoardRole>,
    /// Whether the caller starred the board.
    pub starred: bool,
    /// When the caller last opened the board.
    pub last_opened_at: Option<Timestamp>,
    /// When the board was created.
    pub created_at: Timestamp,
    /// Who created it.
    pub created_by: UserId,
    /// When it last changed.
    pub updated_at: Timestamp,
    /// Who changed it last.
    pub updated_by: UserId,
    /// When it was archived; `null` unless archived.
    pub archived_at: Option<Timestamp>,
    /// When it went to the trash; `null` unless trashed.
    pub deleted_at: Option<Timestamp>,
    /// The platform project the board belongs to (ADR-0112); a board the backfill has not
    /// reached reads as the first project.
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub project_id: Option<Uuid>,
}

/// The body of `POST /api/v1/boards`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateBoard {
    /// The title, 1 to 255 characters; "Untitled board" when absent.
    #[serde(default)]
    pub title: Option<String>,
    /// The description.
    #[serde(default)]
    pub description: Option<String>,
    /// `org` (the default) or `restricted`.
    #[serde(default)]
    pub visibility: Option<BoardVisibility>,
    /// The role of everyone on an `org` board: `viewer`, `commenter` or `editor` (the default).
    #[serde(default)]
    pub org_role: Option<BoardRole>,
    /// The template to start from: the id of a built-in template (`retrospective`) or the key of
    /// a company template board (`B-12`). Absent: a blank board.
    #[serde(default)]
    pub template: Option<String>,
    /// The platform project to create the board in, by slug or id (ADR-0112). Absent is the
    /// caller's only project (the first project while isolation is off), else
    /// `422 project.required`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

/// The body of `PATCH /api/v1/boards/{key}` (JSON merge patch). The title and description need
/// the editor role; the sharing fields need the owner.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BoardPatch {
    /// A new title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// A new description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// A new visibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<BoardVisibility>,
    /// A new role for everyone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_role: Option<BoardRole>,
    /// A new agent policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_policy: Option<AgentPolicy>,
    /// A new data class; `null` clears it.
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = Option<String>)]
    pub data_class: Option<Option<String>>,
    /// The folder to file the board in; `null` takes it out of its folder (editors).
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = Option<String>)]
    pub folder_id: Option<Option<Uuid>>,
}

/// A supplied nullable member becomes `Some(None)` for `null`; absence stays `None`.
pub(crate) fn nullable<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

impl BoardPatch {
    /// Whether the patch changes who can see or reach the board (owner-only fields).
    #[must_use]
    pub const fn touches_sharing(&self) -> bool {
        self.visibility.is_some()
            || self.org_role.is_some()
            || self.agent_policy.is_some()
            || self.data_class.is_some()
    }
}

/// A list query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ListBoards {
    /// Which boards.
    pub filter: BoardFilter,
    /// In which order.
    pub sort: BoardSort,
    /// A title search (case-insensitive substring).
    pub q: Option<String>,
    /// The page size, 1 to 200 (50 when absent).
    pub limit: Option<u32>,
    /// The `next_cursor` of the previous page.
    pub cursor: Option<String>,
    /// Only the boards in one folder, or in none (`none`).
    #[schema(value_type = Option<String>)]
    pub folder: Option<FolderFilter>,
    /// The platform project, by slug or id, or `all` for every project the caller can see;
    /// absent is the caller's only project (no filter at all while isolation is off).
    #[serde(default)]
    pub project: Option<String>,
}

impl Default for ListBoards {
    fn default() -> Self {
        Self {
            filter: BoardFilter::All,
            sort: BoardSort::Opened,
            q: None,
            limit: None,
            cursor: None,
            folder: None,
            project: None,
        }
    }
}

/// A page of boards.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct BoardPage {
    /// The boards, in order.
    pub items: Vec<BoardRecord>,
    /// The cursor of the next page, `null` on the last one.
    pub next_cursor: Option<String>,
}

/// The body of `POST /api/v1/boards/{key}:duplicate`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DuplicateBoard {
    /// The copy's title; "Copy of ..." when absent.
    #[serde(default)]
    pub title: Option<String>,
}

/// One row of a board's member list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct BoardMember {
    /// The canonical UUID of a user (groups and membership sets are not offered yet).
    #[schema(value_type = String)]
    pub principal: Uuid,
    /// The role.
    pub role: BoardRole,
    /// When the row was added.
    pub created_at: Timestamp,
    /// Who added it.
    pub created_by: UserId,
}

/// The body of `POST /api/v1/boards/{key}/members`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AddBoardMember {
    /// The user to add.
    #[schema(value_type = String)]
    pub principal: Uuid,
    /// Their role.
    pub role: BoardRole,
}

/// The body of `PATCH /api/v1/boards/{key}/members/{principal}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BoardMemberPatch {
    /// The new role.
    pub role: BoardRole,
}

/// A saved copy of a board's document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct BoardVersion {
    /// The id.
    #[schema(value_type = String)]
    pub id: Uuid,
    /// Manual (named) or automatic.
    pub kind: VersionKind,
    /// The name; set for a manual version.
    pub label: Option<String>,
    /// The document sequence the copy was taken at.
    pub doc_seq: i64,
    /// How many items the copy holds.
    pub item_count: i32,
    /// When it was taken.
    pub created_at: Timestamp,
    /// Who took it (for an automatic version, the last editor).
    pub created_by: UserId,
}

/// One version with its saved items, for a read-only preview (`GET /boards/{key}/versions/{id}`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct BoardVersionDetail {
    /// The version's metadata.
    pub version: BoardVersion,
    /// The items the version saved, as portable board JSON items.
    #[schema(value_type = Vec<Object>)]
    pub items: Vec<BoardItem>,
}

/// The body of `POST /api/v1/boards/{key}/versions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateBoardVersion {
    /// The name, 1 to 255 characters.
    pub label: String,
}

/// What restoring a version changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RestoreOutcome {
    /// The version restored.
    #[schema(value_type = String)]
    pub version_id: Uuid,
    /// Items that were gone and came back with their ids.
    pub restored: u32,
    /// Items whose fields were set back.
    pub changed: u32,
    /// Items added since the version, now deleted.
    pub removed: u32,
    /// The document sequence after the restore; `null` when nothing differed.
    pub doc_seq: Option<i64>,
}

/// Where a template comes from.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema, ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum TemplateKind {
    /// Shipped with Wrapt as portable board JSON.
    Builtin,
    /// A board a member saved as a company template.
    Company,
}

/// One shape of a template preview: a rectangle in the template's own coordinates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PreviewShape {
    /// The item type (`sticky`, `frame`, `shape`, ...).
    pub t: String,
    /// Left.
    pub x: f64,
    /// Top.
    pub y: f64,
    /// Width.
    pub w: f64,
    /// Height.
    pub h: f64,
    /// The fill colour name from the item's style, when it has one.
    pub color: Option<String>,
}

/// What the template picker draws for a built-in template: the bounds of the items and one
/// rectangle for each of the first items, in world coordinates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TemplatePreview {
    /// Left of the bounds.
    pub x: f64,
    /// Top of the bounds.
    pub y: f64,
    /// Width of the bounds.
    pub width: f64,
    /// Height of the bounds.
    pub height: f64,
    /// The shapes, frames first.
    pub shapes: Vec<PreviewShape>,
}

/// One entry of the template picker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct BoardTemplate {
    /// What `CreateBoard.template` takes: the built-in id, or the key of the template board.
    pub id: String,
    /// Built-in or company.
    pub kind: TemplateKind,
    /// The name.
    pub title: String,
    /// What it is for.
    pub description: String,
    /// The picker category: `Retrospectives`, `Planning`, `Flows`, `Brainstorm`, `Company` or a
    /// company's own.
    pub category: String,
    /// How many items it starts with.
    pub item_count: i32,
    /// The drawn preview; built-in templates only.
    pub preview: Option<TemplatePreview>,
    /// The template board of a company template, e.g. `B-12`.
    #[serde(rename = "ref")]
    #[schema(rename = "ref")]
    pub reference: Option<String>,
    /// The thumbnail file of a company template, when one was rendered.
    #[schema(value_type = Option<String>)]
    pub thumbnail_file_id: Option<Uuid>,
    /// The person who saved a company template.
    pub owner_id: Option<UserId>,
    /// Whether the caller may edit or remove it (the owner and admins; built-ins never).
    pub editable: bool,
    /// Whether it holds a whole board or one frame.
    pub shape: TemplateShape,
}

/// The body of `POST /api/v1/boards/{key}:saveAsTemplate`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SaveAsTemplate {
    /// The template's title; the board's title when absent.
    #[serde(default)]
    pub title: Option<String>,
    /// The category, up to 64 characters; `Company` when absent.
    #[serde(default)]
    pub category: Option<String>,
    /// What the template is for; the board's description when absent.
    #[serde(default)]
    pub description: Option<String>,
}

/// The body of `POST /api/v1/boards/{key}:saveFrameAsTemplate`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SaveFrameAsTemplate {
    /// The frame to save: its item id on the board.
    pub frame_id: String,
    /// The template's title; the board's title when absent.
    #[serde(default)]
    pub title: Option<String>,
    /// The category, up to 64 characters; `Company` when absent.
    #[serde(default)]
    pub category: Option<String>,
    /// What the template is for; the board's description when absent.
    #[serde(default)]
    pub description: Option<String>,
}

/// The most versions a board keeps.
pub const MAX_VERSIONS: usize = 100;
/// How long automatic versions are kept, in days.
pub const AUTO_VERSION_DAYS: i64 = 90;
/// How long a board stays in the trash before it is purged, in days.
pub const TRASH_DAYS: i64 = 30;
/// The longest board title, in characters.
pub const MAX_TITLE: usize = 255;
/// The longest board description, in characters.
pub const MAX_DESCRIPTION: usize = 10_000;

#[cfg(test)]
mod wire_roles_tests {
    use super::*;

    /// Adding a variant breaks this match: extend the list in the test below and the fixture.
    #[allow(dead_code)]
    fn every_variant_is_listed(role: BoardRole) {
        match role {
            BoardRole::Viewer | BoardRole::Commenter | BoardRole::Editor | BoardRole::Owner => {}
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
            BoardRole::Viewer,
            BoardRole::Commenter,
            BoardRole::Editor,
            BoardRole::Owner,
        ]
        .iter()
        .map(|r| r.as_str())
        .collect();
        let pinned: Vec<&str> = fixture["boards"]
            .as_array()
            .expect("array")
            .iter()
            .map(|v| v.as_str().expect("string"))
            .collect();
        assert_eq!(emitted, pinned);
    }
}
