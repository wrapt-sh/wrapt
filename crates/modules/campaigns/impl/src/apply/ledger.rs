//! The proposal fence and result live in the transaction that writes the change (module author
//! guide section 5, obligation 1), in `campaigns.apply_ledger`.

use serde_json::Value;
use uuid::Uuid;
use wrapt_db::Tx;

/// Inserts the ledger row if absent, locks it and returns `(fenced_through, result)`.
pub(crate) async fn lock(
    tx: &mut Tx,
    id: Uuid,
    op: &str,
) -> Result<(i64, Option<Value>), sqlx::Error> {
    sqlx::query(
        "INSERT INTO campaigns.apply_ledger (proposal_id, operation) VALUES ($1, $2) ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(op)
    .execute(&mut **tx)
    .await?;
    sqlx::query_as(
        "SELECT fenced_through, result FROM campaigns.apply_ledger WHERE proposal_id = $1 AND operation = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(op)
    .fetch_one(&mut **tx)
    .await
}

/// Records the result with the change, in the same transaction.
pub(crate) async fn record(
    tx: &mut Tx,
    id: Uuid,
    op: &str,
    value: &Value,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE campaigns.apply_ledger SET result = $3 WHERE proposal_id = $1 AND operation = $2",
    )
    .bind(id)
    .bind(op)
    .bind(value)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Raises the fence through `through`; never lowers it.
pub(crate) async fn fence(
    tx: &mut Tx,
    id: Uuid,
    op: &str,
    through: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE campaigns.apply_ledger SET fenced_through = GREATEST(fenced_through, $3) WHERE proposal_id = $1 AND operation = $2",
    )
    .bind(id)
    .bind(op)
    .bind(through)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The recorded result of `(id, op)`, if the change was made. A plain read: replaying a result
/// must not depend on anything that can change after the change was made.
pub(crate) async fn recorded(
    tx: &mut Tx,
    id: Uuid,
    op: &str,
) -> Result<Option<Value>, sqlx::Error> {
    let found: Option<Option<Value>> = sqlx::query_scalar(
        "SELECT result FROM campaigns.apply_ledger WHERE proposal_id = $1 AND operation = $2",
    )
    .bind(id)
    .bind(op)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(found.flatten())
}
