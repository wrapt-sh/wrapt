//! The widgets request and response bodies (ADR-0004 D16).

use garde::Validate;
use serde::{Deserialize, Deserializer, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::Version;
use wrapt_core::time::{Date, Timestamp};

use super::fields::STATUSES;

/// The body of `POST /api/v1/widgets`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WidgetCreate {
    /// The title, 1 to 256 characters.
    #[garde(length(chars, min = 1, max = 256))]
    pub title: String,
    /// A free note.
    #[serde(default)]
    #[garde(length(chars, max = 10_000))]
    pub note: Option<String>,
    /// `todo` (the default), `doing` or `done`.
    #[serde(default)]
    #[garde(custom(valid_status))]
    pub status: Option<String>,
    /// A priority from 0 to 4.
    #[serde(default)]
    #[garde(range(min = 0, max = 4))]
    pub priority: Option<i64>,
    /// Up to 20 labels.
    #[serde(default)]
    #[garde(length(max = 20), inner(length(chars, min = 1, max = 64)))]
    pub labels: Vec<String>,
    /// The assigned user.
    #[serde(default)]
    #[garde(skip)]
    pub assignee: Option<Uuid>,
    /// The key of the gadget this widget belongs to (`GD-12`).
    #[serde(default)]
    #[garde(length(chars, max = 32))]
    pub gadget: Option<String>,
    /// The due date.
    #[serde(default)]
    #[garde(skip)]
    pub due_on: Option<Date>,
}

/// The body of `PATCH /api/v1/widgets/{key}` (RFC 7396 merge patch): an absent member keeps its
/// value, `null` clears a nullable member, a value sets it.
#[derive(Debug, Clone, Default, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WidgetPatch {
    /// A new title; cannot be cleared.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = String)]
    #[garde(length(chars, min = 1, max = 256))]
    pub title: Option<String>,
    /// A new note, or `null` to clear it.
    #[serde(default, deserialize_with = "wrapt_http::merge_patch::double_option")]
    #[schema(value_type = Option<String>)]
    #[garde(custom(valid_note))]
    pub note: Option<Option<String>>,
    /// A new status; cannot be cleared.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = String)]
    #[garde(custom(valid_status))]
    pub status: Option<String>,
    /// A new priority from 0 to 4, or `null` to clear it.
    #[serde(default, deserialize_with = "wrapt_http::merge_patch::double_option")]
    #[schema(value_type = Option<i64>)]
    #[garde(custom(valid_priority))]
    pub priority: Option<Option<i64>>,
    /// New labels (replacing the old ones); cannot be cleared.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Vec<String>)]
    #[garde(inner(length(max = 20), inner(length(chars, min = 1, max = 64))))]
    pub labels: Option<Vec<String>>,
    /// A new assignee, or `null` to clear it.
    #[serde(default, deserialize_with = "wrapt_http::merge_patch::double_option")]
    #[schema(value_type = Option<Uuid>)]
    #[garde(skip)]
    pub assignee: Option<Option<Uuid>>,
    /// A new gadget key, or `null` to clear it.
    #[serde(default, deserialize_with = "wrapt_http::merge_patch::double_option")]
    #[schema(value_type = Option<String>)]
    #[garde(custom(valid_gadget))]
    pub gadget: Option<Option<String>>,
    /// A new due date, or `null` to clear it.
    #[serde(default, deserialize_with = "wrapt_http::merge_patch::double_option")]
    #[schema(value_type = Option<String>, format = Date)]
    #[garde(skip)]
    pub due_on: Option<Option<Date>>,
    /// The version the caller read, as an alternative to `If-Match`.
    #[serde(default)]
    #[garde(skip)]
    pub expected_version: Option<Version>,
}

/// A widget.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct Widget {
    /// The id.
    pub id: Uuid,
    /// The human key, `WG-<n>`.
    pub key: String,
    /// The version (the `ETag`).
    pub version: Version,
    /// The title.
    pub title: String,
    /// The note.
    pub note: Option<String>,
    /// `todo`, `doing` or `done`.
    pub status: String,
    /// The priority, 0 to 4.
    pub priority: Option<i64>,
    /// The labels.
    pub labels: Vec<String>,
    /// The assigned user.
    pub assignee: Option<Uuid>,
    /// The key of the gadget the widget belongs to, when the caller may read it.
    pub gadget: Option<String>,
    /// The due date.
    pub due_on: Option<Date>,
    /// When the widget was created.
    pub created_at: Timestamp,
    /// When the widget last changed.
    pub updated_at: Timestamp,
    /// When the widget was archived.
    pub archived_at: Option<Timestamp>,
}

/// A member that may be absent but not `null`: `null` is a type error (`400`).
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

fn too_long(max: usize) -> garde::Error {
    garde::Error::new(format!("length is greater than {max}"))
}

fn valid_status(value: &Option<String>, _ctx: &()) -> garde::Result {
    match value.as_deref() {
        Some(s) if !STATUSES.contains(&s) => Err(garde::Error::new(format!(
            "must be one of: {}",
            STATUSES.join(", ")
        ))),
        _ => Ok(()),
    }
}

fn valid_note(value: &Option<Option<String>>, _ctx: &()) -> garde::Result {
    match value.as_ref().and_then(Option::as_deref) {
        Some(note) if note.chars().count() > 10_000 => Err(too_long(10_000)),
        _ => Ok(()),
    }
}

fn valid_priority(value: &Option<Option<i64>>, _ctx: &()) -> garde::Result {
    match value.and_then(|p| p) {
        Some(p) if p < 0 => Err(garde::Error::new("lower than 0")),
        Some(p) if p > 4 => Err(garde::Error::new("greater than 4")),
        _ => Ok(()),
    }
}

fn valid_gadget(value: &Option<Option<String>>, _ctx: &()) -> garde::Result {
    match value.as_ref().and_then(Option::as_deref) {
        Some(key) if key.chars().count() > 32 => Err(too_long(32)),
        _ => Ok(()),
    }
}
