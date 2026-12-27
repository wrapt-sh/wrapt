//! Atomic replay for MCP writes, shared by ordinary and fenced document transactions.

use serde_json::Value;
use sqlx::PgConnection;
use wrapt_core::{Actor, Ctx};
use wrapt_notes_api::NotesError;

use crate::service::{Failure, Service, unavailable};

/// Caller-scoped identity and canonical tool arguments; Postgres hashes the JSON (AG7).
#[derive(Clone)]
pub(crate) struct ToolRequest {
    actor: String,
    key: String,
    tool: &'static str,
    json: String,
}

impl Service {
    /// Checks the request identity before selecting a direct or proposal route.
    pub(crate) async fn replay_tool_request(
        &self,
        cx: &Ctx,
        request: &ToolRequest,
    ) -> Result<Option<Value>, NotesError> {
        let mut tx = self.begin(cx).await?;
        let result = request.replay(&mut tx).await.map_err(NotesError::from)?;
        tx.rollback().await.map_err(unavailable)?;
        Ok(result)
    }

    /// Keeps the first gated outcome in the same ledger as direct writes.
    pub(crate) async fn record_gated_request(
        &self,
        cx: &Ctx,
        request: &ToolRequest,
        result: &Value,
    ) -> Result<Value, NotesError> {
        // Submission and this ledger commit are separate. A crash between them is safe to
        // retry under an unchanged policy: the proposal service uses the same idempotency key.
        let mut tx = self.begin(cx).await?;
        let result = match request.replay(&mut tx).await.map_err(NotesError::from)? {
            Some(recorded) => recorded,
            None => {
                request
                    .record(&mut tx, cx, result)
                    .await
                    .map_err(NotesError::from)?;
                result.clone()
            }
        };
        tx.commit().await.map_err(unavailable)?;
        Ok(result)
    }
}

impl ToolRequest {
    pub(crate) fn new(cx: &Ctx, tool: &'static str, args: &Value) -> Result<Self, NotesError> {
        let key = args["idempotency_key"]
            .as_str()
            .filter(|key| (1..=200).contains(&key.chars().count()))
            .ok_or_else(|| {
                NotesError::Invalid(vec![wrapt_core::FieldError::new(
                    "/idempotency_key",
                    "invalid",
                    "Give 1 to 200 characters.",
                )])
            })?;
        let actor = match cx.actor() {
            Actor::Agent { user_id, agent } => format!("{}:{user_id}", agent.reference),
            _ => cx.actor().user_id().to_string(),
        };
        Ok(Self {
            actor,
            key: key.into(),
            tool,
            json: serde_json::to_string(&(tool, args)).map_err(unavailable)?,
        })
    }

    pub(crate) async fn replay(&self, conn: &mut PgConnection) -> Result<Option<Value>, Failure> {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(format!("notes.request:{}:{}", self.actor, self.key))
            .execute(&mut *conn)
            .await?;
        let row:Option<(String,bool,Value)>=sqlx::query_as("SELECT tool, request_hash = encode(sha256(convert_to($3,'UTF8')),'hex'), result FROM notes.tool_request WHERE actor_key=$1 AND idempotency_key=$2")
            .bind(&self.actor).bind(&self.key).bind(&self.json).fetch_optional(conn).await?;
        match row {
            Some((tool, true, result)) if tool == self.tool => Ok(Some(result)),
            Some(_) => Err(NotesError::IdempotencyKeyReused.into()),
            None => Ok(None),
        }
    }

    pub(crate) async fn record(
        &self,
        conn: &mut PgConnection,
        cx: &Ctx,
        result: &Value,
    ) -> Result<(), Failure> {
        sqlx::query("INSERT INTO notes.tool_request(actor_key,idempotency_key,tool,request_hash,result,created_at) VALUES($1,$2,$3,encode(sha256(convert_to($4,'UTF8')),'hex'),$5,$6)")
            .bind(&self.actor).bind(&self.key).bind(self.tool).bind(&self.json).bind(result).bind(cx.now()).execute(conn).await?;
        Ok(())
    }
}
