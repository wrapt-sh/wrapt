//! The agent contract of Boards (ADR-0103, plan BD6): the item hash, the write batches agents
//! send, the shapes the apply and revert paths exchange, and the pure validation of a batch.
//!
//! Everything here is plain data and pure functions: the document actor, the service, MCP and
//! the CLI build on these shapes. Conventions:
//!
//! - **Temporary ids.** Items of an add batch carry `tmp:<name>` ids ([`is_temp_id`]); the
//!   server replaces them with real item ids. A temporary id may be used as a connector end
//!   (`c.a.i`, `c.b.i`) or as the parent (`p`) of another item of the same batch; real item ids
//!   may be used there too and name items already on the board.
//! - **Hashes.** [`item_hash`] is returned as `hash` by every read (`h` is the item height in the
//!   portable JSON) and sent back as `expect` in update patches.
//! - **Coordinates** are pixels at 100% zoom in the board's world space, origin top-left; the
//!   `x`/`y` of an item with a parent frame are relative to the frame.

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use wrapt_core::FieldError;

use crate::{
    BoardItem, BoardsError, Connector, ITEM_TYPES, MAX_TEXT_CHARS, check_item_data,
    check_item_total, check_tags, is_item_id, is_temp_id,
};

/// Most items in one agent batch (the agent ceiling of ADR-0009).
pub const MAX_BATCH_ITEMS: usize = 20;
/// Most bytes of a serialized agent batch. Keeps the operations, the reason and the proposal
/// overhead under C8's 65,536-byte payload limit.
pub const MAX_BATCH_BYTES: usize = 48 * 1024;
/// Most write batches per agent session per minute.
pub const MAX_BATCHES_PER_MINUTE: usize = 30;
/// Length of an item hash in hex characters.
pub const HASH_LEN: usize = 12;

/// Item types an agent may create: everything except `image`, which needs an upload. A `file`
/// card names an existing files-service id (the agent cannot upload), an `embed` is inert until a
/// person loads its preview (ADR-0057), and `stroke` and `table` carry their data in `d`
/// ([`check_item_data`]).
pub const AGENT_TYPES: &[&str] = &[
    "sticky",
    "text",
    "shape",
    "card",
    "ref_card",
    "frame",
    "connector",
    "stroke",
    "table",
    "embed",
    "file",
];

/// The sixteen sticky colour names (the Miro names, ADR-0102); the same list as
/// `packages/board-engine/src/painter/palette.ts`.
pub const STICKY_COLORS: &[&str] = &[
    "gray",
    "light_yellow",
    "yellow",
    "orange",
    "light_green",
    "green",
    "dark_green",
    "cyan",
    "light_pink",
    "pink",
    "violet",
    "red",
    "light_blue",
    "blue",
    "dark_blue",
    "black",
];

/// The theme colour tokens an item style may name (`palette.ts` `Theme.tokens`).
pub const THEME_TOKENS: &[&str] = &[
    "ink",
    "muted",
    "subtle",
    "line",
    "line2",
    "surface",
    "sunken",
    "bg",
    "accent",
    "accentSoft",
    "good",
    "warn",
    "bad",
    "frame",
    "frameLine",
];

/// The style keys that take a colour.
pub const COLOR_KEYS: &[&str] = &["fill", "stroke", "color"];

/// Whether `token` is a colour an item style may use: a sticky name, a theme token, `none` or a
/// literal `#rgb` / `#rrggbb` hex colour.
#[must_use]
pub fn is_palette_color(token: &str) -> bool {
    token == "none"
        || STICKY_COLORS.contains(&token)
        || THEME_TOKENS.contains(&token)
        || is_hex_color(token)
}

fn is_hex_color(s: &str) -> bool {
    s.strip_prefix('#')
        .is_some_and(|h| matches!(h.len(), 3 | 6) && h.chars().all(|c| c.is_ascii_hexdigit()))
}

// ---------------------------------------------------------------- hash

fn canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(m) => {
            let sorted: BTreeMap<&String, &Value> = m.iter().collect();
            out.push('{');
            for (i, (k, v)) in sorted.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(k.clone()).to_string());
                out.push(':');
                canonical(v, out);
            }
            out.push('}');
        }
        Value::Array(a) => {
            out.push('[');
            for (i, v) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical(v, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// The canonical JSON of a value: object keys sorted at every level, no whitespace.
#[must_use]
pub fn canonical_json(v: &Value) -> String {
    let mut out = String::new();
    canonical(v, &mut out);
    out
}

/// Hex of the first [`HASH_LEN`] characters of the SHA-256 of `text`.
#[must_use]
pub fn short_hash(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    let mut out = String::with_capacity(HASH_LEN);
    for byte in digest.iter().take(HASH_LEN / 2) {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// The hash of an item: 12 hex characters of the SHA-256 of its canonical JSON in the flat form
/// without `up` (the last-edit clock). Stable across key order. Reads return it as `hash`;
/// update patches send it back as `expect`.
#[must_use]
pub fn item_hash(item: &BoardItem) -> String {
    let mut v = serde_json::to_value(item).unwrap_or(Value::Null);
    if let Value::Object(m) = &mut v {
        m.remove("up");
    }
    short_hash(&canonical_json(&v))
}

// ---------------------------------------------------------------- input shapes

/// One item of an add batch, in the portable flat form with a temporary id. Unknown keys are
/// refused (agents' typos must not be silently dropped). `x` and `y` are both given or both
/// absent; absent means "place it for me" ([`Layout`]); `w` and `h` default per type.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentItemInput {
    /// Temporary id `tmp:<name>`; optional unless another item refers to this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The type, one of [`AGENT_TYPES`].
    pub t: String,
    /// Left (relative to the parent frame when `p` is set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    /// Top.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    /// Width.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub w: Option<f64>,
    /// Height.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub h: Option<f64>,
    /// Rotation in degrees.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r: Option<f64>,
    /// Parent frame: a temporary id of a frame in this batch or the id of a frame on the board.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p: Option<String>,
    /// Style (`fill`, `stroke`, `color` take palette names, theme tokens, `none` or hex).
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub s: Map<String, Value>,
    /// Type data (`ref`, `title`, `body`, `cells`, `pts`, `url`, ...), validated per kind.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub d: Map<String, Value>,
    /// Tags (at most 10 of at most 24 characters); stored as `d.tags`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    /// The text, Markdown subset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Connector data; its ends may name temporary ids of this batch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub c: Option<Connector>,
}

/// The grid of a layout hint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GridSpec {
    /// Columns, 1 to 20.
    pub cols: u32,
    /// Gap between cells in pixels, 0 to 1000; default 16.
    #[serde(default = "default_gap", skip_serializing_if = "is_default_gap")]
    pub gap: f64,
}

fn default_gap() -> f64 {
    16.0
}

fn is_default_gap(g: &f64) -> bool {
    (*g - 16.0).abs() < f64::EPSILON
}

/// Where to put items that have no `x`/`y`.
///
/// - `near`: an item id on the board. A normal item: the new items go to its right, in its
///   parent space. A frame: the new items without a `p` go **inside** that frame.
/// - `grid`: row-major cells of uniform size; without it the items flow in rows of up to five
///   with a 24 px gap.
///
/// Placed items never overlap existing items in the same space; when the hinted spot is taken
/// the whole block moves to the free space right of the content.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Layout {
    /// An item or frame id on the board.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub near: Option<String>,
    /// Grid cells.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grid: Option<GridSpec>,
}

/// An add batch (`boards.add_items`, `boards.create_board` initial items): at most
/// [`MAX_BATCH_ITEMS`] items and [`MAX_BATCH_BYTES`] serialized.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentBatch {
    /// The items.
    pub items: Vec<AgentItemInput>,
    /// Placement for items without coordinates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<Layout>,
    /// Why the agent is doing this (shown to reviewers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Z-order change of a patch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ZOrder {
    /// Above every item of the same parent.
    Front,
    /// Below every item of the same parent.
    Back,
}

/// A patch of one existing item. Every patch carries `expect`, the `hash` the agent read; a
/// patch without it is refused with `428` ([`BoardsError::PreconditionRequired`]). Only the
/// fields present change; `s` and `d` merge key by key (a `null` value removes the key).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ItemPatch {
    /// The item id.
    pub id: String,
    /// The hash from the read (12 hex characters). Required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect: Option<String>,
    /// Left.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    /// Top.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    /// Width.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub w: Option<f64>,
    /// Height.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub h: Option<f64>,
    /// Rotation in degrees.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r: Option<f64>,
    /// Frame membership: absent leaves it, `null` detaches, an id moves the item into that
    /// frame (`x`/`y` are then relative to it).
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Option<String>")]
    pub p: Option<Option<String>>,
    /// New text, Markdown subset (replaces the whole text; applied as a minimal splice).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Style keys to merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub s: Option<Map<String, Value>>,
    /// Type-data keys to merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub d: Option<Map<String, Value>>,
    /// Tags, stored as `d.tags` (replaces the list).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    /// Z-order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub z: Option<ZOrder>,
}

fn double_option<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

/// An update batch (`boards.update_items`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentUpdate {
    /// The patches.
    pub patches: Vec<ItemPatch>,
    /// Why the agent is doing this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

// ---------------------------------------------------------------- output shapes

/// How an agent write ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentEditStatus {
    /// Applied now.
    Applied,
    /// Held for review as a C8 proposal.
    Proposed,
    /// Recorded only (`record_only` token policy); nothing changed.
    Recorded,
}

/// An item an add batch created.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AddedItem {
    /// The temporary id the batch used, when it used one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tmp_id: Option<String>,
    /// The real item id.
    pub id: String,
    /// The item's hash as written (usable as `expect`).
    pub hash: String,
}

/// An item an update batch changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChangedItem {
    /// The item id.
    pub id: String,
    /// Its hash after the change (usable as `expect`).
    pub hash: String,
}

/// The result of `boards.add_items` and `boards.update_items`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentEditOutcome {
    /// How it ended.
    pub status: AgentEditStatus,
    /// Items created, in input order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added: Vec<AddedItem>,
    /// Items changed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<ChangedItem>,
    /// Token for `boards.revert_edit` (the `agent_edit` id); present when applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revert_token: Option<String>,
    /// The proposal key (`PC-n`) when proposed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal: Option<String>,
    /// The document sequence after the write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_seq: Option<i64>,
    /// Items a layout helper left alone because they are locked (`boards.arrange_items`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
}

/// One item that stopped a batch: expected hash, what it is now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExpectConflict {
    /// The item id.
    pub id: String,
    /// The hash the patch expected.
    pub expected: String,
    /// The item's hash now; `None` when the item no longer exists.
    pub hash: Option<String>,
    /// The item as it is now (flat form), `None` when it no longer exists.
    pub current: Option<Value>,
}

/// Fields of an item the revert logic restores independently: `g` (x, y, w, h, r, p), `text`,
/// `s`, `d`, `z`, `lock`, `pr` and `c`.
pub const FIELD_GROUPS: &[&str] = &["g", "text", "s", "d", "z", "lock", "pr", "c"];

/// What an applied batch did to one item; the list is stored in `boards.agent_edit` and drives
/// the revert.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ItemEdit {
    /// The item id.
    pub id: String,
    /// The item before the batch; `None` when the batch added it.
    pub before: Option<BoardItem>,
    /// The field groups the batch changed (empty for an added item).
    #[serde(default)]
    pub groups: Vec<String>,
    /// Per changed group, the hash of the group right after the batch (see the revert logic in
    /// `wrapt-boards`).
    #[serde(default)]
    pub after_groups: BTreeMap<String, String>,
    /// The hash of the whole item right after the batch ([`item_hash`]).
    pub after_hash: String,
}

/// One thing a revert could not undo because people changed it since.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RevertConflict {
    /// The item id.
    pub id: String,
    /// The field group (`g`, `text`, ...); `None` for the whole item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Why: `changed_since`, `deleted` or `has_new_children`.
    pub reason: String,
}

/// The result of `boards.revert_edit`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct RevertOutcome {
    /// Items whose changed fields were restored.
    #[serde(default)]
    pub restored: Vec<String>,
    /// Items the batch added that were untouched and are now removed.
    #[serde(default)]
    pub removed: Vec<String>,
    /// What was left alone because people changed it since.
    #[serde(default)]
    pub conflicts: Vec<RevertConflict>,
}

/// Read format of `boards.read_items`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReadFormat {
    /// The portable item JSON with a `hash` per item.
    #[default]
    Json,
    /// A frame-by-frame outline with item ids as anchors.
    Markdown,
}

/// A world-space rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Region {
    /// Left.
    pub x: f64,
    /// Top.
    pub y: f64,
    /// Width.
    pub w: f64,
    /// Height.
    pub h: f64,
}

/// Selection of `boards.read_items`; the filters combine with AND.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadItems {
    /// Items by id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ids: Vec<String>,
    /// Items inside this frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<String>,
    /// Items intersecting this region.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<Region>,
    /// Item types.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<String>,
    /// Tags: an item matches when it has any of them (`d.tags`, case-insensitive).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Text search.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub q: Option<String>,
    /// Output format.
    #[serde(default)]
    pub format: ReadFormat,
    /// Also return the connectors that touch the selection.
    #[serde(default)]
    pub include_connectors: bool,
    /// Also return comment counts per item.
    #[serde(default)]
    pub include_comments: bool,
    /// Cursor from a previous page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// An item as a read returns it: the flat item plus its `hash`.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema, Deserialize)]
pub struct ItemView {
    /// The item.
    #[serde(flatten)]
    pub item: BoardItem,
    /// [`item_hash`] of the item, to send back as `expect`.
    pub hash: String,
}

impl ItemView {
    /// The view of `item`.
    #[must_use]
    pub fn new(item: BoardItem) -> Self {
        let hash = item_hash(&item);
        Self { item, hash }
    }
}

/// One page of `boards.read_items` (24,000 characters at most, `continue` for more).
#[derive(Debug, Clone, PartialEq, Default, Serialize, JsonSchema, Deserialize)]
pub struct ItemsPage {
    /// The items (json format).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<ItemView>,
    /// The outline (markdown format).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markdown: Option<String>,
    /// Pass as `cursor` to continue; absent on the last page.
    #[serde(default, rename = "continue", skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    /// Comment counts per item id (`include_comments`); only items with comments appear.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub comments: std::collections::BTreeMap<String, u32>,
    /// The document sequence read.
    pub doc_seq: i64,
}

// ---------------------------------------------------------------- validation

struct Problems(Vec<FieldError>);

impl Problems {
    fn add(&mut self, pointer: impl Into<String>, code: &str, message: impl Into<String>) {
        self.0.push(FieldError::new(pointer, code, message));
    }

    fn finish(self) -> Result<(), BoardsError> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(BoardsError::Invalid(self.0))
        }
    }
}

fn check_finite(p: &mut Problems, at: &str, key: &str, n: Option<f64>, positive: bool) {
    if let Some(n) = n
        && (!n.is_finite() || (positive && n <= 0.0))
    {
        let what = if positive {
            "a positive number"
        } else {
            "a finite number"
        };
        p.add(format!("{at}/{key}"), "invalid", format!("must be {what}"));
    }
}

fn check_style(p: &mut Problems, at: &str, s: &Map<String, Value>) {
    for key in COLOR_KEYS {
        match s.get(*key) {
            None | Some(Value::Null) => {}
            Some(Value::String(c)) if is_palette_color(c) => {}
            Some(_) => p.add(
                format!("{at}/{key}"),
                "unknown_color",
                "must be a sticky colour name, a theme token, `none` or a hex colour",
            ),
        }
    }
}

fn check_text(p: &mut Problems, at: &str, text: Option<&str>) {
    if text.is_some_and(|t| t.chars().count() > MAX_TEXT_CHARS) {
        p.add(
            format!("{at}/text"),
            "too_long",
            format!("at most {MAX_TEXT_CHARS} characters"),
        );
    }
}

fn check_batch_size(p: &mut Problems, value: &impl Serialize, pointer: &str) {
    if serde_json::to_vec(value).map_or(0, |b| b.len()) > MAX_BATCH_BYTES {
        p.add(
            pointer,
            "too_large",
            format!("the batch is larger than {} KB", MAX_BATCH_BYTES / 1024),
        );
    }
}

fn check_end(p: &mut Problems, at: &str, end: &crate::Endpoint, tmps: &BTreeSet<&str>) {
    match (&end.i, end.x, end.y) {
        (Some(target), None, None) => {
            if is_temp_id(target) {
                if !tmps.contains(target.as_str()) {
                    p.add(
                        format!("{at}/i"),
                        "unknown_tmp_id",
                        "names a temporary id that no item of this batch has",
                    );
                }
            } else if !is_item_id(target) {
                p.add(
                    format!("{at}/i"),
                    "invalid",
                    "must be a temporary or an item id",
                );
            }
        }
        (None, Some(x), Some(y)) => {
            if !x.is_finite() || !y.is_finite() {
                p.add(at, "invalid", "the point must be finite");
            }
        }
        _ => p.add(
            at,
            "invalid",
            "must be attached (`i`) or free (`x` and `y`)",
        ),
    }
}

impl AgentBatch {
    /// Checks the batch without looking at the board: 1 to [`MAX_BATCH_ITEMS`] items and at
    /// most [`MAX_BATCH_BYTES`] serialized, creatable types, finite sizes, palette colours, the
    /// text limit, the temporary-id graph (unique `tmp:` ids; connector ends and parents name
    /// ids of this batch or real item ids; parents are frames; frames do not nest), `x` and `y`
    /// together, and the layout hint. Whether real ids exist is checked against the board by
    /// the apply path.
    ///
    /// # Errors
    /// [`BoardsError::Invalid`] with one field error per problem, pointing into the batch.
    pub fn validate(&self) -> Result<(), BoardsError> {
        let mut p = Problems(Vec::new());
        if self.items.is_empty() || self.items.len() > MAX_BATCH_ITEMS {
            p.add(
                "/items",
                "invalid_count",
                format!("a batch holds 1 to {MAX_BATCH_ITEMS} items"),
            );
        }
        check_batch_size(&mut p, self, "/items");

        let mut tmps: BTreeSet<&str> = BTreeSet::new();
        let mut frames: BTreeSet<&str> = BTreeSet::new();
        for (n, item) in self.items.iter().enumerate() {
            let at = format!("/items/{n}");
            if let Some(id) = &item.id {
                if !is_temp_id(id) {
                    p.add(
                        format!("{at}/id"),
                        "invalid",
                        "must be a temporary id like `tmp:a`",
                    );
                } else if !tmps.insert(id.as_str()) {
                    p.add(
                        format!("{at}/id"),
                        "duplicate",
                        "this temporary id is used twice",
                    );
                } else if item.t == "frame" {
                    frames.insert(id.as_str());
                }
            }
        }
        for (n, item) in self.items.iter().enumerate() {
            let at = format!("/items/{n}");
            if !AGENT_TYPES.contains(&item.t.as_str()) {
                let code = if ITEM_TYPES.contains(&item.t.as_str()) {
                    "not_creatable"
                } else {
                    "unknown_type"
                };
                p.add(
                    format!("{at}/t"),
                    code,
                    format!("agents create {AGENT_TYPES:?}"),
                );
            }
            if item.x.is_some() != item.y.is_some() {
                p.add(
                    format!("{at}/x"),
                    "invalid",
                    "give both `x` and `y`, or neither",
                );
            }
            for (key, v) in [("x", item.x), ("y", item.y), ("r", item.r)] {
                check_finite(&mut p, &at, key, v, false);
            }
            for (key, v) in [("w", item.w), ("h", item.h)] {
                check_finite(&mut p, &at, key, v, true);
            }
            check_style(&mut p, &format!("{at}/s"), &item.s);
            check_text(&mut p, &at, item.text.as_deref());
            let mut data = item.d.clone();
            if let Some(tags) = &item.tags {
                if item.d.contains_key("tags") {
                    p.add(
                        format!("{at}/tags"),
                        "duplicate",
                        "give tags in `tags` or in `d.tags`, not both",
                    );
                }
                data.insert(
                    "tags".to_owned(),
                    Value::Array(tags.iter().cloned().map(Value::String).collect()),
                );
            }
            if AGENT_TYPES.contains(&item.t.as_str()) {
                for e in check_item_data(&item.t, &item.s, &data, &at, true) {
                    // Tags given in `tags` are reported at `{at}/tags`.
                    let pointer = match item.tags {
                        Some(_) => {
                            e.pointer
                                .replacen(&format!("{at}/d/tags"), &format!("{at}/tags"), 1)
                        }
                        None => e.pointer,
                    };
                    p.0.push(FieldError::new(pointer, e.code, e.message));
                }
            }
            if let Some(e) = check_item_total(&item.s, &data, item.text.as_deref(), &at) {
                p.0.push(e);
            }
            if let Some(parent) = &item.p {
                if item.t == "frame" {
                    p.add(
                        format!("{at}/p"),
                        "invalid",
                        "a frame cannot sit inside a frame",
                    );
                } else if is_temp_id(parent) {
                    if !frames.contains(parent.as_str()) {
                        p.add(
                            format!("{at}/p"),
                            "invalid",
                            "must be a frame of this batch or on the board",
                        );
                    }
                } else if !is_item_id(parent) {
                    p.add(
                        format!("{at}/p"),
                        "invalid",
                        "must be a temporary or an item id",
                    );
                }
            }
            if item.t == "connector" {
                match &item.c {
                    None => p.add(
                        format!("{at}/c"),
                        "required",
                        "a connector needs `c` with ends `a` and `b`",
                    ),
                    Some(c) => {
                        check_end(&mut p, &format!("{at}/c/a"), &c.a, &tmps);
                        check_end(&mut p, &format!("{at}/c/b"), &c.b, &tmps);
                        if c.lb
                            .as_deref()
                            .is_some_and(|t| t.chars().count() > MAX_TEXT_CHARS)
                        {
                            p.add(format!("{at}/c/lb"), "too_long", "label too long");
                        }
                    }
                }
            } else if item.c.is_some() {
                p.add(format!("{at}/c"), "invalid", "only connectors have `c`");
            }
        }
        if let Some(layout) = &self.layout {
            if let Some(near) = &layout.near
                && !is_item_id(near)
            {
                p.add(
                    "/layout/near",
                    "invalid",
                    "must be the id of an item on the board",
                );
            }
            if let Some(g) = &layout.grid {
                if !(1..=20).contains(&g.cols) {
                    p.add("/layout/grid/cols", "invalid", "1 to 20 columns");
                }
                if !g.gap.is_finite() || !(0.0..=1000.0).contains(&g.gap) {
                    p.add("/layout/grid/gap", "invalid", "0 to 1000 pixels");
                }
            }
        }
        p.finish()
    }
}

fn is_expect(s: &str) -> bool {
    s.len() == HASH_LEN
        && s.chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

impl ItemPatch {
    /// Whether the patch changes anything besides carrying `expect`.
    #[must_use]
    pub fn has_changes(&self) -> bool {
        self.x.is_some()
            || self.y.is_some()
            || self.w.is_some()
            || self.h.is_some()
            || self.r.is_some()
            || self.p.is_some()
            || self.text.is_some()
            || self.s.is_some()
            || self.d.is_some()
            || self.tags.is_some()
            || self.z.is_some()
    }
}

impl AgentUpdate {
    /// Checks the batch without looking at the board: 1 to [`MAX_BATCH_ITEMS`] patches, at
    /// most [`MAX_BATCH_BYTES`], item ids, one patch per item, at least one change per patch,
    /// finite numbers, palette colours, the text limit and the parent grammar (a real frame id
    /// or `null`; temporary ids are not accepted here). A missing `expect` is reported last, so
    /// that a batch that is otherwise wrong says so first.
    ///
    /// # Errors
    /// [`BoardsError::Invalid`] for malformed input; [`BoardsError::PreconditionRequired`] when
    /// otherwise valid patches lack `expect` (`428`, ADR-0004).
    pub fn validate(&self) -> Result<(), BoardsError> {
        let mut p = Problems(Vec::new());
        if self.patches.is_empty() || self.patches.len() > MAX_BATCH_ITEMS {
            p.add(
                "/patches",
                "invalid_count",
                format!("a batch holds 1 to {MAX_BATCH_ITEMS} patches"),
            );
        }
        check_batch_size(&mut p, self, "/patches");
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut missing = false;
        for (n, patch) in self.patches.iter().enumerate() {
            let at = format!("/patches/{n}");
            if !is_item_id(&patch.id) {
                p.add(format!("{at}/id"), "invalid", "must be an item id");
            } else if !seen.insert(patch.id.as_str()) {
                p.add(format!("{at}/id"), "duplicate", "one patch per item");
            }
            match &patch.expect {
                None => missing = true,
                Some(e) if !is_expect(e) => p.add(
                    format!("{at}/expect"),
                    "invalid",
                    "must be a `hash` returned by boards.read_items (12 lowercase hex characters)",
                ),
                Some(_) => {}
            }
            if !patch.has_changes() {
                p.add(at.clone(), "empty", "the patch changes nothing");
            }
            for (key, v) in [("x", patch.x), ("y", patch.y), ("r", patch.r)] {
                check_finite(&mut p, &at, key, v, false);
            }
            for (key, v) in [("w", patch.w), ("h", patch.h)] {
                check_finite(&mut p, &at, key, v, true);
            }
            if let Some(s) = &patch.s {
                check_style(&mut p, &format!("{at}/s"), s);
            }
            check_text(&mut p, &at, patch.text.as_deref());
            if let Some(tags) = &patch.tags {
                check_tags(
                    &mut p.0,
                    &format!("{at}/tags"),
                    &Value::Array(tags.iter().cloned().map(Value::String).collect()),
                );
            }
            if let Some(Some(parent)) = &patch.p
                && !is_item_id(parent)
            {
                p.add(
                    format!("{at}/p"),
                    "invalid",
                    "must be the id of a frame on the board, or null",
                );
            }
        }
        p.finish()?;
        if missing {
            return Err(BoardsError::PreconditionRequired);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- layout helpers (BD7c2)

/// Most pixels of a gap or padding in a layout helper.
pub const MAX_LAYOUT_GAP: f64 = 1000.0;

fn default_layout_gap() -> f64 {
    16.0
}

fn default_padding() -> f64 {
    24.0
}

/// An item a layout helper works on, with the hash the caller read (`expect`, required).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ItemRef {
    /// The item id.
    pub id: String,
    /// The hash from the read (12 hex characters). Required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect: Option<String>,
}

/// The grid of an arrangement.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArrangeGrid {
    /// Columns, 1 to 20.
    pub cols: u32,
    /// Gap between cells in pixels, 0 to 1000; default 16.
    #[serde(default = "default_layout_gap")]
    pub gap: f64,
}

/// A gap between items.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArrangeGap {
    /// Gap in pixels, 0 to 1000; default 16.
    #[serde(default = "default_layout_gap")]
    pub gap: f64,
}

/// How `boards.arrange_items` lays the items out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ArrangeLayout {
    /// Row-major cells, `cols` columns.
    Grid(ArrangeGrid),
    /// One column, top to bottom.
    Column(ArrangeGap),
    /// One row, left to right.
    Row(ArrangeGap),
}

/// `boards.arrange_items`: lays up to 20 items out in a grid, column or row, in the order
/// given, anchored at the top-left of their bounding box.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArrangeItems {
    /// The items, in layout order.
    pub items: Vec<ItemRef>,
    /// The layout.
    pub layout: ArrangeLayout,
    /// Why the agent is doing this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// The side of `near` an item is placed on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    /// Right of the other item.
    Right,
    /// Left of it.
    Left,
    /// Above it.
    Above,
    /// Below it.
    Below,
}

/// `boards.place_item`: puts one item next to another.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlaceItem {
    /// The item to move.
    pub item: ItemRef,
    /// The item to place it next to.
    pub near: String,
    /// Which side of `near`.
    pub side: Side,
    /// Gap in pixels, 0 to 1000; default 16.
    #[serde(default = "default_layout_gap")]
    pub gap: f64,
    /// Why the agent is doing this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// `boards.fit_frame`: resizes a frame to the union of its children plus padding. The children
/// are every item of the frame (at most 19): their frame-relative positions are rebased in the
/// same batch so they keep their place on the board.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FitFrame {
    /// The frame.
    pub frame: ItemRef,
    /// Every child of the frame.
    pub children: Vec<ItemRef>,
    /// Space around the children in pixels, 0 to 1000; default 24.
    #[serde(default = "default_padding")]
    pub padding: f64,
    /// Why the agent is doing this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// A layout helper call as the actor and the review proposal keep it: the caller's arguments
/// as sent, with their hashes. The target positions are computed from the live document when
/// the call is applied.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", content = "v", rename_all = "snake_case")]
pub enum LayoutWrite {
    /// `boards.arrange_items`.
    Arrange(ArrangeItems),
    /// `boards.place_item`.
    Place(PlaceItem),
    /// `boards.fit_frame`.
    FitFrame(FitFrame),
}

fn check_ref(p: &mut Problems, at: &str, r: &ItemRef, missing: &mut bool) {
    if !is_item_id(&r.id) {
        p.add(format!("{at}/id"), "invalid", "must be an item id");
    }
    match &r.expect {
        None => *missing = true,
        Some(e) if !is_expect(e) => p.add(
            format!("{at}/expect"),
            "invalid",
            "must be a `hash` returned by boards.read_items (12 lowercase hex characters)",
        ),
        Some(_) => {}
    }
}

fn check_gap(p: &mut Problems, at: &str, gap: f64) {
    if !gap.is_finite() || !(0.0..=MAX_LAYOUT_GAP).contains(&gap) {
        p.add(at, "invalid", "must be between 0 and 1000 pixels");
    }
}

impl LayoutWrite {
    /// The reason the agent gave.
    #[must_use]
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Arrange(a) => a.reason.as_deref(),
            Self::Place(a) => a.reason.as_deref(),
            Self::FitFrame(a) => a.reason.as_deref(),
        }
    }

    /// The items the call reads and may rewrite, with their hashes, in call order (a frame
    /// first for `fit_frame`).
    #[must_use]
    pub fn refs(&self) -> Vec<&ItemRef> {
        match self {
            Self::Arrange(a) => a.items.iter().collect(),
            Self::Place(a) => vec![&a.item],
            Self::FitFrame(a) => std::iter::once(&a.frame).chain(&a.children).collect(),
        }
    }

    /// Checks the call without looking at the board: 1 to [`MAX_BATCH_ITEMS`] rewritten items
    /// (`fit_frame` rewrites the frame and every child, so at most 19 children), item ids, no
    /// duplicates, gaps and padding of 0 to 1000 pixels, 1 to 20 grid columns. A missing
    /// `expect` is reported last, as for [`AgentUpdate::validate`].
    ///
    /// # Errors
    /// [`BoardsError::Invalid`] for malformed input; [`BoardsError::PreconditionRequired`] when
    /// otherwise valid references lack `expect`.
    pub fn validate(&self) -> Result<(), BoardsError> {
        let mut p = Problems(Vec::new());
        let mut missing = false;
        match self {
            Self::Arrange(a) => {
                if a.items.is_empty() || a.items.len() > MAX_BATCH_ITEMS {
                    p.add(
                        "/items",
                        "invalid_count",
                        format!("a call holds 1 to {MAX_BATCH_ITEMS} items"),
                    );
                }
                match &a.layout {
                    ArrangeLayout::Grid(g) => {
                        if !(1..=20).contains(&g.cols) {
                            p.add("/layout/grid/cols", "invalid", "1 to 20 columns");
                        }
                        check_gap(&mut p, "/layout/grid/gap", g.gap);
                    }
                    ArrangeLayout::Column(g) => check_gap(&mut p, "/layout/column/gap", g.gap),
                    ArrangeLayout::Row(g) => check_gap(&mut p, "/layout/row/gap", g.gap),
                }
                for (n, r) in a.items.iter().enumerate() {
                    check_ref(&mut p, &format!("/items/{n}"), r, &mut missing);
                }
            }
            Self::Place(a) => {
                check_ref(&mut p, "/item", &a.item, &mut missing);
                if !is_item_id(&a.near) {
                    p.add("/near", "invalid", "must be an item id");
                } else if a.near == a.item.id {
                    p.add(
                        "/near",
                        "invalid",
                        "an item cannot be placed next to itself",
                    );
                }
                check_gap(&mut p, "/gap", a.gap);
            }
            Self::FitFrame(a) => {
                if a.children.is_empty() {
                    p.add(
                        "/children",
                        "empty",
                        "a frame without children cannot be fitted",
                    );
                }
                if a.children.len() + 1 > MAX_BATCH_ITEMS {
                    p.add(
                        "/children",
                        "invalid_count",
                        format!(
                            "the frame and its children are rewritten together: at most {} children",
                            MAX_BATCH_ITEMS - 1
                        ),
                    );
                }
                check_ref(&mut p, "/frame", &a.frame, &mut missing);
                for (n, r) in a.children.iter().enumerate() {
                    check_ref(&mut p, &format!("/children/{n}"), r, &mut missing);
                }
                check_gap(&mut p, "/padding", a.padding);
            }
        }
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        for (n, r) in self.refs().into_iter().enumerate() {
            if !seen.insert(r.id.as_str()) {
                p.add(format!("/refs/{n}"), "duplicate", "one entry per item");
            }
        }
        check_batch_size(&mut p, self, "/");
        p.finish()?;
        if missing {
            return Err(BoardsError::PreconditionRequired);
        }
        Ok(())
    }
}
