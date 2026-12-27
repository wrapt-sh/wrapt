//! The replay ledger of `product.create_annotation` (DT6b review finding 4, ADR-0012 "Request
//! ledgers (R4)").
//!
//! `analytics.tool_request` has one row per `(actor, idempotency key)`, written in the transaction
//! that writes the annotation, so a retry after a lost response returns the first annotation and
//! writes no second row and no second event. The advisory lock taken before the lookup
//! serializes two first calls with one key. Refused calls write nothing and are not recorded.

use serde_json::Value;
use sha2::{Digest, Sha256};
use wrapt_analytics_api::AnalyticsError;
use wrapt_core::{Actor, Ctx};
use wrapt_db::Tx;

use crate::service::unavailable;

/// The tool name takes part in the hash and the comparison.
const TOOL: &str = "product.create_annotation";

/// What `analytics.tool_request` holds for one request.
pub(crate) enum Seen {
    /// Nothing is recorded.
    Nothing,
    /// The same request: its result.
    Same(Value),
    /// The key was used for a different request.
    Reused,
}

/// One call's identity: who, which key and the hash of tool and request.
pub(crate) struct ToolRequest {
    actor: String,
    key: String,
    hash: String,
}

impl ToolRequest {
    pub(crate) fn new(cx: &Ctx, key: &str, request: &Value) -> Self {
        // Agents share a source's replay horizon for one accountable user, across grant
        // rotations.
        let actor = match cx.actor() {
            Actor::Agent { user_id, agent } => format!("{}:{user_id}", agent.reference),
            other => other.user_id().to_string(),
        };
        let bytes = serde_json::to_vec(&(TOOL, request)).unwrap_or_default();
        Self {
            actor,
            key: key.to_owned(),
            hash: format!("{:x}", Sha256::digest(bytes)),
        }
    }

    /// Takes the request's advisory lock (held to the end of the transaction) and reads its row.
    pub(crate) async fn load(&self, tx: &mut Tx) -> Result<Seen, AnalyticsError> {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("analytics.request:{}:{}", self.actor, self.key))
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
        let row: Option<(String, String, Value)> = sqlx::query_as(
            "SELECT tool, request_hash, result FROM analytics.tool_request \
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
    ) -> Result<(), AnalyticsError> {
        sqlx::query(
            "INSERT INTO analytics.tool_request \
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
