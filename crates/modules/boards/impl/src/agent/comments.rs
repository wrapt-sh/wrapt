//! Comment counts for `boards.read_items` (`include_comments`): the shell's comment service is
//! reached through a late cell the composition root fills; without it a read returns no counts
//! (the items themselves are unaffected).

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use wrapt_core::Ctx;
use wrapt_core::refs::Ref;
use wrapt_shell_api::CommentService;

use crate::service::Service;

/// The shell's comment service, bound after the platform handles exist.
#[derive(Clone, Default)]
pub struct LateComments(Arc<OnceLock<Arc<dyn CommentService>>>);

impl LateComments {
    /// An unbound cell.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds the service; the first binding wins.
    pub fn set(&self, comments: Arc<dyn CommentService>) {
        let _ = self.0.set(comments);
    }

    pub(crate) fn get(&self) -> Option<&Arc<dyn CommentService>> {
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

/// Pages read per request at most (200 comments each).
const MAX_PAGES: usize = 10;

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
        let mut out = BTreeMap::new();
        let (Some(comments), Ok(subject)) = (self.deps.comments.get(), key.parse::<Ref>()) else {
            return out;
        };
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let page = match comments.list(cx, &subject, cursor.as_deref(), 200).await {
                Ok(page) => page,
                Err(error) => {
                    tracing::warn!(%error, "reading board comments failed");
                    return out;
                }
            };
            for comment in page.comments.iter().filter(|c| c.deleted_at.is_none()) {
                if let Some(id) = comment
                    .anchor
                    .as_ref()
                    .and_then(|a| a.get("item"))
                    .and_then(|i| i.as_str())
                    && ids.iter().any(|i| i == id)
                {
                    *out.entry(id.to_owned()).or_insert(0) += 1;
                }
            }
            match page.next {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        out
    }
}
