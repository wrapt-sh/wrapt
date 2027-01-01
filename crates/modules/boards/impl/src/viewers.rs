//! Viewer count history (plan BD7c1 task A2, PRD-11 section 4): the most people and editors a
//! board had open, in five-minute buckets.
//!
//! The numbers come from the collaboration runtime's authoritative sessions through
//! [`CollabHooks::sessions_changed`](wrapt_collab::CollabHooks::sessions_changed), never from
//! awareness frames (ADR-0101: those are not persisted). The hook fires on every join and leave
//! and once a minute while sessions stay open, and each call is a `GREATEST` upsert, so a
//! session that spans several buckets with no membership change still fills them. Rows older
//! than 90 days are pruned on write. Aggregates only: no user id, name or per-person time.

use std::sync::Arc;

use tokio_util::task::TaskTracker;
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_boards_api::{
    BUCKET_SECONDS, BoardsError, MAX_HISTORY_POINTS, ViewerHistory, ViewerPoint, ViewerRange,
};
use wrapt_collab::SessionCounts;
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_db::{Db, Tx};

use crate::SCHEMA;
use crate::repo::parse_key;
use crate::roles::Need;
use crate::service::{Failure, Service};

/// How long samples are kept (ADR-0019: aggregates without identifiers are kept indefinitely;
/// this table is pruned anyway so it stays small).
const KEEP_DAYS: i32 = 90;

/// Where the 5-minute and aggregated buckets are anchored: a UTC instant that is a whole number
/// of buckets before any bucket.
const ORIGIN: &str = "TIMESTAMPTZ '2001-01-01 00:00:00+00'";

/// Writes the samples. Cheap to clone; the hook spawns one write per call.
#[derive(Clone)]
pub struct ViewerSampler {
    db: Db,
    clock: Arc<dyn Clock>,
    /// The writes under way.
    writing: TaskTracker,
}

impl std::fmt::Debug for ViewerSampler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ViewerSampler").finish_non_exhaustive()
    }
}

impl ViewerSampler {
    /// A sampler over `db`, reading the time from `clock`.
    #[must_use]
    pub fn new(db: Db, clock: Arc<dyn Clock>) -> Self {
        Self {
            db,
            clock,
            writing: TaskTracker::new(),
        }
    }

    /// Records `counts` for `board` in the current bucket: peaks only go up within a bucket.
    /// Nobody present writes nothing. A failure is logged and dropped (a lost sample is a gap in
    /// a chart, never a reason to disturb editing).
    pub async fn record(&self, board: Uuid, counts: SessionCounts) {
        if counts.viewers == 0 {
            return;
        }
        if let Err(error) = self.write(board, counts).await {
            tracing::debug!(%error, "a viewer sample was not written");
        }
    }

    /// As [`record`](Self::record), on a task of its own: the collaboration hook is synchronous.
    pub fn record_in_background(&self, board: Uuid, counts: SessionCounts) {
        if counts.viewers == 0 {
            return;
        }
        let sampler = self.clone();
        self.writing
            .spawn(async move { sampler.record(board, counts).await });
    }

    /// Waits for the writes that [`record_in_background`](Self::record_in_background) began.
    pub async fn finish(&self) {
        self.writing.close();
        self.writing.wait().await;
        self.writing.reopen();
    }

    async fn write(&self, board: Uuid, counts: SessionCounts) -> Result<(), String> {
        let cx = Ctx::system("boards.viewers", Arc::clone(&self.clock));
        let mut tx = Tx::begin(&self.db, SCHEMA, &cx)
            .await
            .map_err(|e| e.to_string())?;
        // The plugin purge's fence: a viewer sample is not written while it is set.
        if crate::fence::is_set(&mut tx)
            .await
            .map_err(|e| e.to_string())?
        {
            let _ = tx.rollback().await;
            return Ok(());
        }
        let now = self.clock.now();
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO boards.viewer_sample (board_id, bucket_start, peak_viewers, peak_editors)
             VALUES ($1, date_bin(make_interval(secs => $2), $3::timestamptz, {ORIGIN}), $4, $5)
             ON CONFLICT (board_id, bucket_start) DO UPDATE
                SET peak_viewers = GREATEST(boards.viewer_sample.peak_viewers, EXCLUDED.peak_viewers),
                    peak_editors = GREATEST(boards.viewer_sample.peak_editors, EXCLUDED.peak_editors)"
        )))
        .bind(board)
        .bind(BUCKET_SECONDS as f64)
        .bind(now)
        .bind(i32::try_from(counts.viewers).unwrap_or(i32::MAX))
        .bind(i32::try_from(counts.editors).unwrap_or(i32::MAX))
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        sqlx::query(
            "DELETE FROM boards.viewer_sample
             WHERE board_id = $1 AND bucket_start < $2::timestamptz - make_interval(days => $3)",
        )
        .bind(board)
        .bind(now)
        .bind(KEEP_DAYS)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        tx.commit().await.map_err(|e| e.to_string())
    }
}

impl Service {
    /// The viewer history of a board (the read role, as the board itself).
    #[tracing::instrument(skip_all, fields(board = %key))]
    pub(crate) async fn viewers_history(
        &self,
        cx: &Ctx,
        key: &str,
        range: ViewerRange,
    ) -> Result<ViewerHistory, Failure> {
        self.enabled(cx)?;
        let which = parse_key(key).ok_or(BoardsError::NotFound)?;
        let mut tx = self.begin(cx).await?;
        let loaded = self
            .authorize(&mut tx, cx, which, Action::Read, Need::Read, false)
            .await?;
        if loaded.row.deleted_at.is_some() {
            return Err(BoardsError::NotFound.into());
        }
        let step = range.step_seconds();
        // The window is the last 96 aligned points, the current one included.
        let rows: Vec<(Timestamp, i32, i32)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT date_bin(make_interval(secs => $3), s.bucket_start, {ORIGIN}) AS at,
                    max(s.peak_viewers), max(s.peak_editors)
               FROM boards.viewer_sample s
              WHERE s.board_id = $1
                AND s.bucket_start >= date_bin(make_interval(secs => $3), $2::timestamptz, {ORIGIN})
                                      - make_interval(secs => $3 * $4)
              GROUP BY 1 ORDER BY 1"
        )))
        .bind(loaded.row.id)
        .bind(cx.now())
        .bind(step as f64)
        .bind(f64::from(MAX_HISTORY_POINTS - 1))
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(ViewerHistory {
            range,
            step_seconds: step,
            items: rows
                .into_iter()
                .map(|(at, peak_viewers, peak_editors)| ViewerPoint {
                    at,
                    peak_viewers,
                    peak_editors,
                })
                .collect(),
        })
    }
}
