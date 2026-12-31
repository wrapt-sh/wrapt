//! The portable board JSON (`harness-board` v1, ADR-0101 section 2 and "Implementation notes"),
//! the converter between its flat item form and the atomic form of the Yjs document (where the
//! geometry is one `g` array), the item-id grammar and the rules for reusing items (board copy,
//! template use, paste).
//!
//! The flat form has `x, y, w, h, r, p` beside the item; the atomic form has them packed as
//! `g = [x, y, w, h, r, p]`, replaced as a whole by every move, resize, rotation or reparent.
//! Text is Markdown in both forms (`text` flat, `tx` atomic): turning it into the document's
//! `Y.XmlFragment` is the document layer's job, not this crate's. Unknown keys are kept at every
//! level so that a newer writer's data survives an older reader (`meta.v` rule).

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};

/// The `format` of a portable board.
pub const FORMAT: &str = "harness-board";

/// The tag under the new product name (ADR-0113). Readers accept it next to [`FORMAT`]; writers
/// keep [`FORMAT`] until the data migration RN3.
pub const FORMAT_NEW: &str = "workplace-board";
/// The `version` of a portable board this crate reads and writes.
pub const VERSION: u32 = 1;

/// Length of an item id: 12 characters of `[A-Za-z0-9_-]` (72 random bits).
pub const ITEM_ID_LEN: usize = 12;
/// Most items on one board.
pub const MAX_ITEMS: usize = 25_000;
/// Item count at which clients warn.
pub const WARN_ITEMS: usize = 10_000;
/// Most characters of text in one item.
pub const MAX_TEXT_CHARS: usize = 20_000;
/// Most frames on one board.
pub const MAX_FRAMES: usize = 1_000;
/// Largest update frame accepted by the leader, in bytes.
pub const MAX_UPDATE_BYTES: usize = 2 * 1024 * 1024;
/// Document size at which the board becomes read-only, in bytes.
pub const MAX_DOC_BYTES: usize = 64 * 1024 * 1024;

/// The item types of the format (ADR-0101 section 2), including the ones that arrive later.
pub const ITEM_TYPES: &[&str] = &[
    "sticky",
    "text",
    "shape",
    "card",
    "ref_card",
    "frame",
    "connector",
    "image",
    "file",
    "stroke",
    "embed",
    "table",
];

/// Flat-form key names that an unknown key must never take.
const FLAT_KEYS: &[&str] = &[
    "id", "t", "x", "y", "w", "h", "r", "p", "z", "lock", "pr", "s", "d", "text", "c", "was", "by",
    "ts", "up",
];
/// Atomic-form key names that an unknown key must never take.
const ATOMIC_KEYS: &[&str] = &[
    "t", "g", "z", "lock", "pr", "s", "d", "tx", "c", "was", "by", "ts", "up",
];

/// A problem with a portable board or an item.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ItemError {
    /// `format` is not `harness-board`.
    #[error("format must be `harness-board`, not `{0}`")]
    Format(String),
    /// `version` is not supported.
    #[error("version {0} is not supported (this server reads version 1)")]
    Version(u32),
    /// An item id outside the grammar.
    #[error("item id `{0}` must be 12 characters of A-Z, a-z, 0-9, `_` or `-`")]
    Id(String),
    /// Two items share an id.
    #[error("item id `{0}` appears twice")]
    DuplicateId(String),
    /// An item type this format does not know.
    #[error("item type `{0}` is not part of the board format")]
    Type(String),
    /// Geometry that is not four numbers, a rotation and a parent, or is not finite.
    #[error("geometry is invalid: {0}")]
    Geometry(String),
    /// A parent that is not a frame on the board, or a frame inside a frame.
    #[error("parent is invalid: {0}")]
    Parent(String),
    /// A connector without ends, or an end that names a missing item.
    #[error("connector is invalid: {0}")]
    Endpoint(String),
    /// A limit of the format is exceeded.
    #[error("limit exceeded: {0}")]
    Limit(String),
    /// An unknown key that clashes with a key of the other form.
    #[error("key `{0}` is reserved by the board format")]
    Reserved(String),
    /// A key of the atomic form with the wrong type.
    #[error("atomic item is invalid: {0}")]
    Atomic(String),
}

// ---------------------------------------------------------------- id grammar

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn id_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// Whether `s` is an item id: exactly 12 characters of `[A-Za-z0-9_-]`. Such an id is a valid
/// `FRAGMENT` of ADR-0008, so `B-12#k3f9Xa2LmQ7p` is a reference to an item.
#[must_use]
pub fn is_item_id(s: &str) -> bool {
    s.len() == ITEM_ID_LEN && s.chars().all(id_char)
}

/// Whether `s` is a temporary id of an agent batch: `tmp:` and 1 to 32 characters of
/// `[A-Za-z0-9_-]`. A temporary id is never an item id.
#[must_use]
pub fn is_temp_id(s: &str) -> bool {
    s.strip_prefix("tmp:")
        .is_some_and(|rest| (1..=32).contains(&rest.len()) && rest.chars().all(id_char))
}

/// The item id for 72 bits of randomness: nine bytes as twelve base64url characters.
#[must_use]
pub fn item_id_from_bytes(bytes: [u8; 9]) -> String {
    let mut bits: u128 = 0;
    for b in bytes {
        bits = (bits << 8) | u128::from(b);
    }
    (0..ITEM_ID_LEN)
        .rev()
        .map(|i| {
            let index = usize::try_from((bits >> (6 * i)) & 63).unwrap_or(0);
            char::from(ALPHABET[index])
        })
        .collect()
}

// ---------------------------------------------------------------- geometry

/// The atomic geometry `g = [x, y, w, h, r, p]` of an item: top-left position, size, rotation in
/// degrees and the parent frame id. For an item with a parent `x` and `y` are relative to the
/// frame's top-left.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Geometry {
    /// Left.
    pub x: f64,
    /// Top.
    pub y: f64,
    /// Width.
    pub w: f64,
    /// Height.
    pub h: f64,
    /// Rotation in degrees.
    pub r: f64,
    /// Parent frame id.
    pub p: Option<String>,
}

fn number(n: f64) -> Value {
    Number::from_f64(n).map_or(Value::Null, Value::Number)
}

impl Geometry {
    /// The array stored under `g`.
    #[must_use]
    pub fn to_atomic(&self) -> Value {
        Value::Array(vec![
            number(self.x),
            number(self.y),
            number(self.w),
            number(self.h),
            number(self.r),
            self.p.clone().map_or(Value::Null, Value::String),
        ])
    }

    /// Reads a `g` array. Rotation and parent may be missing (rotation 0, no parent); anything
    /// else that is not four to six well-typed elements is refused.
    ///
    /// # Errors
    /// [`ItemError::Geometry`] when `g` is not such an array.
    pub fn from_atomic(g: &Value) -> Result<Self, ItemError> {
        let bad = |what: &str| ItemError::Geometry(what.to_owned());
        let a = g.as_array().ok_or_else(|| bad("g must be an array"))?;
        if !(4..=6).contains(&a.len()) {
            return Err(bad("g must hold x, y, w, h, r and p"));
        }
        let num = |i: usize| -> Result<f64, ItemError> {
            match a.get(i) {
                None => Ok(0.0),
                Some(v) => v.as_f64().ok_or_else(|| bad("g holds a non-number")),
            }
        };
        let p = match a.get(5) {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => return Err(bad("the parent in g must be an id or null")),
        };
        Ok(Self {
            x: num(0)?,
            y: num(1)?,
            w: num(2)?,
            h: num(3)?,
            r: num(4)?,
            p,
        })
    }
}

// ---------------------------------------------------------------- items

/// One end of a connector: attached to an item (`i`, side `s`, offset `o`, point hint `pt`) or
/// free at a world point (`x`, `y`). `was` keeps the attachment a free end replaced when its item
/// was deleted.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
pub struct Endpoint {
    /// The attached item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub i: Option<String>,
    /// The side: `auto`, `t`, `r`, `b` or `l`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub s: Option<String>,
    /// Offset along the side, 0 to 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub o: Option<f64>,
    /// The world point the end had when last edited by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pt: Option<[f64; 2]>,
    /// Free end: x.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    /// Free end: y.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    /// The attachment a free end replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub was: Option<Value>,
    /// Unknown keys, kept.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Endpoint {
    /// An end attached to `item` on `side` at `offset`, with the point hint.
    #[must_use]
    pub fn attached(item: &str, side: &str, offset: f64, pt: Option<[f64; 2]>) -> Self {
        Self {
            i: Some(item.to_owned()),
            s: Some(side.to_owned()),
            o: Some(offset),
            pt,
            ..Self::default()
        }
    }

    /// A free end at a world point.
    #[must_use]
    pub fn free(x: f64, y: f64) -> Self {
        Self {
            x: Some(x),
            y: Some(y),
            ..Self::default()
        }
    }
}

/// The data of a connector item: its two ends, shape, arrowheads, waypoints and label.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
pub struct Connector {
    /// Start.
    pub a: Endpoint,
    /// End.
    pub b: Endpoint,
    /// `straight`, `elbow` or `curved`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape: Option<String>,
    /// Arrowhead at the start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ah: Option<String>,
    /// Arrowhead at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bh: Option<String>,
    /// Waypoints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wp: Option<Vec<Value>>,
    /// The label, Markdown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lb: Option<String>,
    /// Unknown keys, kept.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// One item of a portable board, in the flat form.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
pub struct BoardItem {
    /// The item id (grammar: [`is_item_id`]).
    pub id: String,
    /// The type (`sticky`, `text`, `shape`, `card`, `ref_card`, `frame`, `connector`, ...).
    pub t: String,
    /// Left (relative to the parent frame when `p` is set).
    #[serde(default)]
    pub x: f64,
    /// Top.
    #[serde(default)]
    pub y: f64,
    /// Width.
    #[serde(default)]
    pub w: f64,
    /// Height.
    #[serde(default)]
    pub h: f64,
    /// Rotation in degrees.
    #[serde(default)]
    pub r: f64,
    /// Parent frame id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p: Option<String>,
    /// Fractional paint rank.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub z: Option<String>,
    /// Locked items ignore move and resize in the UI.
    #[serde(default, skip_serializing_if = "is_false")]
    pub lock: bool,
    /// Frame presentation rank.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<String>,
    /// Style.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub s: Map<String, Value>,
    /// Type data (`ref`, `file`, `alt`, `title`, `body`, ...).
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub d: Map<String, Value>,
    /// The text, in the Markdown subset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Connector data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub c: Option<Connector>,
    /// The attachment a deleted item left on a connector end, kept opaque.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub was: Option<Value>,
    /// Creator actor id (`user:<uuid>` or `agent:<thread ref>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// Created at, milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ts: Option<i64>,
    /// Last edit, milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub up: Option<i64>,
    /// Unknown keys, kept.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn atomic_str(m: &Map<String, Value>, key: &str) -> Result<Option<String>, ItemError> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(ItemError::Atomic(format!("`{key}` must be a string"))),
    }
}

fn atomic_obj(m: &Map<String, Value>, key: &str) -> Result<Map<String, Value>, ItemError> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(Map::new()),
        Some(Value::Object(o)) => Ok(o.clone()),
        Some(_) => Err(ItemError::Atomic(format!("`{key}` must be an object"))),
    }
}

#[allow(clippy::cast_possible_truncation)] // a millisecond clock fits an i64 exactly
fn atomic_millis(m: &Map<String, Value>, key: &str) -> Result<Option<i64>, ItemError> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            if let Some(n) = v.as_i64() {
                return Ok(Some(n));
            }
            match v.as_f64() {
                Some(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => Ok(Some(f as i64)),
                _ => Err(ItemError::Atomic(format!("`{key}` must be a whole number"))),
            }
        }
    }
}

impl BoardItem {
    /// The atomic form of the item, as the document's `items` map holds it: `g` packs
    /// `x, y, w, h, r, p`, the Markdown text is `tx`, and every other key keeps its name. Absent
    /// keys mean defaults and are not written. Unknown keys that clash with an atomic key
    /// (`g`, `tx`) are dropped; [`BoardJson::validate`] refuses them first.
    #[must_use]
    pub fn to_atomic(&self) -> Map<String, Value> {
        let mut m = Map::new();
        for (k, v) in &self.extra {
            if !ATOMIC_KEYS.contains(&k.as_str()) {
                m.insert(k.clone(), v.clone());
            }
        }
        m.insert("t".into(), Value::String(self.t.clone()));
        m.insert("g".into(), self.geometry().to_atomic());
        if let Some(z) = &self.z {
            m.insert("z".into(), Value::String(z.clone()));
        }
        if self.lock {
            m.insert("lock".into(), Value::Bool(true));
        }
        if let Some(pr) = &self.pr {
            m.insert("pr".into(), Value::String(pr.clone()));
        }
        if !self.s.is_empty() {
            m.insert("s".into(), Value::Object(self.s.clone()));
        }
        if !self.d.is_empty() {
            m.insert("d".into(), Value::Object(self.d.clone()));
        }
        if let Some(text) = &self.text {
            m.insert("tx".into(), Value::String(text.clone()));
        }
        if let Some(c) = &self.c {
            m.insert("c".into(), serde_json::to_value(c).unwrap_or(Value::Null));
        }
        if let Some(was) = &self.was {
            m.insert("was".into(), was.clone());
        }
        if let Some(by) = &self.by {
            m.insert("by".into(), Value::String(by.clone()));
        }
        if let Some(ts) = self.ts {
            m.insert("ts".into(), Value::from(ts));
        }
        if let Some(up) = self.up {
            m.insert("up".into(), Value::from(up));
        }
        m
    }

    /// The flat item with id `id` for an entry of the document's `items` map.
    ///
    /// # Errors
    /// [`ItemError::Atomic`] or [`ItemError::Geometry`] for a malformed entry,
    /// [`ItemError::Reserved`] for an unknown key that would clash with a flat key.
    pub fn from_atomic(id: &str, m: &Map<String, Value>) -> Result<Self, ItemError> {
        let t = atomic_str(m, "t")?.ok_or_else(|| ItemError::Atomic("`t` is missing".into()))?;
        let g = match m.get("g") {
            Some(g) => Geometry::from_atomic(g)?,
            None => Geometry::default(),
        };
        let c = match m.get("c") {
            None | Some(Value::Null) => None,
            Some(v) => Some(
                serde_json::from_value::<Connector>(v.clone())
                    .map_err(|e| ItemError::Atomic(format!("`c` is invalid: {e}")))?,
            ),
        };
        let lock = match m.get("lock") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err(ItemError::Atomic("`lock` must be a boolean".into())),
        };
        let mut extra = Map::new();
        for (k, v) in m {
            if ATOMIC_KEYS.contains(&k.as_str()) {
                continue;
            }
            if FLAT_KEYS.contains(&k.as_str()) {
                return Err(ItemError::Reserved(k.clone()));
            }
            extra.insert(k.clone(), v.clone());
        }
        Ok(Self {
            id: id.to_owned(),
            t,
            x: g.x,
            y: g.y,
            w: g.w,
            h: g.h,
            r: g.r,
            p: g.p,
            z: atomic_str(m, "z")?,
            lock,
            pr: atomic_str(m, "pr")?,
            s: atomic_obj(m, "s")?,
            d: atomic_obj(m, "d")?,
            text: atomic_str(m, "tx")?,
            c,
            was: m.get("was").filter(|v| !v.is_null()).cloned(),
            by: atomic_str(m, "by")?,
            ts: atomic_millis(m, "ts")?,
            up: atomic_millis(m, "up")?,
            extra,
        })
    }

    /// The item's atomic geometry.
    #[must_use]
    pub fn geometry(&self) -> Geometry {
        Geometry {
            x: self.x,
            y: self.y,
            w: self.w,
            h: self.h,
            r: self.r,
            p: self.p.clone(),
        }
    }
}

// ---------------------------------------------------------------- the board

/// A portable board: `{format: "harness-board", version: 1, items: [...]}`. It is what
/// templates ship as, what copy and paste and "Export as JSON" use, what the Miro importer
/// produces and what agent `add_items` accepts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BoardJson {
    /// Always `harness-board`.
    pub format: String,
    /// Always 1.
    pub version: u32,
    /// The items, in any order.
    #[serde(default)]
    pub items: Vec<BoardItem>,
    /// Unknown keys, kept.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn finite(label: &str, n: f64) -> Result<(), ItemError> {
    if n.is_finite() {
        Ok(())
    } else {
        Err(ItemError::Geometry(format!(
            "{label} is not a finite number"
        )))
    }
}

fn text_len(label: &str, id: &str, text: &str) -> Result<(), ItemError> {
    if text.chars().count() > MAX_TEXT_CHARS {
        return Err(ItemError::Limit(format!(
            "{label} of item `{id}` is longer than {MAX_TEXT_CHARS} characters"
        )));
    }
    Ok(())
}

fn check_endpoint(
    which: &str,
    e: &Endpoint,
    item: &str,
    ids: &BTreeSet<&str>,
) -> Result<(), ItemError> {
    let bad = |what: &str| ItemError::Endpoint(format!("end {which} of `{item}` {what}"));
    match (&e.i, e.x, e.y) {
        (Some(target), None, None) => {
            if !ids.contains(target.as_str()) {
                return Err(bad("is attached to an item that is not on the board"));
            }
            if let Some(side) = &e.s
                && !["auto", "t", "r", "b", "l"].contains(&side.as_str())
            {
                return Err(bad("has an unknown side"));
            }
            if let Some(o) = e.o
                && !(0.0..=1.0).contains(&o)
            {
                return Err(bad("has an offset outside 0 to 1"));
            }
        }
        (None, Some(x), Some(y)) => {
            if !x.is_finite() || !y.is_finite() {
                return Err(bad("is not a finite point"));
            }
        }
        _ => return Err(bad("must be attached (`i`) or free (`x` and `y`)")),
    }
    if let Some([x, y]) = e.pt
        && !(x.is_finite() && y.is_finite())
    {
        return Err(bad("has a point hint that is not finite"));
    }
    Ok(())
}

impl BoardJson {
    /// A board with these items.
    #[must_use]
    pub fn new(items: Vec<BoardItem>) -> Self {
        Self {
            format: FORMAT.to_owned(),
            version: VERSION,
            items,
            extra: Map::new(),
        }
    }

    /// The board as JSON in the engine's portable format: every item carries `s`, `d` and
    /// `text` even when they are empty (the plain serialization omits empty ones, and the web
    /// paste validator requires all three).
    #[must_use]
    pub fn to_portable_value(&self) -> Value {
        let mut value = serde_json::to_value(self).unwrap_or(Value::Null);
        if let Some(items) = value.get_mut("items").and_then(Value::as_array_mut) {
            for item in items.iter_mut().filter_map(Value::as_object_mut) {
                item.entry("s").or_insert_with(|| Value::Object(Map::new()));
                item.entry("d").or_insert_with(|| Value::Object(Map::new()));
                item.entry("text")
                    .or_insert_with(|| Value::String(String::new()));
            }
        }
        value
    }

    /// Checks the whole board: format and version, the limits, every id, unique ids, known
    /// types, finite geometry, parents (an existing frame; frames never nest), connector ends
    /// and the text limit.
    ///
    /// # Errors
    /// The first problem found, as an [`ItemError`].
    pub fn validate(&self) -> Result<(), ItemError> {
        if self.format != FORMAT && self.format != FORMAT_NEW {
            return Err(ItemError::Format(self.format.clone()));
        }
        if self.version != VERSION {
            return Err(ItemError::Version(self.version));
        }
        if self.items.len() > MAX_ITEMS {
            return Err(ItemError::Limit(format!(
                "a board holds at most {MAX_ITEMS} items"
            )));
        }
        if self.items.iter().filter(|i| i.t == "frame").count() > MAX_FRAMES {
            return Err(ItemError::Limit(format!(
                "a board holds at most {MAX_FRAMES} frames"
            )));
        }
        let mut ids: BTreeSet<&str> = BTreeSet::new();
        let mut frames: BTreeSet<&str> = BTreeSet::new();
        for item in &self.items {
            if !is_item_id(&item.id) {
                return Err(ItemError::Id(item.id.clone()));
            }
            if !ids.insert(item.id.as_str()) {
                return Err(ItemError::DuplicateId(item.id.clone()));
            }
            if item.t == "frame" {
                frames.insert(item.id.as_str());
            }
        }
        for item in &self.items {
            if !ITEM_TYPES.contains(&item.t.as_str()) {
                return Err(ItemError::Type(item.t.clone()));
            }
            for (label, n) in [
                ("x", item.x),
                ("y", item.y),
                ("w", item.w),
                ("h", item.h),
                ("r", item.r),
            ] {
                finite(label, n)?;
            }
            if let Some(key) = item
                .extra
                .keys()
                .find(|k| ATOMIC_KEYS.contains(&k.as_str()))
            {
                return Err(ItemError::Reserved(key.clone()));
            }
            if let Some(parent) = &item.p {
                if item.t == "frame" {
                    return Err(ItemError::Parent(format!(
                        "frame `{}` cannot sit inside a frame",
                        item.id
                    )));
                }
                if !frames.contains(parent.as_str()) {
                    return Err(ItemError::Parent(format!(
                        "`{}` names `{parent}`, which is not a frame on the board",
                        item.id
                    )));
                }
            }
            if let Some(text) = &item.text {
                text_len("text", &item.id, text)?;
            }
            if let Some(lb) = item.c.as_ref().and_then(|c| c.lb.as_deref()) {
                text_len("label", &item.id, lb)?;
            }
            if item.t == "connector" {
                let c = item.c.as_ref().ok_or_else(|| {
                    ItemError::Endpoint(format!("connector `{}` has no ends", item.id))
                })?;
                check_endpoint("a", &c.a, &item.id, &ids)?;
                check_endpoint("b", &c.b, &item.id, &ids)?;
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- reuse

/// How items are reused (ADR-0101 "What survives a round trip").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reuse {
    /// Board copy and export: ids, ranks and authorship are kept.
    Copy,
    /// Template use: new ids (references rewritten), ranks kept, authorship stamped.
    Template,
    /// Paste into an existing board: new ids, `z` and `pr` re-ranked to follow the target,
    /// authorship stamped.
    Paste,
}

/// The actor and time written into `by`, `ts` and `up` of reused items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stamp {
    /// Actor id (`user:<uuid>` or `agent:<thread ref>`).
    pub by: String,
    /// Time in milliseconds.
    pub ts: i64,
}

/// What [`reuse_items`] needs from the target board.
#[wrapt_core::contract(in_process = "the caller hands its own functions over")]
pub trait ReuseHooks {
    /// A fresh item id that is not yet on the target board.
    fn new_id(&mut self) -> String;
    /// The paint rank for an item whose source rank was `old`; called in ascending source order,
    /// each result must sort after the previous one and after the target's last rank.
    fn rank_z(&mut self, old: &str) -> String;
    /// The presentation rank for a frame whose source rank was `old`, in ascending source order
    /// (the re-rank hook: it follows the target board's last presented frame).
    fn rank_pr(&mut self, old: &str) -> String;
}

fn rerank(
    items: &mut [BoardItem],
    key: fn(&mut BoardItem) -> &mut Option<String>,
    mut next: impl FnMut(&str) -> String,
) {
    let mut order: Vec<(String, usize)> = items
        .iter_mut()
        .enumerate()
        .filter_map(|(n, item)| key(item).clone().map(|old| (old, n)))
        .collect();
    order.sort();
    for (old, n) in order {
        *key(&mut items[n]) = Some(next(&old));
    }
}

/// Prepares `items` for another board by `mode`: new ids with every reference rewritten (the
/// parent `p`, connector ends and their `was`), authorship stamped, ranks re-ranked for a paste.
/// A connector end that names an item not in `items` becomes a free end at its captured point.
///
/// # Errors
/// [`ItemError::Parent`] for a parent outside `items`, [`ItemError::Endpoint`] for an end that
/// names a missing item and has no captured point, [`ItemError::Id`] when the hook keeps handing
/// out ids that are already taken.
pub fn reuse_items(
    items: &[BoardItem],
    mode: Reuse,
    hooks: &mut dyn ReuseHooks,
    stamp: &Stamp,
) -> Result<Vec<BoardItem>, ItemError> {
    if mode == Reuse::Copy {
        return Ok(items.to_vec());
    }
    let old: BTreeSet<&str> = items.iter().map(|i| i.id.as_str()).collect();
    let mut map: BTreeMap<&str, String> = BTreeMap::new();
    let mut taken: BTreeSet<String> = BTreeSet::new();
    for item in items {
        let mut fresh = hooks.new_id();
        let mut tries = 0;
        while old.contains(fresh.as_str()) || taken.contains(&fresh) || !is_item_id(&fresh) {
            tries += 1;
            if tries > 8 {
                return Err(ItemError::Id(fresh));
            }
            fresh = hooks.new_id();
        }
        taken.insert(fresh.clone());
        map.insert(item.id.as_str(), fresh);
    }
    let mut out: Vec<BoardItem> = Vec::with_capacity(items.len());
    for item in items {
        let mut item = item.clone();
        item.id = map[item.id.as_str()].clone();
        if let Some(parent) = item.p.take() {
            let mapped = map.get(parent.as_str()).ok_or_else(|| {
                ItemError::Parent(format!(
                    "`{}` names `{parent}`, which is not among the items",
                    item.id
                ))
            })?;
            item.p = Some(mapped.clone());
        }
        if let Some(c) = item.c.as_mut() {
            for (which, end) in [("a", &mut c.a), ("b", &mut c.b)] {
                rewrite_end(which, end, &item.id, &map)?;
            }
        }
        item.by = Some(stamp.by.clone());
        item.ts = Some(stamp.ts);
        item.up = Some(stamp.ts);
        out.push(item);
    }
    if mode == Reuse::Paste {
        rerank(&mut out, |i| &mut i.z, |old| hooks.rank_z(old));
        rerank(&mut out, |i| &mut i.pr, |old| hooks.rank_pr(old));
    }
    Ok(out)
}

fn rewrite_end(
    which: &str,
    end: &mut Endpoint,
    item: &str,
    map: &BTreeMap<&str, String>,
) -> Result<(), ItemError> {
    if let Some(target) = end.i.take() {
        if let Some(mapped) = map.get(target.as_str()) {
            end.i = Some(mapped.clone());
        } else if let Some([x, y]) = end.pt.take() {
            end.s = None;
            end.o = None;
            end.x = Some(x);
            end.y = Some(y);
        } else {
            return Err(ItemError::Endpoint(format!(
                "end {which} of `{item}` names `{target}`, which is not among the items, and has no captured point"
            )));
        }
    }
    if let Some(Value::Object(was)) = end.was.as_mut()
        && let Some(target) = was.get("i").and_then(Value::as_str).map(str::to_owned)
    {
        match map.get(target.as_str()) {
            Some(mapped) => {
                was.insert("i".into(), Value::String(mapped.clone()));
            }
            None => end.was = None,
        }
    }
    Ok(())
}
