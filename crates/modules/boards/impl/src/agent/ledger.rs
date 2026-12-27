//! The `boards.apply_ledger` of the ApplyHandler (module author guide section 5, obligation 1):
//! one row per `(proposal_id, operation)` with the highest fenced attempt and the recorded result.
//!
//! The handler's apply and revert run these statements in the actor's write transaction, `settle`
//! in a transaction of its own; both lock the row, so they serialize even when a `COMMIT` is
//! stalled or a `BEGIN` is late.

use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

/// The ledger operation of an apply.
pub(crate) const APPLY: &str = "apply";
/// The ledger operation of a revert.
pub(crate) const REVERT: &str = "revert";

/// What the locked ledger row holds.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Row {
    /// Every attempt up to and including this one is fenced.
    pub(crate) fenced_through: i64,
    /// The recorded result, once the operation committed.
    pub(crate) result: Option<Value>,
}

/// Inserts the row if it is absent and locks it (`FOR UPDATE`).
pub(crate) async fn lock(
    conn: &mut PgConnection,
    proposal: Uuid,
    operation: &str,
    board: Option<Uuid>,
) -> Result<Row, sqlx::Error> {
    sqlx::query(
        "INSERT INTO boards.apply_ledger (proposal_id, operation, board_id) VALUES ($1, $2, $3)
         ON CONFLICT DO NOTHING",
    )
    .bind(proposal)
    .bind(operation)
    .bind(board)
    .execute(&mut *conn)
    .await?;
    if board.is_some() {
        // The row may exist from a settle that did not know the board.
        sqlx::query(
            "UPDATE boards.apply_ledger SET board_id = $3
             WHERE proposal_id = $1 AND operation = $2 AND board_id IS NULL",
        )
        .bind(proposal)
        .bind(operation)
        .bind(board)
        .execute(&mut *conn)
        .await?;
    }
    let (fenced_through, result): (i64, Option<Value>) = sqlx::query_as(
        "SELECT fenced_through, result FROM boards.apply_ledger
         WHERE proposal_id = $1 AND operation = $2 FOR UPDATE",
    )
    .bind(proposal)
    .bind(operation)
    .fetch_one(&mut *conn)
    .await?;
    Ok(Row {
        fenced_through,
        result,
    })
}

/// Records the result on the locked row, in the transaction of the change.
pub(crate) async fn record(
    conn: &mut PgConnection,
    proposal: Uuid,
    operation: &str,
    result: &Value,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE boards.apply_ledger SET result = $3 WHERE proposal_id = $1 AND operation = $2",
    )
    .bind(proposal)
    .bind(operation)
    .bind(result)
    .execute(conn)
    .await?;
    Ok(())
}

/// Raises the fence to `through` (it never drops).
pub(crate) async fn fence(
    conn: &mut PgConnection,
    proposal: Uuid,
    operation: &str,
    through: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE boards.apply_ledger SET fenced_through = GREATEST(fenced_through, $3)
         WHERE proposal_id = $1 AND operation = $2",
    )
    .bind(proposal)
    .bind(operation)
    .bind(through)
    .execute(conn)
    .await?;
    Ok(())
}
