//! The proposal fence and result of the event-definition handlers live in the transaction that
//! writes the change (module author guide section 5, obligation 1; the same shape as
//! `crm.apply_ledger`).

use serde_json::Value;
use uuid::Uuid;
use wrapt_db::Tx;

/// Which operation of a proposal, with the generation of this attempt.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LedgerSlot {
    /// The proposal.
    pub proposal: Uuid,
    /// `apply` or `revert`.
    pub op: &'static str,
    /// The attempt's generation, clamped to `bigint`.
    pub attempt: i64,
}

/// How a ledgered write ended.
#[derive(Debug)]
pub(crate) enum Ledgered<T> {
    /// The change was made now.
    Done(T),
    /// The operation had committed before: its recorded result, nothing written.
    Replayed(Value),
    /// An earlier settlement fenced this generation: nothing written.
    Fenced,
}

/// Inserts the ledger row if absent, locks it and returns `(fenced_through, result)`.
pub(crate) async fn lock(
    tx: &mut Tx,
    id: Uuid,
    op: &str,
) -> Result<(i64, Option<Value>), sqlx::Error> {
    sqlx::query(
        "INSERT INTO analytics.apply_ledger (proposal_id, operation) VALUES ($1, $2) \
         ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(op)
    .execute(&mut **tx)
    .await?;
    sqlx::query_as(
        "SELECT fenced_through, result FROM analytics.apply_ledger \
         WHERE proposal_id = $1 AND operation = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(op)
    .fetch_one(&mut **tx)
    .await
}

/// Locks the slot's row: a recorded result or a fenced generation ends the operation early.
pub(crate) async fn enter(
    tx: &mut Tx,
    slot: &LedgerSlot,
) -> Result<Option<Ledgered<()>>, sqlx::Error> {
    let (fence, result) = lock(tx, slot.proposal, slot.op).await?;
    Ok(if let Some(result) = result {
        Some(Ledgered::Replayed(result))
    } else if slot.attempt <= fence {
        Some(Ledgered::Fenced)
    } else {
        None
    })
}

/// Records the result with the change, in the same transaction.
pub(crate) async fn record(
    tx: &mut Tx,
    slot: &LedgerSlot,
    value: &Value,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE analytics.apply_ledger SET result = $3 WHERE proposal_id = $1 AND operation = $2",
    )
    .bind(slot.proposal)
    .bind(slot.op)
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
        "UPDATE analytics.apply_ledger SET fenced_through = GREATEST(fenced_through, $3) \
         WHERE proposal_id = $1 AND operation = $2",
    )
    .bind(id)
    .bind(op)
    .bind(through)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
