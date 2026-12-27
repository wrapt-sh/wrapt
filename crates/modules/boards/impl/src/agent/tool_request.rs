//! Atomic replay for MCP writes (copied from Notes' `tool_request.rs`, over
//! `boards.tool_request`): the caller's `idempotency_key` and the canonical arguments are hashed
//! by Postgres; the first result is recorded in the same transaction as the board write and
//! returned unchanged to every later call with the same key and arguments. The same key with
//! other arguments is [`BoardsError::IdempotencyKeyReused`].
//!
//! Gated requests (a proposal, a record-only call) are recorded in the same table by
//! [`record_gated`], which is also where the per-source rate limit counts them
//! ([`super::rate`]).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgConnection;
use wrapt_boards_api::BoardsError;
use wrapt_core::actor::Actor;
use wrapt_core::time::Timestamp;

/// The caller-scoped identity of one write request and its canonical arguments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolRequest {
    actor: String,
    key: String,
    tool: String,
    json: String,
    /// The board the request is about (its legal hold protects the replay row).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    board: Option<uuid::Uuid>,
}

fn unavailable(error: &sqlx::Error) -> BoardsError {
    tracing::warn!(%error, "the boards tool request ledger failed");
    BoardsError::Unavailable
}

/// The `actor_key` of a caller: `<agent reference>:<user id>` for an agent, the user id for a
/// person. The agent reference comes first so that [`super::rate`] can find a source's rows.
#[must_use]
pub(crate) fn actor_key(actor: &Actor) -> String {
    match actor {
        Actor::Agent { user_id, agent } => format!("{}:{user_id}", agent.reference),
        other => other.user_id().to_string(),
    }
}

impl ToolRequest {
    /// The request of `tool` with `args` (the JSON the tool received; it carries
    /// `idempotency_key`).
    ///
    /// # Errors
    /// [`BoardsError::Invalid`] when the key is missing or not 1 to 200 characters.
    pub fn new(actor: &Actor, tool: &str, args: &Value) -> Result<Self, BoardsError> {
        let key = args["idempotency_key"]
            .as_str()
            .filter(|key| (1..=200).contains(&key.chars().count()))
            .ok_or_else(|| {
                BoardsError::Invalid(vec![wrapt_core::FieldError::new(
                    "/idempotency_key",
                    "invalid",
                    "Give 1 to 200 characters.",
                )])
            })?;
        Ok(Self {
            actor: actor_key(actor),
            key: key.to_owned(),
            tool: tool.to_owned(),
            json: serde_json::to_string(&(tool, args)).map_err(|e| {
                tracing::warn!(%e, "tool arguments cannot be serialized");
                BoardsError::Unavailable
            })?,
            board: None,
        })
    }

    /// The same request, recorded against `board` (so that the board's legal hold covers it).
    #[must_use]
    pub fn for_board(mut self, board: uuid::Uuid) -> Self {
        self.board = Some(board);
        self
    }

    /// The pair that identifies the request in memory (the doubles keep results by it).
    pub(crate) fn memory_key(&self) -> (String, String) {
        (self.actor.clone(), self.key.clone())
    }

    /// The idempotency key.
    #[must_use]
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The recorded result of this request, if any. Takes a transaction-scoped advisory lock on
    /// the key, so two simultaneous first calls serialize and the second sees the first's row.
    ///
    /// # Errors
    /// [`BoardsError::IdempotencyKeyReused`] for the same key with other arguments or another
    /// tool.
    pub async fn replay(&self, conn: &mut PgConnection) -> Result<Option<Value>, BoardsError> {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("boards.request:{}:{}", self.actor, self.key))
            .execute(&mut *conn)
            .await
            .map_err(|e| unavailable(&e))?;
        let row: Option<(String, bool, Value)> = sqlx::query_as(
            "SELECT tool, request_hash = encode(sha256(convert_to($3, 'UTF8')), 'hex'), result
             FROM boards.tool_request WHERE actor_key = $1 AND idempotency_key = $2",
        )
        .bind(&self.actor)
        .bind(&self.key)
        .bind(&self.json)
        .fetch_optional(conn)
        .await
        .map_err(|e| unavailable(&e))?;
        match row {
            Some((tool, true, result)) if tool == self.tool => Ok(Some(result)),
            Some(_) => Err(BoardsError::IdempotencyKeyReused),
            None => Ok(None),
        }
    }

    /// Records `result` as the outcome of this request, in the transaction of the change.
    ///
    /// # Errors
    /// [`BoardsError::Unavailable`] when the statement fails.
    pub async fn record(
        &self,
        conn: &mut PgConnection,
        at: Timestamp,
        result: &Value,
    ) -> Result<(), BoardsError> {
        sqlx::query(
            "INSERT INTO boards.tool_request
                 (actor_key, idempotency_key, tool, request_hash, result, created_at, board_id)
             VALUES ($1, $2, $3, encode(sha256(convert_to($4, 'UTF8')), 'hex'), $5, $6, $7)",
        )
        .bind(&self.actor)
        .bind(&self.key)
        .bind(&self.tool)
        .bind(&self.json)
        .bind(result)
        .bind(at)
        .bind(self.board)
        .execute(conn)
        .await
        .map_err(|e| unavailable(&e))?;
        Ok(())
    }
}

impl ToolRequest {
    /// Replaces the recorded result of this request (a creation records its board first and its
    /// items last).
    ///
    /// # Errors
    /// [`BoardsError::Unavailable`] when the statement fails.
    pub async fn finish(&self, conn: &mut PgConnection, result: &Value) -> Result<(), BoardsError> {
        sqlx::query(
            "UPDATE boards.tool_request SET result = $3, board_id = COALESCE($4, board_id)
             WHERE actor_key = $1 AND idempotency_key = $2",
        )
        .bind(&self.actor)
        .bind(&self.key)
        .bind(result)
        .bind(self.board)
        .execute(conn)
        .await
        .map_err(|e| unavailable(&e))?;
        Ok(())
    }
}

/// Keeps the first gated outcome of `request` (a proposal, a record-only call) in the same
/// ledger as direct writes: replays return the recorded result without counting against the
/// rate limit; a first call is admitted by the per-source limit ([`super::rate::admit`]) and
/// recorded, all in the caller's transaction.
///
/// # Errors
/// [`BoardsError::IdempotencyKeyReused`], [`BoardsError::RateLimited`],
/// [`BoardsError::Unavailable`].
pub async fn record_gated(
    conn: &mut PgConnection,
    request: &ToolRequest,
    source: &str,
    at: Timestamp,
    result: &Value,
) -> Result<Value, BoardsError> {
    if let Some(recorded) = request.replay(&mut *conn).await? {
        return Ok(recorded);
    }
    super::rate::admit(&mut *conn, source, at).await?;
    request.record(conn, at, result).await?;
    Ok(result.clone())
}

/// Deletes the requests recorded before `before` (bounded by `limit`); returns how many.
///
/// # Errors
/// [`BoardsError::Unavailable`] when the statement fails.
pub async fn purge_before(
    conn: &mut PgConnection,
    before: Timestamp,
    limit: i64,
) -> Result<u64, BoardsError> {
    let done = sqlx::query(
        "DELETE FROM boards.tool_request WHERE (actor_key, idempotency_key) IN (
             SELECT actor_key, idempotency_key FROM boards.tool_request
             WHERE created_at < $1 ORDER BY created_at LIMIT $2 FOR UPDATE SKIP LOCKED)",
    )
    .bind(before)
    .bind(limit)
    .execute(conn)
    .await
    .map_err(|e| unavailable(&e))?;
    Ok(done.rows_affected())
}
