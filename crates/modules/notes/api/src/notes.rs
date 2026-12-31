//! Pages, the tree and content (plan D4, D16): the DTOs of the page operations.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_core::Version;
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_core::time::Timestamp;

use crate::spaces::nullable;
use crate::{AgentPolicy, NoteId, SpaceId, SpaceKind, SpaceRole};

/// Who changed a page and through which actor (ADR-0004).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Attribution {
    /// The accountable user.
    pub user_id: UserId,
    /// The actor that acted.
    pub via: Actor,
}

/// The space a page is in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct NoteSpace {
    /// The space id.
    pub id: SpaceId,
    /// The space name; `null` for a caller who has the page through a share only and therefore
    /// does not know the space (NTS-FR-91).
    pub name: Option<String>,
    /// The space kind.
    pub kind: SpaceKind,
}

/// The workspace project of a space or a page: what a screen needs to name it (ADR-0112).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = NotesProjectRef)]
pub struct ProjectRef {
    /// The project id.
    pub id: uuid::Uuid,
    /// The URL slug.
    pub slug: String,
    /// The display name.
    pub name: String,
}

/// An ancestor in a page's breadcrumbs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Breadcrumb {
    /// The ancestor's key.
    pub key: String,
    /// The ancestor's title.
    pub title: String,
}

/// An entity a page is attached to, resolved for the viewer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AttachedRef {
    /// The entity's reference, such as `T-205`.
    #[serde(rename = "ref")]
    #[schema(rename = "ref")]
    pub reference: String,
    /// Its title when the viewer may read it.
    pub title: Option<String>,
}

/// A page, as the API returns it (ADR-0004 entity fields, ADR-0021 `ref`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Note {
    /// The id (UUIDv7).
    pub id: NoteId,
    /// The human key, `N-<n>`.
    pub key: String,
    /// The reference, the same string as `key`.
    #[serde(rename = "ref")]
    #[schema(rename = "ref")]
    pub reference: String,
    /// The optimistic-concurrency version (the `ETag`).
    pub version: Version,
    /// When the page was created.
    pub created_at: Timestamp,
    /// When the page last changed (metadata or body).
    pub updated_at: Timestamp,
    /// Who created the page.
    pub created_by: Attribution,
    /// Who last changed the page.
    pub updated_by: Attribution,
    /// When the page was archived; `null` unless archived.
    pub archived_at: Option<Timestamp>,
    /// When the page was trashed; `null` unless in the trash.
    pub deleted_at: Option<Timestamp>,
    /// The canonical application path, `/notes/N-1`.
    pub url: String,
    /// The number in the key.
    pub number: i64,
    /// The space.
    pub space: NoteSpace,
    /// The workspace project of the page, its space's (ADR-0112); absent for a page with none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectRef>,
    /// The parent's key, when there is a parent the viewer can read.
    pub parent: Option<String>,
    /// The ancestors from the top.
    pub breadcrumbs: Vec<Breadcrumb>,
    /// The title, 1 to 255 characters.
    pub title: String,
    /// An emoji or icon name.
    pub icon: Option<String>,
    /// The owner.
    pub owner_id: UserId,
    /// The page's own agent policy; `null` inherits.
    pub agent_policy: Option<AgentPolicy>,
    /// The policy in force (own, an ancestor's or the space's).
    pub effective_agent_policy: AgentPolicy,
    /// The persisted document sequence the content projection reflects.
    pub doc_version: i64,
    /// The entities the page is attached to.
    pub attached: Vec<AttachedRef>,
    /// Whether an agent created the page.
    pub created_by_agent: bool,
    /// The caller's role on the page: the higher of `space_role` and of a share that reaches it.
    pub role: SpaceRole,
    /// The caller's role through the space; `null` when the caller has the page through a share
    /// only. Moving, ordering, trashing and sharing need this one.
    pub space_role: Option<SpaceRole>,
    /// How many people the page is shared with, here and on the pages above (NTS-FR-91).
    pub share_count: i64,
}

/// The body of `POST /api/v1/notes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateNote {
    /// The space.
    pub space_id: SpaceId,
    /// The parent's key or id; the top level when absent.
    #[serde(default)]
    pub parent: Option<String>,
    /// The title; "Untitled" when absent.
    #[serde(default)]
    pub title: Option<String>,
    /// An emoji or icon name.
    #[serde(default)]
    pub icon: Option<String>,
    /// The workspace project, by slug or id (ADR-0112). A page takes its space's project; a
    /// different one is `422 notes.space_other_project`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// The initial body in Wrapt Markdown (at most 1 MB); one empty paragraph when absent.
    #[serde(default)]
    pub markdown: Option<String>,
    /// References to attach the page to (at most 20).
    #[serde(default)]
    pub attach_to: Vec<String>,
    /// Place the page after this sibling.
    #[serde(default)]
    pub after: Option<String>,
    /// Place the page before this sibling.
    #[serde(default)]
    pub before: Option<String>,
    /// Service-level deduplication key (AG7): the same key with the same request returns the
    /// page the first call created; the same key with another request is refused with
    /// `idempotency_key_reused`. Scoped to the caller (a person, or an agent subject and the
    /// user it acts for). At most 200 characters. The HTTP `Idempotency-Key` header is separate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

/// The body of `PATCH /api/v1/notes/{key}` (JSON merge patch).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NotePatch {
    /// A new title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// A new icon; `null` clears it.
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = Option<String>)]
    pub icon: Option<Option<String>>,
    /// A new own agent policy; `null` inherits.
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = Option<AgentPolicy>)]
    pub agent_policy: Option<Option<AgentPolicy>>,
}

/// The body of `POST /api/v1/notes/{key}:move`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MoveNote {
    /// The new parent's key; `null` moves to the top level; absent keeps the parent.
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = Option<String>)]
    pub parent: Option<Option<String>>,
    /// The new space.
    #[serde(default)]
    pub space_id: Option<SpaceId>,
    /// Place the page after this sibling.
    #[serde(default)]
    pub after: Option<String>,
    /// Place the page before this sibling.
    #[serde(default)]
    pub before: Option<String>,
    /// Confirms that moving changes who can see the pages.
    #[serde(default)]
    pub confirm_visibility_change: bool,
}

/// A page in a list or query result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct NoteSummary {
    /// The id (UUIDv7).
    pub id: NoteId,
    /// The human key, `N-<n>`.
    pub key: String,
    /// The reference, the same string as `key`.
    #[serde(rename = "ref")]
    #[schema(rename = "ref")]
    pub reference: String,
    /// The optimistic-concurrency version.
    pub version: Version,
    /// The title.
    pub title: String,
    /// An emoji or icon name.
    pub icon: Option<String>,
    /// The space.
    pub space_id: SpaceId,
    /// The workspace project of the page (ADR-0112); absent for a page with none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectRef>,
    /// The parent's key.
    pub parent: Option<String>,
    /// The owner.
    pub owner_id: UserId,
    /// Whether an agent created the page.
    pub created_by_agent: bool,
    /// When the page was created.
    pub created_at: Timestamp,
    /// When the page last changed (metadata or body).
    pub updated_at: Timestamp,
}

/// A page in the caller's trash: the root of a trashed batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TrashedNote {
    /// The id.
    pub id: NoteId,
    /// The key.
    pub key: String,
    /// The title.
    pub title: String,
    /// The icon.
    pub icon: Option<String>,
    /// The space the page was in.
    pub space_id: SpaceId,
    /// When the page was trashed; it is purged 30 days later.
    pub deleted_at: Timestamp,
    /// Who trashed it.
    pub deleted_by: UserId,
    /// How many pages the batch holds (the root and its subtree).
    pub pages: i64,
}

/// The body of `POST /api/v1/notes/{key}:attach` and `:detach`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AttachNote {
    /// The reference of the entity.
    pub target: String,
}

/// One live page in a space's tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TreeNode {
    /// The id.
    pub id: NoteId,
    /// The key.
    pub key: String,
    /// The title.
    pub title: String,
    /// The icon.
    pub icon: Option<String>,
    /// The parent's key.
    pub parent: Option<String>,
    /// The order among siblings.
    pub rank: String,
    /// The number of live children.
    pub child_count: i64,
    /// Whether the page itself is shared with people (NTS-FR-91); its sub-pages come with it.
    pub shared: bool,
    /// The caller's role on the page: the space's, or a higher one from a share.
    pub role: SpaceRole,
}

/// How the body is returned by `GET /api/v1/notes/{key}/content`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ContentFormat {
    /// Wrapt Markdown (the default).
    #[default]
    Markdown,
    /// ProseMirror JSON.
    Prosemirror,
}

/// One heading of a page's outline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct OutlineEntry {
    /// The heading block's id.
    pub id: String,
    /// The heading level.
    pub level: u8,
    /// The heading text.
    pub text: String,
}

/// The answer of `GET /api/v1/notes/{key}/content`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct NoteContent {
    /// The document version the content reflects (usable as `base_version`).
    pub doc_version: i64,
    /// The format of `body`.
    pub format: ContentFormat,
    /// The Markdown (a window of it when `truncated`) or the ProseMirror JSON.
    pub body: serde_json::Value,
    /// The page's outline.
    pub outline: Vec<OutlineEntry>,
    /// Whether `body` is a window of a longer text.
    pub truncated: bool,
    /// The cursor of the next window.
    pub next_cursor: Option<String>,
}

/// What `GET /api/v1/notes/{key}/content` asks for (plan D16).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentRequest {
    /// Markdown (windowed) or ProseMirror JSON (whole).
    pub format: ContentFormat,
    /// Mark every block that has an id with a `<!-- id:… -->` line (Markdown only).
    pub block_ids: bool,
    /// Only the section under this heading (its text or its block id).
    pub section: Option<String>,
    /// Render the live document when the stored projection is older than this version.
    pub min_version: Option<i64>,
    /// The `next_cursor` of the previous window.
    pub cursor: Option<String>,
}

/// A page's content with what the HTTP layer needs to answer: the entity tag and the resource
/// the body shows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContentRead {
    /// The content.
    pub content: NoteContent,
    /// The page.
    pub note_id: NoteId,
    /// The page's version (the `ETag`).
    pub version: Version,
}

/// A page as a Markdown document with YAML front matter (`GET /api/v1/notes/{key}/export`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NoteExport {
    /// The page's key, such as `N-12`.
    pub key: String,
    /// The page.
    pub note_id: NoteId,
    /// The page's version (the `ETag`).
    pub version: Version,
    /// The document: front matter, a blank line, the Markdown.
    pub document: String,
}

/// Largest `limit` of [`ChangedSince`].
pub const CHANGED_SINCE_MAX: u32 = 200;

/// Input of `NotesService::changed_since`: pages changed at or after `since`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ChangedSince {
    /// Inclusive lower bound on `updated_at`.
    pub since: Timestamp,
    /// Most rows to return, 1 to 200.
    pub limit: u32,
}

/// One changed page as `changed_since` reports it: no body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct NoteChange {
    /// The human key, `N-<n>`.
    pub key: String,
    /// The title, as the caller may read it.
    pub title: String,
    /// The space.
    pub space_id: SpaceId,
    /// `org` for a page of a workspace space, `restricted` otherwise (ADR-0009).
    pub visibility: NoteVisibility,
    /// The page's data class, if any.
    pub data_class: Option<String>,
    /// When the page was created.
    pub created_at: Timestamp,
    /// When the page last changed (metadata or body).
    pub updated_at: Timestamp,
}

/// Who can read a page, as ADR-0009 names it.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema, ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum NoteVisibility {
    /// Everyone in the organisation.
    Org,
    /// Only the listed principals.
    Restricted,
}
