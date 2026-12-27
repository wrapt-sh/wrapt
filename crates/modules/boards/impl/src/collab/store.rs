//! What the canonical tables do not hold (BD1a `DocMeta`): whether a board's document is live and
//! how far compaction may fold it.

use async_trait::async_trait;
use sqlx::PgConnection;
use wrapt_collab::{CollabError, DocId, DocMeta, Watermark};
use wrapt_db::Tx;

/// The facts of `boards.board` the collaboration store needs.
#[derive(Debug, Clone, Copy, Default)]
pub struct BoardMeta;

#[async_trait]
impl DocMeta for BoardMeta {
    /// A board is live until it is in the trash (an archived board stays open to readers).
    async fn doc_live(&self, conn: &mut PgConnection, doc: DocId) -> Result<bool, CollabError> {
        let live: Option<i32> =
            sqlx::query_scalar("SELECT 1 FROM boards.board WHERE id = $1 AND deleted_at IS NULL")
                .bind(doc)
                .fetch_optional(&mut *conn)
                .await?;
        Ok(live.is_some())
    }

    /// Compaction folds only what the projection has consumed (`boards.project` records the
    /// sequence it covered in `projected_seq`); a board never projected folds nothing.
    async fn compaction_watermark(
        &self,
        tx: &mut Tx,
        doc: DocId,
    ) -> Result<Watermark, CollabError> {
        let seq: Option<i64> =
            sqlx::query_scalar("SELECT projected_seq FROM boards.board WHERE id = $1")
                .bind(doc)
                .fetch_optional(&mut **tx)
                .await?;
        Ok(match seq {
            Some(seq) if seq > 0 => Watermark::Upto(seq),
            _ => Watermark::Nothing,
        })
    }
}
