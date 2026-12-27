//! Shared atomic replay ledger for shell write tools (MCP2 R4, D8).

use serde_json::Value;
use sha2::{Digest, Sha256};
use wrapt_core::{Actor, Ctx};
use wrapt_db::Tx;
use wrapt_shell_api::ShellError;

use crate::inbox::internal;

/// Agents share a source's replay horizon for one accountable user, across grant rotations.
pub(crate) fn actor_key(cx: &Ctx) -> String {
    match cx.actor() {
        Actor::Agent { user_id, agent } => format!("{}:{user_id}", agent.reference),
        _ => cx.actor().user_id().to_string(),
    }
}

pub(crate) fn request_hash(tool: &str, args: &Value) -> Result<String, ShellError> {
    let bytes = serde_json::to_vec(&(tool, args)).map_err(internal)?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

/// The tool name participates in the hash and the comparison; keys are shared by shell tools.
pub(crate) struct ToolRequest {
    actor: String,
    key: String,
    tool: &'static str,
    hash: String,
}

impl ToolRequest {
    pub(crate) fn new(cx: &Ctx, tool: &'static str, args: &Value) -> Result<Self, ShellError> {
        let key = args["idempotency_key"]
            .as_str()
            .filter(|key| (1..=200).contains(&key.chars().count()))
            .ok_or_else(|| {
                ShellError::Invalid("idempotency_key must contain 1 to 200 characters".into())
            })?;
        Ok(Self {
            actor: actor_key(cx),
            key: key.into(),
            tool,
            hash: request_hash(tool, args)?,
        })
    }

    /// Serializes concurrent first calls before looking up the stored result.
    pub(crate) async fn replay(&self, tx: &mut Tx) -> Result<Option<Value>, ShellError> {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("shell.request:{}:{}", self.actor, self.key))
            .execute(&mut **tx)
            .await
            .map_err(internal)?;
        let row: Option<(String, String, Value)> = sqlx::query_as("SELECT tool,request_hash,result FROM shell.tool_request WHERE actor_key=$1 AND idempotency_key=$2")
            .bind(&self.actor).bind(&self.key).fetch_optional(&mut **tx).await.map_err(internal)?;
        match row {
            Some((tool, hash, value)) if tool == self.tool && hash == self.hash => Ok(Some(value)),
            Some(_) => Err(ShellError::IdempotencyKeyReused),
            None => Ok(None),
        }
    }

    /// Runs in the transaction that made the change, including applied no-ops.
    pub(crate) async fn record(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        value: &Value,
    ) -> Result<(), ShellError> {
        sqlx::query("INSERT INTO shell.tool_request (actor_key,idempotency_key,tool,request_hash,result,created_at) VALUES ($1,$2,$3,$4,$5,$6)")
            .bind(&self.actor).bind(&self.key).bind(self.tool).bind(&self.hash).bind(value).bind(cx.now())
            .execute(&mut **tx).await.map_err(internal)?;
        Ok(())
    }
}
