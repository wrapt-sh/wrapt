//! Exactly-once effects for at-least-once delivery (ADR-0006, plan D5).

use sqlx::AssertSqlSafe;
use wrapt_db::Tx;

use crate::envelope::EventId;
use crate::error::EventsError;

/// Records that `consumer` handled `event_id` in the caller's schema (`<schema>.processed_event`)
/// and tells whether this was the first time. A handler calls it in the transaction that makes
/// its effects, so the record and the effects commit or roll back together; on `false` the
/// handler skips the effects.
///
/// # Errors
/// A database error, for example when the schema has no `processed_event` table.
pub async fn dedupe(tx: &mut Tx, consumer: &str, event_id: EventId) -> Result<bool, EventsError> {
    // The schema name is validated by `Schema` ([a-z][a-z0-9_]*), so it is safe to interpolate.
    let sql = format!(
        "INSERT INTO {}.processed_event (consumer, event_id) VALUES ($1, $2) \
         ON CONFLICT DO NOTHING",
        tx.schema().name()
    );
    let done = sqlx::query(AssertSqlSafe(sql))
        .bind(consumer)
        .bind(event_id.as_uuid())
        .execute(&mut **tx)
        .await?;
    Ok(done.rows_affected() == 1)
}
