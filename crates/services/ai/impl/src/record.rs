//! Content-free, role-scoped persistence of individual Messages requests (D10).

use crate::{
    SCHEMA,
    gate::{count, lane_name, until},
    provider::{MessageResponse, MessagesRequest, ResponseMetadata},
};
use serde_json::Value;
use wrapt_ai_api::{AiCallId, AiError, CallInput, RouteSpec};
use wrapt_core::{Ctx, Timestamp, actor::Actor, id::UserId};
use wrapt_db::{Db, Tx};

pub(crate) struct CallRecord {
    pub(crate) id: AiCallId,
    pub(crate) created_at: Timestamp,
    pub(crate) route: RouteSpec,
    pub(crate) provider: String,
    pub(crate) input: CallInput,
    pub(crate) request: MessagesRequest,
    pub(crate) response: Option<MessageResponse>,
    pub(crate) metadata: ResponseMetadata,
    pub(crate) attempts: i64,
    pub(crate) kind: &'static str,
    pub(crate) span: tracing::Span,
    pub(crate) batch: Option<BatchAttribution>,
}

#[derive(Clone)]
pub(crate) struct BatchAttribution {
    pub(crate) actor: Actor,
    pub(crate) on_behalf_of: UserId,
    pub(crate) batch_id: String,
    pub(crate) custom_id: String,
}

impl CallRecord {
    pub(crate) fn provenance(&self) -> wrapt_ai_api::Provenance {
        wrapt_ai_api::Provenance {
            ai_call_id: self.id,
            model: self.request.model.id().into(),
            prompt_id: self.route.prompt.id.into(),
            prompt_version: self.route.prompt.version,
            input_refs: self.input.input_refs.clone(),
            created_at: self.created_at,
        }
    }
}

pub(crate) async fn insert(db: &Db, cx: &Ctx, r: &CallRecord) -> Result<(), AiError> {
    let mut tx = Tx::begin(db, SCHEMA, cx)
        .await
        .map_err(|_| AiError::Unavailable)?;
    insert_in(&mut tx, cx, r).await?;
    tx.commit().await.map_err(|_| AiError::Unavailable)
}

pub(crate) async fn insert_in(tx: &mut Tx, cx: &Ctx, r: &CallRecord) -> Result<(), AiError> {
    let actor = serde_json::to_value(r.batch.as_ref().map_or(cx.actor(), |b| &b.actor))
        .map_err(|_| AiError::Internal)?;
    let user = r
        .batch
        .as_ref()
        .map_or(cx.actor().user_id(), |b| b.on_behalf_of);
    let batch_id = r.batch.as_ref().map(|b| b.batch_id.as_str());
    let custom_id = r.batch.as_ref().map(|b| b.custom_id.as_str());
    let classes: Vec<String> = r.input.classes.iter().map(|c| c.as_str().into()).collect();
    sqlx::query!(
        "INSERT INTO ai.call (
            id, created_at, route, prompt_id, prompt_version, model, provider, lane, kind,
            actor, on_behalf_of, subject_ref, run_ref, thread_ref, input_refs, data_classes, batch_id, custom_id, attempts, outcome
        ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,'pending')",
        r.id.as_uuid(),
        r.created_at as _,
        r.route.id,
        r.route.prompt.id,
        i64::from(r.route.prompt.version),
        r.request.model.id(),
        r.provider,
        lane_name(r.route.lane),
        r.kind,
        actor,
        user.as_uuid(),
        r.input.subject_ref,
        r.input.run_ref,
        r.input.thread_ref,
        &r.input.input_refs,
        &classes,
        batch_id,
        custom_id,
        r.attempts,
    )
    .execute(&mut **tx)
    .await
    .map_err(|_| AiError::Unavailable)?;
    Ok(())
}

pub(crate) async fn attempt(db: &Db, cx: &Ctx, r: &mut CallRecord) -> Result<(), AiError> {
    let mut tx = Tx::begin(db, SCHEMA, cx)
        .await
        .map_err(|_| AiError::Unavailable)?;
    sqlx::query!(
        "UPDATE ai.call SET attempts = attempts + 1 WHERE id = $1",
        r.id.as_uuid()
    )
    .execute(&mut *tx)
    .await
    .map_err(|_| AiError::Unavailable)?;
    tx.commit().await.map_err(|_| AiError::Unavailable)?;
    r.attempts += 1;
    Ok(())
}

pub(crate) async fn finish(
    db: &Db,
    cx: &Ctx,
    r: &CallRecord,
    error: Option<&AiError>,
) -> Result<(), AiError> {
    let mut tx = Tx::begin(db, SCHEMA, cx)
        .await
        .map_err(|_| AiError::Unavailable)?;
    finish_in(&mut tx, cx, r, error).await?;
    tx.commit().await.map_err(|_| AiError::Unavailable)
}

pub(crate) async fn finish_in(
    tx: &mut Tx,
    cx: &Ctx,
    r: &CallRecord,
    error: Option<&AiError>,
) -> Result<(), AiError> {
    let now = cx.now();
    let outcome = error.map_or("succeeded", AiError::code);
    let code = error.map(AiError::code);
    let response = r.response.as_ref();
    let usage = response.map(|r| r.usage.tokens()).unwrap_or_default();
    let served = response.map(|r| r.model.as_str());
    let geo = response.and_then(|r| r.usage.inference_geo.as_deref());
    let stop = response
        .and_then(|r| r.stop_reason.as_ref())
        .map(wrapt_ai_api::StopReason::as_str);
    let category = response
        .and_then(|r| r.stop_details.as_ref())
        .and_then(|d| d.category.as_deref());
    let iterations = response
        .and_then(|r| r.usage.iterations.as_ref())
        .map_or(0, |v| {
            v.as_u64()
                .or_else(|| v.as_array().map(|a| a.len() as u64))
                .unwrap_or(0)
        });
    let iterations = count(iterations);
    let fallback = response.is_some_and(|r| r.content.iter().any(|b| b["type"] == "fallback"));
    let latency = count(u64::try_from(until(r.created_at, now).as_millis()).unwrap_or(u64::MAX));
    sqlx::query!(
        "UPDATE ai.call SET
            finished_at=$2, served_model=$3, geo=$4, input_tokens=$5, output_tokens=$6,
            cache_read_tokens=$7, cache_creation_tokens=$8, web_search_requests=$9,
            iterations=$10, fallback_used=$11, stop_reason=$12, refusal_category=$13,
            outcome=$14, error_code=$15, latency_ms=$16, request_id=$17
         WHERE id=$1 AND finished_at IS NULL",
        r.id.as_uuid(),
        now as _,
        served,
        geo,
        count(usage.input_tokens),
        count(usage.output_tokens),
        count(usage.cache_read_tokens),
        count(usage.cache_creation_tokens),
        count(usage.web_search_requests),
        iterations,
        fallback,
        stop,
        category,
        outcome,
        code,
        latency,
        r.metadata.request_id,
    )
    .execute(&mut **tx)
    .await
    .map_err(|_| AiError::Unavailable)?;
    Ok(())
}

pub(crate) fn response_body(r: &CallRecord, error: Option<&AiError>) -> Result<Value, String> {
    r.response.as_ref().map_or_else(
        || Err(error.map_or("internal", AiError::code).into()),
        |r| serde_json::to_value(r).map_err(|_| "internal".into()),
    )
}
