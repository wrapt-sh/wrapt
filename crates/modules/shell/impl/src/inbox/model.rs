//! Rows and small types shared by the Inbox code.

use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_shell_api::{InboxClass, ItemState, Lifecycle, PrimaryAction, Severity, ShellError};

/// A storage failure becomes an internal error; the detail goes to the log only.
pub(crate) fn internal(error: impl std::fmt::Display) -> ShellError {
    tracing::error!(error = %error, "shell storage failure");
    ShellError::Internal("storage failure".to_owned())
}

/// Every column of `shell.inbox_item` a read selects, qualified with the alias `i`.
pub(crate) const ITEM_COLUMNS: &str = "i.id, i.recipient_id, i.type_id, i.class, i.severity, \
    i.subject_ref, i.subject_id, i.source_ref, i.actor, i.title, i.body_md, i.group_key, \
    i.dedupe_key, i.primary_action, i.lifecycle, i.state, i.snoozed_until, i.seen_at, i.due_at, \
    i.resolved_reason, i.overflow, i.created_at, i.updated_at, i.version, i.prior_state, \
    i.prior_snoozed_until, i.prior_seen_at";

/// The same columns, qualified with the alias `v` (the collapsed view of a list).
pub(crate) const VIEW_COLUMNS: &str = "v.id, v.recipient_id, v.type_id, v.class, v.severity, \
    v.subject_ref, v.subject_id, v.source_ref, v.actor, v.title, v.body_md, v.group_key, \
    v.dedupe_key, v.primary_action, v.lifecycle, v.state, v.snoozed_until, v.seen_at, v.due_at, \
    v.resolved_reason, v.overflow, v.created_at, v.updated_at, v.version, v.prior_state, \
    v.prior_snoozed_until, v.prior_seen_at";

/// A `shell.inbox_item` row.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct ItemRow {
    pub id: Uuid,
    pub recipient_id: Uuid,
    pub type_id: String,
    pub class: String,
    pub severity: String,
    pub subject_ref: Option<String>,
    #[allow(dead_code)] // selected for completeness; reads filter on it in SQL
    pub subject_id: Option<Uuid>,
    pub source_ref: Option<String>,
    pub actor: serde_json::Value,
    pub title: String,
    pub body_md: String,
    pub group_key: Option<String>,
    pub dedupe_key: Option<String>,
    pub primary_action: String,
    pub lifecycle: String,
    pub state: String,
    pub snoozed_until: Option<Timestamp>,
    pub seen_at: Option<Timestamp>,
    pub due_at: Option<Timestamp>,
    pub resolved_reason: Option<String>,
    pub overflow: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub version: i64,
    pub prior_state: Option<String>,
    pub prior_snoozed_until: Option<Timestamp>,
    pub prior_seen_at: Option<Timestamp>,
}

/// A row of a list: the item with its group size and folded count.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct ListRow {
    #[sqlx(flatten)]
    pub item: ItemRow,
    pub group_count: i64,
    pub folded_count: i64,
    /// The item's project (ADR-0112), read in the same statement as the rest.
    pub project_id: Option<Uuid>,
}

impl ItemRow {
    /// The class, which the database CHECK keeps closed.
    pub(crate) fn class(&self) -> Result<InboxClass, ShellError> {
        self.class.parse().map_err(internal)
    }

    pub(crate) fn severity(&self) -> Result<Severity, ShellError> {
        self.severity.parse().map_err(internal)
    }

    pub(crate) fn lifecycle(&self) -> Result<Lifecycle, ShellError> {
        self.lifecycle.parse().map_err(internal)
    }

    pub(crate) fn state(&self) -> Result<ItemState, ShellError> {
        self.state.parse().map_err(internal)
    }

    pub(crate) fn primary_action(&self) -> Result<PrimaryAction, ShellError> {
        self.primary_action.parse().map_err(internal)
    }
}
