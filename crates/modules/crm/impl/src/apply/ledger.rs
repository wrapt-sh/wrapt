//! The proposal fence and result live in the transaction that writes the change (module author
//! guide section 5, obligation 1).

use serde_json::Value;
use uuid::Uuid;
use wrapt_db::Tx;

/// Inserts the ledger row if absent, locks it and returns `(fenced_through, result)`.
pub(super) async fn lock(
    tx: &mut Tx,
    id: Uuid,
    op: &str,
) -> Result<(i64, Option<Value>), sqlx::Error> {
    sqlx::query(
        "INSERT INTO crm.apply_ledger (proposal_id, operation) VALUES ($1, $2) ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(op)
    .execute(&mut **tx)
    .await?;
    sqlx::query_as(
        "SELECT fenced_through, result FROM crm.apply_ledger WHERE proposal_id = $1 AND operation = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(op)
    .fetch_one(&mut **tx)
    .await
}

/// Records the result with the change, in the same transaction.
pub(super) async fn record(
    tx: &mut Tx,
    id: Uuid,
    op: &str,
    value: &Value,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE crm.apply_ledger SET result = $3 WHERE proposal_id = $1 AND operation = $2",
    )
    .bind(id)
    .bind(op)
    .bind(value)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Raises the fence through `through`; never lowers it.
pub(super) async fn fence(
    tx: &mut Tx,
    id: Uuid,
    op: &str,
    through: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE crm.apply_ledger SET fenced_through = GREATEST(fenced_through, $3) WHERE proposal_id = $1 AND operation = $2",
    )
    .bind(id)
    .bind(op)
    .bind(through)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
