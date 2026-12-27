//! The replay ledger of `web.define_goal` (DT5b review M1, ADR-0012 "Request ledgers (R4)").
//!
//! `web.tool_request` has one row per `(actor, idempotency key)`. The row is written in the
//! transaction that changes the goal (or, for an applied no-op, in a transaction of its own), so
//! a retry after a lost response returns the first result instead of writing again: without it a
//! retry overwrote an edit a person made in between, because the update carries no expected
//! version. The advisory lock taken before the lookup serializes two first calls with one key.
//! Refused calls (`review_required`, `denied`, validation) write nothing and are not recorded.

use serde_json::Value;
use sha2::{Digest, Sha256};
use wrapt_core::{Actor, Ctx};
use wrapt_db::Tx;
use wrapt_web_api::WebError;

use crate::service::{invalid_at, unavailable};

/// The tool name takes part in the hash and the comparison.
const TOOL: &str = "web.define_goal";

/// What `web.tool_request` holds for one request.
pub(crate) enum Seen {
    /// Nothing is recorded.
    Nothing,
    /// The same tool with the same arguments: its result.
    Same(Value),
    /// The key was used for a different request.
    Reused,
}

/// The outcome of a ledgered goal write.
pub(crate) enum Written<T> {
    /// The write happened (and was recorded).
    Done(T),
    /// An identical request had recorded this result; nothing was written.
    Replayed(Value),
    /// The key was used for different arguments.
    Reused,
}

/// One `web.define_goal` call's identity: who, which key and the hash of tool and arguments.
#[derive(Debug, Clone)]
pub struct GoalRequest {
    actor: String,
    key: String,
    hash: String,
}

impl GoalRequest {
    /// Reads the key from the call's arguments (1 to 200 characters) and hashes them.
    ///
    /// # Errors
    /// A missing or out-of-range `idempotency_key`.
    pub fn new(cx: &Ctx, args: &Value) -> Result<Self, WebError> {
        let key = args["idempotency_key"]
            .as_str()
            .filter(|key| (1..=200).contains(&key.chars().count()))
            .ok_or_else(|| {
                invalid_at(
                    "/idempotency_key",
                    "length",
                    "idempotency_key must contain 1 to 200 characters",
                )
            })?;
        let bytes = serde_json::to_vec(&(TOOL, args)).map_err(unavailable)?;
        // Agents share a source's replay horizon for one accountable user, across grant
        // rotations.
        let actor = match cx.actor() {
            Actor::Agent { user_id, agent } => format!("{}:{user_id}", agent.reference),
            other => other.user_id().to_string(),
        };
        Ok(Self {
            actor,
            key: key.to_owned(),
            hash: format!("{:x}", Sha256::digest(bytes)),
        })
    }

    /// Takes the request's advisory lock (held to the end of the transaction) and reads its row.
    pub(crate) async fn load(&self, tx: &mut Tx) -> Result<Seen, WebError> {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("web.request:{}:{}", self.actor, self.key))
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
        let row: Option<(String, String, Value)> = sqlx::query_as(
            "SELECT tool, request_hash, result FROM web.tool_request \
             WHERE actor_key = $1 AND idempotency_key = $2",
        )
        .bind(&self.actor)
        .bind(&self.key)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?;
        Ok(match row {
            Some((tool, hash, value)) if tool == TOOL && hash == self.hash => Seen::Same(value),
            Some(_) => Seen::Reused,
            None => Seen::Nothing,
        })
    }

    /// Records the result in the transaction that made the change.
    pub(crate) async fn record(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        value: &Value,
    ) -> Result<(), WebError> {
        sqlx::query(
            "INSERT INTO web.tool_request \
             (actor_key, idempotency_key, tool, request_hash, result, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(&self.actor)
        .bind(&self.key)
        .bind(TOOL)
        .bind(&self.hash)
        .bind(value)
        .bind(cx.now())
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        Ok(())
    }
}
