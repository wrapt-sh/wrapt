//! Plain result types of the platform stores' privacy functions (ADR-0019, SV7 G4).
//!
//! Platform crates cannot depend on `wrapt-privacy-api` (ADR-0002 layering), so each one
//! exposes functions in a `privacy` module that return these types; the composition root wraps
//! them into `PrivacyHandler`s.

use serde_json::Value;
use uuid::Uuid;

/// How many rows a store holds about the subject, by relation (`text`, `actor`, `mentioned`...).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The store, `<schema>.<table>`.
    pub store: &'static str,
    /// The relation name.
    pub relation: &'static str,
    /// How many rows.
    pub count: u64,
}

impl Found {
    /// A finding; the caller drops zero counts.
    #[must_use]
    pub const fn new(store: &'static str, relation: &'static str, count: u64) -> Self {
        Self {
            store,
            relation,
            count,
        }
    }
}

/// The access rules of the entity an exported row is tied to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowAccess {
    /// True when the entity is restricted to `principals`.
    pub restricted: bool,
    /// The principals allowed when restricted.
    pub principals: Vec<Uuid>,
    /// The data class the row needs a grant for, in its stored spelling.
    pub data_class: Option<String>,
    /// Every further data class the entity carries (multi-class entities, ADR-0009), in their
    /// stored spelling. A reader needs the union of `data_class` and `data_classes`.
    pub data_classes: Vec<String>,
    /// The graph entity the row comes from, re-checked when the export is downloaded.
    pub entity_id: Option<Uuid>,
}

/// One exported row.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportedRow {
    /// The entity ACL; `None` for a personal record.
    pub access: Option<RowAccess>,
    /// The content. Never a secret.
    pub data: Value,
}

impl ExportedRow {
    /// A personal row with no entity ACL.
    #[must_use]
    pub const fn personal(data: Value) -> Self {
        Self { access: None, data }
    }
}

/// The exported rows of one store.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportedSection {
    /// The store, `<schema>.<table>`.
    pub store: &'static str,
    /// The rows.
    pub rows: Vec<ExportedRow>,
}

/// What was done to a store's rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoneKind {
    /// Rows deleted.
    Deleted,
    /// Identifiers replaced by pseudonyms or nulled.
    Pseudonymized,
    /// Text redacted in place.
    Redacted,
}

/// One line of what an erase or trim did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Done {
    /// The store, `<schema>.<table>`.
    pub store: &'static str,
    /// What was done.
    pub kind: DoneKind,
    /// How many rows.
    pub count: u64,
}

impl Done {
    /// A line.
    #[must_use]
    pub const fn new(store: &'static str, kind: DoneKind, count: u64) -> Self {
        Self { store, kind, count }
    }
}

/// A privacy function failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PrivacyFailure {
    /// The request cannot be served as given; a retry will not help.
    #[error("invalid: {0}")]
    Invalid(String),
    /// A store is unavailable; a retry may help.
    #[error("unavailable: {0}")]
    Unavailable(String),
}

impl PrivacyFailure {
    /// An unavailable store, naming the failure and never a row value.
    #[must_use]
    pub fn unavailable(error: &dyn std::fmt::Display) -> Self {
        Self::Unavailable(error.to_string())
    }
}

/// Redacts a string: `Some(new)` when something matched.
pub type RedactText<'a> = &'a (dyn Fn(&str) -> Option<String> + Send + Sync);

/// Redacts every string of a JSON value in place; true when anything changed.
pub type RedactJson<'a> = &'a (dyn Fn(&mut Value) -> bool + Send + Sync);

/// Counts a `rows_affected` or `count(*)` value.
#[must_use]
pub fn count(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}
