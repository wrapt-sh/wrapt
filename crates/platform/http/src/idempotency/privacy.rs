//! Privacy functions of the `api` schema (ADR-0006 "Privacy and erasure", ADR-0019, SV7 G4):
//! stored idempotent responses that carry the subject's text are deleted (a client that retries
//! simply runs the request again).

use wrapt_core::Ctx;
use wrapt_core::privacy::{Done, DoneKind, Found, PrivacyFailure, count};
use wrapt_db::{Db, Tx};

use crate::SCHEMA;

const STORE: &str = "api.idempotency";

fn db(e: &dyn std::fmt::Display) -> PrivacyFailure {
    PrivacyFailure::unavailable(e)
}

/// Stored responses (or request paths) matching `like_patterns`.
///
/// # Errors
/// [`PrivacyFailure::Unavailable`] on a database failure.
pub async fn find(
    db_: &Db,
    cx: &Ctx,
    like_patterns: &[String],
) -> Result<Vec<Found>, PrivacyFailure> {
    let mut tx = Tx::begin(db_, SCHEMA, cx).await.map_err(|e| db(&e))?;
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM api.idempotency
         WHERE response::text ILIKE ANY($1) OR path ILIKE ANY($1)",
    )
    .bind(like_patterns)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| db(&e))?;
    tx.rollback().await.map_err(|e| db(&e))?;
    let mut out = vec![Found::new(STORE, "text", count(n))];
    out.retain(|f| f.count > 0);
    Ok(out)
}

/// Deletes the matching rows. Idempotent.
///
/// # Errors
/// [`PrivacyFailure::Unavailable`] on a database failure.
pub async fn erase(
    db_: &Db,
    cx: &Ctx,
    like_patterns: &[String],
) -> Result<Vec<Done>, PrivacyFailure> {
    if like_patterns.is_empty() {
        return Ok(Vec::new());
    }
    let mut tx = Tx::begin(db_, SCHEMA, cx).await.map_err(|e| db(&e))?;
    let n = sqlx::query(
        "DELETE FROM api.idempotency WHERE response::text ILIKE ANY($1) OR path ILIKE ANY($1)",
    )
    .bind(like_patterns)
    .execute(&mut *tx)
    .await
    .map_err(|e| db(&e))?
    .rows_affected();
    tx.commit().await.map_err(|e| db(&e))?;
    Ok(vec![Done::new(STORE, DoneKind::Deleted, n)])
}
