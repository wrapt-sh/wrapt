//! Content-free durable manifests and once-only collection of Message Batches (D14).

use std::collections::BTreeSet;

use futures_util::StreamExt;
use serde_json::{Value, json};
use wrapt_ai_api::{
    AiCallId, AiError, AiResult, BatchId, BatchItem, BatchItemResult, BatchOriginals, BatchStatus,
    CallInput, Lane, Model, Retry, RouteSpec, StopReason,
};
use wrapt_core::{Ctx, Timestamp, id::UserId, principal::DataClass};
use wrapt_db::Tx;

use crate::{
    Ai, SCHEMA,
    agent::check_classes,
    body::BodyRecord,
    pipeline::{Prepared, deadline, record_metrics},
    provider::{
        BatchRequest, BatchRequestItem, BatchResult, BatchResultItem, MessagesRequest,
        ProviderError,
    },
    record::{self, BatchAttribution},
    request,
};

pub(crate) async fn submit(
    ai: &Ai,
    cx: &Ctx,
    route: &'static RouteSpec,
    items: Vec<BatchItem>,
) -> Result<BatchId, AiError> {
    let effective = ai.resolve(route)?;
    if !effective.spec.batchable || items.is_empty() || items.len() > 100_000 {
        return Err(AiError::InvalidRequest);
    }
    let inner = ai.inner.as_ref().ok_or(AiError::NotConfigured)?;
    let registered = inner.registry.lookup(route)?;
    let mut ids = BTreeSet::new();
    let mut requests = Vec::with_capacity(items.len());
    for item in &items {
        item.validate()?;
        if !ids.insert(item.custom_id.as_str()) {
            return Err(AiError::InvalidRequest);
        }
        check_classes(&item.input.classes, effective.spec.allowed_classes)?;
        let prompt = registered
            .prompt
            .render(&item.input.variables)
            .map_err(|_| AiError::InvalidRequest)?;
        let params = request::build_batch(
            &effective,
            &prompt,
            inner.config.anthropic.as_ref(),
            &[],
            None,
        )
        .map_err(|_| AiError::InvalidRequest)?
        .params;
        requests.push(BatchRequestItem {
            custom_id: item.custom_id.clone(),
            params,
        });
    }
    let request = BatchRequest { requests };
    if serde_json::to_vec(&request)
        .map_err(|_| AiError::InvalidRequest)?
        .len()
        > 256 * 1024 * 1024
    {
        return Err(AiError::InvalidRequest);
    }
    let accepted = tokio::time::timeout_at(
        deadline(cx, effective.spec.timeout),
        inner.provider.batch_create(&request),
    )
    .await
    .map_err(|_| AiError::Timeout)?
    .map_err(ProviderError::into_ai_error)?;
    let batch = accepted.body.id;
    let stored = async {
        let mut tx = Tx::begin(&inner.db, SCHEMA, cx).await.map_err(|_| AiError::Unavailable)?;
        let actor = serde_json::to_value(cx.actor()).map_err(|_| AiError::Internal)?;
        sqlx::query!("INSERT INTO ai.batch (id,route,prompt_version,model,actor,on_behalf_of,item_count,created_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
            batch.0, effective.spec.id, i64::from(effective.spec.prompt.version), effective.spec.model.id(), actor, cx.actor().user_id().as_uuid(), i64::try_from(items.len()).map_err(|_| AiError::InvalidRequest)?, cx.now() as _)
            .execute(&mut *tx).await.map_err(|_| AiError::Unavailable)?;
        for item in &items {
            let classes: Vec<_> = item.input.classes.iter().map(|c| c.as_str().to_owned()).collect();
            sqlx::query!("INSERT INTO ai.batch_item (batch_id,custom_id,input_refs,data_classes,subject_ref,run_ref,thread_ref,state) VALUES ($1,$2,$3,$4,$5,$6,$7,'pending')",
                batch.0, item.custom_id, &item.input.input_refs, &classes, item.input.subject_ref, item.input.run_ref, item.input.thread_ref)
                .execute(&mut *tx).await.map_err(|_| AiError::Unavailable)?;
        }
        tx.commit().await.map_err(|_| AiError::Unavailable)
    }.await;
    if let Err(error) = stored {
        // The provider has accepted external work. Best-effort cancellation is mandatory
        // when the all-or-nothing manifest cannot be committed; never expose its error text.
        let _ =
            tokio::time::timeout(effective.spec.timeout, inner.provider.batch_cancel(&batch)).await;
        return Err(error);
    }
    Ok(batch)
}

pub(crate) async fn status(ai: &Ai, cx: &Ctx, batch: &BatchId) -> Result<BatchStatus, AiError> {
    let inner = ai.inner.as_ref().ok_or(AiError::NotConfigured)?;
    let response = tokio::time::timeout_at(
        deadline(cx, std::time::Duration::from_secs(60)),
        inner.provider.batch_get(batch),
    )
    .await
    .map_err(|_| AiError::Timeout)?
    .map_err(ProviderError::into_ai_error)?
    .body;
    Ok(BatchStatus {
        processing: response.processing_status,
        counts: response.request_counts,
        ended: response.ended_at,
    })
}
pub(crate) async fn cancel(ai: &Ai, cx: &Ctx, batch: &BatchId) -> Result<(), AiError> {
    let inner = ai.inner.as_ref().ok_or(AiError::NotConfigured)?;
    tokio::time::timeout_at(
        deadline(cx, std::time::Duration::from_secs(60)),
        inner.provider.batch_cancel(batch),
    )
    .await
    .map_err(|_| AiError::Timeout)?
    .map_err(ProviderError::into_ai_error)?;
    Ok(())
}

struct Header {
    route: String,
    prompt_version: i64,
    model: String,
    actor: Value,
    on_behalf_of: UserId,
}
struct Item {
    input_refs: Vec<String>,
    data_classes: Vec<String>,
    subject_ref: Option<String>,
    run_ref: Option<String>,
    thread_ref: Option<String>,
    state: String,
    ai_call_id: Option<AiCallId>,
}

pub(crate) async fn results(
    ai: &Ai,
    cx: &Ctx,
    route: &'static RouteSpec,
    batch: &BatchId,
    originals: &dyn BatchOriginals,
) -> Result<Vec<BatchItemResult>, AiError> {
    let effective = ai.resolve(route)?;
    if !effective.spec.batchable {
        return Err(AiError::InvalidRequest);
    }
    let inner = ai.inner.as_ref().ok_or(AiError::NotConfigured)?;
    let mut tx = Tx::begin(&inner.db, SCHEMA, cx)
        .await
        .map_err(|_| AiError::Unavailable)?;
    let header = sqlx::query_as!(Header, r#"SELECT route,prompt_version,model,actor,on_behalf_of AS "on_behalf_of: UserId" FROM ai.batch WHERE id=$1"#, batch.0)
        .fetch_optional(&mut *tx).await.map_err(|_| AiError::Unavailable)?.ok_or(AiError::InvalidRequest)?;
    tx.commit().await.map_err(|_| AiError::Unavailable)?;
    if header.route != effective.spec.id
        || header.prompt_version != i64::from(effective.spec.prompt.version)
    {
        return Err(AiError::InvalidRequest);
    }
    let end = deadline(cx, effective.spec.timeout);
    let state = tokio::time::timeout_at(end, inner.provider.batch_get(batch))
        .await
        .map_err(|_| AiError::Timeout)?
        .map_err(ProviderError::into_ai_error)?
        .body;
    let url = state.results_url.ok_or(AiError::Unavailable)?;
    let mut stream = tokio::time::timeout_at(end, inner.provider.batch_results(&url))
        .await
        .map_err(|_| AiError::Timeout)?
        .map_err(ProviderError::into_ai_error)?;
    // Validate the complete download before claiming items or issuing irreversible reruns.
    let mut items = Vec::new();
    while let Some(item) = tokio::time::timeout_at(end, stream.next())
        .await
        .map_err(|_| AiError::Timeout)?
    {
        items.push(item.map_err(ProviderError::into_ai_error)?);
    }
    let mut results = Vec::with_capacity(items.len());
    for item in items {
        let custom_id = item.custom_id.clone();
        let result = collect(ai, cx, route, batch, &header, item, originals).await;
        results.push(BatchItemResult { custom_id, result });
    }
    let recorded = async {
        let mut tx = Tx::begin(&inner.db, SCHEMA, cx)
            .await
            .map_err(|_| AiError::Unavailable)?;
        sqlx::query!("UPDATE ai.batch SET collected_at=$2 WHERE id=$1 AND NOT EXISTS (SELECT 1 FROM ai.batch_item WHERE batch_id=$1 AND state='pending')", batch.0, cx.now() as _)
            .execute(&mut *tx).await.map_err(|_| AiError::Unavailable)?;
        tx.commit().await.map_err(|_| AiError::Unavailable)
    }.await;
    if recorded.is_err() {
        tracing::error!(batch_id=%batch.0, "AI batch collection bookkeeping failed");
    }
    Ok(results)
}

#[allow(clippy::too_many_arguments)]
async fn collect(
    ai: &Ai,
    cx: &Ctx,
    route: &'static RouteSpec,
    batch: &BatchId,
    header: &Header,
    item: BatchResultItem,
    originals: &dyn BatchOriginals,
) -> Result<AiResult<Value>, AiError> {
    let inner = ai.inner.as_ref().ok_or(AiError::NotConfigured)?;
    let rerun = match &item.result {
        BatchResult::Succeeded { message } => message.stop_reason == Some(StopReason::Refusal),
        BatchResult::Errored { error } => matches!(
            error.error_type.as_deref(),
            Some("api_error" | "overloaded_error")
        ),
        _ => false,
    };
    let target = if rerun {
        "rerun"
    } else if matches!(item.result, BatchResult::Succeeded { .. }) {
        "collected"
    } else {
        "failed"
    };
    let mut tx = Tx::begin(&inner.db, SCHEMA, cx)
        .await
        .map_err(|_| AiError::Unavailable)?;
    let claimed = sqlx::query_as!(Item, r#"UPDATE ai.batch_item SET state=$3 WHERE batch_id=$1 AND custom_id=$2 AND state='pending'
        RETURNING input_refs,data_classes,subject_ref,run_ref,thread_ref,state,ai_call_id AS "ai_call_id: AiCallId""#, batch.0, item.custom_id, target)
        .fetch_optional(&mut *tx).await.map_err(|_| AiError::Unavailable)?;
    let fresh = claimed.is_some();
    let saved = if let Some(saved) = claimed {
        saved
    } else {
        sqlx::query_as!(Item, r#"SELECT input_refs,data_classes,subject_ref,run_ref,thread_ref,state,ai_call_id AS "ai_call_id: AiCallId" FROM ai.batch_item WHERE batch_id=$1 AND custom_id=$2"#, batch.0, item.custom_id)
            .fetch_optional(&mut *tx).await.map_err(|_| AiError::Unavailable)?.ok_or(AiError::InvalidRequest)?
    };
    if !fresh && (saved.state == "rerun" || (rerun && saved.ai_call_id.is_some())) {
        return Err(AiError::AlreadyCollected {
            ai_call_id: saved.ai_call_id.ok_or(AiError::Internal)?,
        });
    }
    let classes: Vec<DataClass> = saved
        .data_classes
        .iter()
        .map(|c| c.parse().map_err(|_| AiError::Internal))
        .collect::<Result<_, _>>()?;
    let effective = ai.resolve(route)?;
    check_classes(&classes, effective.spec.allowed_classes)?;
    let input = CallInput {
        classes,
        input_refs: saved.input_refs,
        subject_ref: saved.subject_ref,
        run_ref: saved.run_ref,
        thread_ref: saved.thread_ref,
        ..CallInput::default()
    };
    if rerun {
        if !fresh {
            return Err(AiError::MissingOriginal);
        }
        let prepared: Result<_, AiError> = (|| {
            let original = originals
                .input(&item.custom_id)
                .ok_or(AiError::MissingOriginal)?;
            // Validate every declared original class as well as the authoritative manifest.
            check_classes(&original.classes, effective.spec.allowed_classes)?;
            let mut input = input;
            for class in original.classes {
                if !input.classes.contains(&class) {
                    input.classes.push(class);
                }
            }
            input.variables = original.variables;
            let mut p = ai.prepare(route, input)?;
            p.route.spec.lane = Lane::Bulk;
            p.kind = "rerun";
            p.batch = Some(attribution(header, batch, &item.custom_id)?);
            p.reserved = Some((AiCallId::new(), cx.now()));
            Ok(p)
        })();
        let p = match prepared {
            Ok(p) => p,
            Err(error) => {
                let state = if error.retry() == Retry::Never {
                    "failed"
                } else {
                    "pending"
                };
                sqlx::query!(
                    "UPDATE ai.batch_item SET state=$3 WHERE batch_id=$1 AND custom_id=$2 AND state='rerun'",
                    batch.0,
                    item.custom_id,
                    state,
                )
                .execute(&mut *tx)
                .await
                .map_err(|_| AiError::Unavailable)?;
                tx.commit().await.map_err(|_| AiError::Unavailable)?;
                return Err(error);
            }
        };
        let record = p.record(cx, "rerun", false);
        record::insert_in(&mut tx, cx, &record).await?;
        link(&mut tx, batch, &item.custom_id, record.id).await?;
        tx.commit().await.map_err(|_| AiError::Unavailable)?;
        // The durable claim and pending call are committed BEFORE any request. A second
        // collector immediately sees AlreadyCollected, including while this call is in flight.
        let end = deadline(cx, p.route.spec.timeout);
        let result = Box::pin(inner.clone().bounded(cx.clone(), p, end, None)).await;
        let (state, call_id) = match &result {
            Ok(result) => ("collected", Some(result.provenance.ai_call_id)),
            Err(error) if error.retry() == Retry::Never => ("failed", Some(record.id)),
            Err(_) => ("pending", None),
        };
        let recorded = async {
            let mut tx = Tx::begin(&inner.db, SCHEMA, cx)
                .await
                .map_err(|_| AiError::Unavailable)?;
            // Only this claim may release or finish the item; a later collector's claim
            // must never be overwritten by a stale completion.
            sqlx::query!(
                "UPDATE ai.batch_item SET state=$4, ai_call_id=$5 WHERE batch_id=$1 AND custom_id=$2 AND state='rerun' AND ai_call_id=$3",
                batch.0,
                item.custom_id,
                record.id.as_uuid(),
                state,
                call_id.map(|id| id.as_uuid()),
            )
            .execute(&mut *tx)
            .await
            .map_err(|_| AiError::Unavailable)?;
            tx.commit().await.map_err(|_| AiError::Unavailable)
        }.await;
        if recorded.is_err() {
            tracing::error!(batch_id=%batch.0, custom_id=%item.custom_id, ai_call_id=%record.id, "AI batch rerun bookkeeping failed");
        }
        return result;
    }
    let message = match item.result {
        BatchResult::Succeeded { message } => *message,
        BatchResult::Errored { error } => {
            tx.commit().await.map_err(|_| AiError::Unavailable)?;
            return Err(error.into_ai_error());
        }
        BatchResult::Canceled => {
            tx.commit().await.map_err(|_| AiError::Unavailable)?;
            return Err(AiError::Cancelled);
        }
        BatchResult::Expired => {
            tx.commit().await.map_err(|_| AiError::Unavailable)?;
            return Err(AiError::Unavailable);
        }
    };
    let model: Model =
        serde_json::from_value(json!(header.model)).map_err(|_| AiError::Internal)?;
    let mut p = Prepared {
        registered: inner.registry.lookup(route)?.spec,
        request: MessagesRequest::new(model, effective.spec.effort, effective.spec.max_tokens),
        route: effective,
        input,
        reserved: None,
        batch: Some(attribution(header, batch, &item.custom_id)?),
        kind: "batch_item",
    };
    p.route.spec.model = model;
    let value = inner.value(&p, &message);
    let mut record = p.record(cx, "batch_item", false);
    record.response = Some(message.clone());
    record.attempts = 1;
    if fresh {
        record::insert_in(&mut tx, cx, &record).await?;
        record::finish_in(&mut tx, cx, &record, value.as_ref().err()).await?;
        link(&mut tx, batch, &item.custom_id, record.id).await?;
    } else {
        let id = saved.ai_call_id.ok_or(AiError::Internal)?;
        let original = sqlx::query!(
            r#"SELECT created_at AS "created_at: Timestamp", model FROM ai.call WHERE id=$1"#,
            id.as_uuid()
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| AiError::Unavailable)?;
        record.id = id;
        record.created_at = original.created_at;
        record.request.model =
            serde_json::from_value(json!(original.model)).map_err(|_| AiError::Internal)?;
    }
    tx.commit().await.map_err(|_| AiError::Unavailable)?;
    if fresh {
        record_metrics(inner, cx, &record, value.as_ref().err());
        // The original request is caller-owned; do not invent a rendered prompt or persist
        // one in the manifest. The body log identifies the provider's submitted item instead.
        let body = BodyRecord {
            ai_call_id: record.id,
            route: p.route.spec.id.into(),
            data_classes: p.input.classes.clone(),
            request: json!({"batch_id":batch.0,"custom_id":item.custom_id}),
            response: serde_json::to_value(&message).map_err(|_| "internal".into()),
        };
        if inner.body_sink.store(body).await.is_err() {
            tracing::error!(ai_call_id=%record.id, "AI body storage failed");
        }
    }
    Ok(AiResult {
        value: value?,
        provenance: record.provenance(),
        usage: message.usage.tokens(),
        stop_reason: message.stop_reason.ok_or(AiError::Internal)?,
        served_model: message.model,
    })
}

fn attribution(
    header: &Header,
    batch: &BatchId,
    custom_id: &str,
) -> Result<BatchAttribution, AiError> {
    Ok(BatchAttribution {
        actor: serde_json::from_value(header.actor.clone()).map_err(|_| AiError::Internal)?,
        on_behalf_of: header.on_behalf_of,
        batch_id: batch.0.clone(),
        custom_id: custom_id.into(),
    })
}
async fn link(tx: &mut Tx, batch: &BatchId, custom_id: &str, id: AiCallId) -> Result<(), AiError> {
    sqlx::query!(
        "UPDATE ai.batch_item SET ai_call_id=$3 WHERE batch_id=$1 AND custom_id=$2",
        batch.0,
        custom_id,
        id.as_uuid()
    )
    .execute(&mut **tx)
    .await
    .map_err(|_| AiError::Unavailable)?;
    Ok(())
}
