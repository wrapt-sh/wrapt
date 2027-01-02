//! Comment counts for `boards.read_items` (`include_comments`): the shell counts them and is reached
//! through a late cell that the composition root fills; without it a read returns no counts (the
//! items themselves are unaffected).

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use wrapt_core::Ctx;
use wrapt_core::refs::Ref;
use wrapt_shell_api::CommentCounts;

use crate::service::Service;

/// The shell's count of comments, bound after the platform handles exist.
#[derive(Clone, Default)]
pub struct LateComments(Arc<OnceLock<Arc<dyn CommentCounts>>>);

impl LateComments {
    /// An unbound cell.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds the service; the first binding wins.
    pub fn set(&self, comments: Arc<dyn CommentCounts>) {
        let _ = self.0.set(comments);
    }

    pub(crate) fn get(&self) -> Option<&Arc<dyn CommentCounts>> {
        self.0.get()
    }
}

impl std::fmt::Debug for LateComments {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LateComments")
            .field("bound", &self.0.get().is_some())
            .finish()
    }
}

impl Service {
    /// How many comments the caller can read on each of `ids` (anchored `{item}` on the board
    /// `key`); only items with comments appear. A comment service that is not bound, or that
    /// fails, gives no counts.
    pub(crate) async fn comment_counts(
        &self,
        cx: &Ctx,
        key: &str,
        ids: &[String],
    ) -> BTreeMap<String, u32> {
        let (Some(comments), Ok(subject)) = (self.deps.comments.get(), key.parse::<Ref>()) else {
            return BTreeMap::new();
        };
        let counts = comments.counts(cx, &subject, ids).await;
        counts.unwrap_or_else(|error| {
            tracing::warn!(%error, "counting the comments of a board failed");
            BTreeMap::new()
        })
    }
}
