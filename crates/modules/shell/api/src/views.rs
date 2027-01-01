//! Read-only saved queries for tools owned by other modules.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use wrapt_core::{Ctx, query::QueryRequest};

use crate::ShellError;

/// A readable saved view, preserving ADR-0004's query and the collection's layout options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedView {
    /// Stored filter, free text, sort and grouping. Callers choose their own page size/cursor.
    pub query: QueryRequest,
    /// Stored layout, including Tasks' `base_view`, `completed_window` and `include_suggested`.
    pub layout: Value,
}

/// Looks up a caller's saved queries without exposing the shell's tables (ADR-0002).
#[wrapt_core::contract(remote = "saved-views")]
#[async_trait]
pub trait SavedViewReader: Send + Sync {
    /// Returns an owned or shared view in `collection`, selected by UUID or exact name.
    /// Agents read on behalf of their person; guests never receive saved views. When names
    /// collide, an owned view wins, then shared views follow their rank and creation order.
    ///
    /// # Errors
    /// A dependency failure; missing, private and wrong-collection views all return `None`.
    async fn read(
        &self,
        cx: &Ctx,
        collection: &str,
        selector: &str,
    ) -> Result<Option<SavedView>, ShellError>;
}
