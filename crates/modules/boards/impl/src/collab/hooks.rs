//! The flush hook: what a committed flush of a board's document does to the board row and to the
//! projection (plan task 6).

use async_trait::async_trait;
use std::time::Duration;
use wrapt_collab::{CollabError, CollabHooks, DocId, FlushEvent, SessionCounts};

use crate::viewers::ViewerSampler;
use std::sync::Arc;
use uuid::Uuid;
use wrapt_db::Tx;

/// Where the projection job (`boards.project`, plan task 6: debounced two seconds, one run per
/// burst) is enqueued from. Called inside the flush transaction, so the job exists exactly when
/// the rows do.
#[async_trait]
pub trait ProjectionTrigger: Send + Sync {
    /// The document of `board` changed up to `doc_seq`; `human` is false for a server operation.
    ///
    /// # Errors
    /// Any error refuses the flush (it is retried).
    async fn changed(
        &self,
        tx: &mut Tx,
        board: Uuid,
        doc_seq: i64,
        human: bool,
    ) -> Result<(), CollabError>;
}

/// The trigger until the projection job exists: nothing is enqueued.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoProjection;

#[async_trait]
impl ProjectionTrigger for NoProjection {
    async fn changed(&self, _: &mut Tx, _: Uuid, _: i64, _: bool) -> Result<(), CollabError> {
        Ok(())
    }
}

/// [`CollabHooks`] of Boards.
pub struct BoardsHooks {
    projection: Arc<dyn ProjectionTrigger>,
    viewers: Option<ViewerSampler>,
    report_interval: Duration,
}

impl BoardsHooks {
    /// Hooks that enqueue through `projection`.
    #[must_use]
    pub fn new(projection: Arc<dyn ProjectionTrigger>) -> Self {
        Self {
            projection,
            viewers: None,
            report_interval: Duration::from_secs(60),
        }
    }

    /// Also record the viewer count history (plan BD7c1) through `sampler`.
    #[must_use]
    pub fn with_viewers(mut self, sampler: ViewerSampler) -> Self {
        self.viewers = Some(sampler);
        self
    }

    /// How often open sessions are sampled again (default 60 s).
    #[must_use]
    pub fn with_report_interval(mut self, interval: Duration) -> Self {
        self.report_interval = interval;
        self
    }
}

#[async_trait]
impl CollabHooks for BoardsHooks {
    async fn after_flush(&self, tx: &mut Tx, event: &FlushEvent) -> Result<(), CollabError> {
        // The plugin purge's fence (PL7): a flush is refused while it is set, so no `doc_update`
        // row is written after the purge started (the actor retries, and unloads the document
        // once the board row is gone). A flush for a privacy request is exempt: the actor
        // settles a dirty document before it runs the redaction.
        let privacy = crate::fence::privacy_active(event.doc)
            || crate::fence::privacy_queued(tx, event.doc).await?;
        if !privacy && crate::fence::is_set(tx).await? {
            return Err(CollabError::Hook(
                "the boards plugin is being purged".to_owned(),
            ));
        }
        // The document moved: the board row says how far (versions and the automatic version job
        // compare with it). `item_count` is the projection's to maintain (it reads the document).
        sqlx::query("UPDATE boards.board SET doc_seq = GREATEST(doc_seq, $2) WHERE id = $1")
            .bind(event.doc)
            .bind(event.doc_seq)
            .execute(&mut **tx)
            .await?;
        self.projection
            .changed(tx, event.doc, event.doc_seq, event.human)
            .await
    }

    fn sessions_changed(&self, doc: DocId, counts: SessionCounts) {
        if let Some(viewers) = &self.viewers {
            viewers.record_in_background(doc, counts);
        }
    }

    async fn finish(&self) {
        if let Some(viewers) = &self.viewers {
            viewers.finish().await;
        }
    }

    fn session_report_interval(&self) -> Duration {
        self.report_interval
    }
}
