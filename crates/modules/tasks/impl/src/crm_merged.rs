//! The `tasks.crm_merged` consumer (CC6 D13; ADR-0126 section 8, DR5b): a merge re-points what
//! Tasks stores about the loser, to the survivor's **current canonical key** from the graph, not
//! to the payload's: a parked `A -> B` event replayed after `B -> C` writes `C`, never `B` (review
//! M5). The graph itself has already moved the links (`created_from` follows the merge), so only
//! the text columns change.
//!
//! Two sources, each taken for what it owns, so nothing is applied twice:
//!
//! * The Directory's `directory.person.merged` and `directory.organization.merged` re-point the
//!   ref-typed custom fields (the seeded `sales.company` and `sales.contact`) that hold the
//!   loser's key.
//! * The CRM's `crm.company.merged` re-points the `source_ref` of tasks created from a deal that
//!   became `merged` (`merged_deals`): the CRM moves deals asynchronously after the Directory's
//!   event, so only it knows them. Its company key is not read here (the Directory's event did the
//!   field); the CRM's v1 `crm.person.merged` is not consumed.
//!
//! Tasks does not require the Directory (ADR-0126 section 2): without it no `directory.*` event
//! arrives and the consumer simply has nothing to do for them.
//!
//! Writes go through Tasks' own update path as the system actor, so `tasks.task.updated`, search
//! and the history behave as for any edit, and run in one transaction with `dedupe`. Every field
//! it changes is logged in `tasks.merge_move` (the merge record, the task, the field, the value
//! before and after, the task's version after the move) in the same transaction, idempotent by
//! `(merge record, task, field)` and kept 90 days. Like the other consumers that must not lose
//! events, it ignores the `tasks.enabled` gate. The reconciler in [`crate::merge_reconcile`]
//! applies the person and organization merges whose events retention trimmed.

use std::{collections::HashMap, sync::Arc};

use futures_core::future::BoxFuture;
use serde_json::{Map, Value};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::{Actor, Ctx, Principal, principal::SYSTEM_USER_ID, refs::Ref};
use wrapt_crm_api::CompanyMergedV1;
use wrapt_db::Tx;
use wrapt_directory_api::EntityMergedV1;
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_graph::ResolveState;
use wrapt_tasks_api::TaskPatch;

use crate::{LateTasks, SCHEMA, repo::Which, service::Service};

/// The consumer's name, as listed in the composition pins and `processed_event`.
pub const CRM_MERGED_CONSUMER: &str = "tasks.crm_merged";
/// The retention rule of the moved-field log.
pub const MERGE_MOVE_RULE: &str = "tasks.merge_move";

/// The CRM's company merge: Tasks takes only `merged_deals` from it.
const COMPANY_MERGED: &str = "crm.company.merged";
const ORGANIZATION_MERGED: &str = "directory.organization.merged";
const PERSON_MERGED: &str = "directory.person.merged";

/// Re-points tasks at the survivors of merges.
#[must_use]
pub fn crm_merged_consumer(late: LateTasks) -> ConsumerSpec {
    ConsumerSpec::new(
        CRM_MERGED_CONSUMER,
        EventFilter::Types(vec![COMPANY_MERGED, ORGANIZATION_MERGED, PERSON_MERGED]),
        Arc::new(CrmMerged(late)),
    )
}

struct CrmMerged(LateTasks);

fn retryable<T: std::fmt::Debug>(failure: T) -> HandlerError {
    tracing::warn!(?failure, "the merge hand-off failed an attempt");
    HandlerError::retryable("the tasks store is unavailable")
}

fn invalid<T>(_: T) -> HandlerError {
    HandlerError::permanent("the merge event payload is invalid")
}

/// What a merge re-points: `(loser key, survivor key from the payload)`.
#[derive(Debug, Clone, Default)]
pub(crate) struct Repoint {
    /// The merge record the moves are logged under (the Directory's for people and
    /// organizations, the CRM's for deals).
    pub(crate) record: Uuid,
    /// For ref-typed custom fields.
    pub(crate) fields: Vec<(String, String)>,
    /// For `source_ref` (merged deals).
    pub(crate) sources: Vec<(String, String)>,
}

fn parse(event: &Event) -> Result<Repoint, HandlerError> {
    match event.event_type.as_str() {
        // The Directory owns the people and organizations: their ref fields follow its event.
        ORGANIZATION_MERGED | PERSON_MERGED => {
            let p: EntityMergedV1 =
                serde_json::from_value(event.payload.clone()).map_err(invalid)?;
            Ok(Repoint {
                record: p.merge_record_id,
                fields: vec![(p.from_ref, p.into_ref)],
                sources: Vec::new(),
            })
        }
        // The CRM owns the deals, which it moves after the Directory's event.
        COMPANY_MERGED => {
            let p: CompanyMergedV1 =
                serde_json::from_value(event.payload.clone()).map_err(invalid)?;
            Ok(Repoint {
                record: p.merge_record,
                fields: Vec::new(),
                sources: p
                    .merged_deals
                    .into_iter()
                    .map(|d| (d.from.reference, d.into.reference))
                    .collect(),
            })
        }
        _ => Err(HandlerError::unsupported("the merge event type is unknown")),
    }
}

/// The survivor's current canonical key: the graph follows every later merge. An unknown,
/// invisible or unregistered reference falls back to the payload's key.
async fn canonical(service: &Service, tx: &mut Tx, survivor: &str) -> Result<String, HandlerError> {
    let Ok(reference) = survivor.parse::<Ref>() else {
        return Ok(survivor.to_owned());
    };
    let resolved = service
        .deps
        .graph
        .resolve_one(tx, &Principal::system(), &reference)
        .await
        .map_err(retryable)?;
    match (resolved.state, resolved.canonical_ref) {
        (ResolveState::Unavailable, _) | (_, None) => {
            tracing::warn!(
                survivor,
                "the merge survivor does not resolve; using the event's key"
            );
            Ok(survivor.to_owned())
        }
        (_, Some(canonical)) => Ok(canonical.to_string()),
    }
}

/// The system actor the moves are written as.
pub(crate) fn automation_ctx(
    component: &str,
    clock: Arc<dyn wrapt_core::time::Clock>,
    correlation: Option<wrapt_core::id::CorrelationId>,
) -> Result<Ctx, HandlerError> {
    let mut builder = Ctx::builder(
        Actor::System {
            user_id: SYSTEM_USER_ID,
            component: component.into(),
        },
        Principal::system(),
        clock,
    );
    if let Some(id) = correlation {
        builder = builder.correlation_id(id);
    }
    builder
        .build()
        .map_err(|_| HandlerError::permanent("the merge context is invalid"))
}

/// Writes one logged field; a second write of the same `(record, task, field)` changes nothing.
async fn log_field(
    tx: &mut Tx,
    record: Uuid,
    task: (Uuid, &str),
    field: &str,
    values: (&str, &str),
    version: Option<i64>,
) -> Result<(), HandlerError> {
    sqlx::query(
        "INSERT INTO tasks.merge_move \
           (merge_record_id, task_id, field, task_key, before_value, after_value, task_version) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) \
         ON CONFLICT (merge_record_id, task_id, field) DO NOTHING",
    )
    .bind(record)
    .bind(task.0)
    .bind(field)
    .bind(task.1)
    .bind(values.0)
    .bind(values.1)
    .bind(version)
    .execute(&mut **tx)
    .await
    .map_err(retryable)?;
    Ok(())
}

/// Applies one merge inside `tx` (resolve the survivors, rewrite the tasks that name the loser,
/// log every field changed); how many tasks changed.
pub(crate) async fn apply_repoint(
    service: &Service,
    tx: &mut Tx,
    acx: &Ctx,
    causation: Option<Uuid>,
    repoint: &Repoint,
) -> Result<u64, HandlerError> {
    // The merge's pages and its undo never run at the same time; a merge the Directory has
    // undone is never applied (Tasks was off through both, and its restore found nothing).
    crate::unmerged::lock_merge(tx, repoint.record)
        .await
        .map_err(retryable)?;
    let losers = |pairs: &[(String, String)]| -> Vec<String> {
        pairs.iter().map(|(from, _)| from.clone()).collect()
    };
    let (from_fields, from_sources) = (losers(&repoint.fields), losers(&repoint.sources));
    if from_fields.is_empty() && from_sources.is_empty() {
        return Ok(0);
    }
    // Locked: a concurrent user edit finishes first and the row is re-checked against
    // its new version (READ COMMITTED), so the patch below is built from current values.
    let rows = sqlx::query(
        "SELECT id, number, type_key, platform_project_id, custom, source_ref FROM tasks.task \
         WHERE deleted_at IS NULL AND (source_ref = ANY($1) OR EXISTS ( \
           SELECT 1 FROM jsonb_each_text(custom) e WHERE e.value = ANY($2))) \
         ORDER BY id FOR UPDATE",
    )
    .bind(&from_sources)
    .bind(&from_fields)
    .fetch_all(&mut **tx)
    .await
    .map_err(retryable)?;
    // Most merges change no task. Then the Directory, which may be another program, is not asked.
    if rows.is_empty() {
        return Ok(0);
    }
    if let Some(reads) = &service.deps.directory_reads
        && reads
            .merge_undone(acx, repoint.record)
            .await
            .map_err(retryable)?
            .is_some()
    {
        return Ok(0);
    }
    let mut fields = HashMap::new();
    for (from, into) in &repoint.fields {
        fields.insert(from.clone(), canonical(service, tx, into).await?);
    }
    let mut sources = HashMap::new();
    for (from, into) in &repoint.sources {
        sources.insert(from.clone(), canonical(service, tx, into).await?);
    }
    let mut changed = 0;
    for row in rows {
        let id: Uuid = row.try_get("id").map_err(retryable)?;
        let number: i64 = row.try_get("number").map_err(retryable)?;
        let type_key: String = row.try_get("type_key").map_err(retryable)?;
        let project: Option<Uuid> = row.try_get("platform_project_id").map_err(retryable)?;
        let custom: Value = row.try_get("custom").map_err(retryable)?;
        let source_ref: Option<String> = row.try_get("source_ref").map_err(retryable)?;
        // The task's own project decides which definitions apply.
        let ref_fields: Vec<String> = service
            .field_set(tx, project, &type_key)
            .await
            .map_err(retryable)?
            .iter()
            .filter(|f| f.field_type == "ref")
            .map(|f| f.key.clone())
            .collect();
        let mut patch = Map::new();
        // `(field, value before, value after)` of everything this move changes.
        let mut logged: Vec<(String, String, String)> = Vec::new();
        for key in &ref_fields {
            if let Some((from, to)) = custom
                .get(key)
                .and_then(Value::as_str)
                .and_then(|v| fields.get(v).map(|to| (v, to)))
            {
                patch.insert(key.clone(), Value::String(to.clone()));
                logged.push((format!("custom.{key}"), from.to_owned(), to.clone()));
            }
        }
        let new_source = source_ref
            .as_deref()
            .and_then(|s| sources.get(s).map(|to| (s, to)))
            .map(|(from, to)| (from.to_owned(), to.clone()));
        if patch.is_empty() && new_source.is_none() {
            continue;
        }
        let patch: TaskPatch =
            serde_json::from_value(serde_json::json!({ "custom": patch })).map_err(retryable)?;
        let mut writer = service.with_automation(causation, None);
        if let Some((from, to)) = new_source {
            logged.push(("source_ref".to_owned(), from, to.clone()));
            writer = writer.with_crm_source(to);
        }
        writer
            .update_in(tx, acx, Which::Id(id), patch, None, None)
            .await
            .map_err(retryable)?;
        let version: Option<i64> =
            sqlx::query_scalar("SELECT version FROM tasks.task WHERE id = $1")
                .bind(id)
                .fetch_optional(&mut **tx)
                .await
                .map_err(retryable)?;
        let key = format!("T-{number}");
        for (field, before, after) in &logged {
            log_field(
                tx,
                repoint.record,
                (id, &key),
                field,
                (before, after),
                version,
            )
            .await?;
        }
        changed += 1;
    }
    Ok(changed)
}

impl EventHandler for CrmMerged {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the merge event version is unknown",
                ));
            }
            let repoint = parse(event)?;
            let deps = self
                .0
                .get()
                .ok_or_else(|| HandlerError::retryable("tasks are not wired yet"))?;
            let acx = automation_ctx(
                CRM_MERGED_CONSUMER,
                cx.ctx().clock().clone(),
                Some(cx.ctx().correlation_id()),
            )?;
            let mut tx = Tx::begin(cx.db(), SCHEMA, &acx).await.map_err(retryable)?;
            if !crate::fence::dedupe(&mut tx, cx.consumer(), event.id)
                .await
                .map_err(retryable)?
            {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            let service = Service::new(deps.clone());
            apply_repoint(&service, &mut tx, &acx, Some(event.id.as_uuid()), &repoint).await?;
            tx.commit().await.map_err(retryable)?;
            Ok(())
        })
    }
}
