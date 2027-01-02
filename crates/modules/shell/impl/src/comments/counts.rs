//! How many comments there are on the parts of a subject, as the caller sees them.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use wrapt_core::Ctx;
use wrapt_core::refs::Ref;
use wrapt_shell_api::{CommentCounts, CommentService, ShellError};

/// Comments read for one answer at most, in pages of 200.
const PAGES: usize = 10;

/// Counts what `comments` lists.
#[must_use]
pub fn comment_counts(comments: Arc<dyn CommentService>) -> Arc<dyn CommentCounts> {
    Arc::new(Counts(comments))
}

struct Counts(Arc<dyn CommentService>);

#[async_trait]
impl CommentCounts for Counts {
    async fn counts(
        &self,
        cx: &Ctx,
        subject: &Ref,
        items: &[String],
    ) -> Result<BTreeMap<String, u32>, ShellError> {
        let items: BTreeSet<&str> = items.iter().map(String::as_str).collect();
        let mut found = BTreeMap::new();
        let mut cursor: Option<String> = None;
        for _ in 0..PAGES {
            let page = self.0.list(cx, subject, cursor.as_deref(), 200).await?;
            for comment in page.comments.iter().filter(|c| c.deleted_at.is_none()) {
                let anchor = comment.anchor.as_ref().and_then(|a| a.get("item"));
                if let Some(item) = anchor.and_then(|i| i.as_str())
                    && items.contains(item)
                {
                    *found.entry(item.to_owned()).or_insert(0) += 1;
                }
            }
            match page.next {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        Ok(found)
    }
}
