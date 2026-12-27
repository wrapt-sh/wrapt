//! The fan-out of one platform event to the loops whose `event` trigger it matches (CM5 A4).
//! The caller owns the transaction, which also holds the consumer's dedupe record.

use sqlx::Row;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::PrincipalKind;
use wrapt_db::Tx;
use wrapt_events::Event;
use wrapt_loops_api::{LoopStatus, LoopsError, RunMode, TriggerKind};

use super::admit::{NewAdmission, admit};
use crate::event_trigger::{context_of, matches};
use crate::repo::{self, Which};
use crate::service::unavailable;
use crate::{ENABLED, LoopsDeps};

/// Starts one run for every active loop whose published version has an `event` trigger that
/// lists the event's type and whose filter matches the payload; returns how many runs were
/// started. A loop that already has the event's run (a redelivery) is left alone.
pub(crate) async fn fan_out_event(
    deps: &LoopsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    event: &Event,
) -> Result<usize, LoopsError> {
    if !deps.settings.is_on(&ENABLED, cx.principal()) {
        return Ok(0);
    }
    let rows = sqlx::query(
        "SELECT l.id AS loop_id, l.owner_id, l.project_id, t.event_filter
         FROM loops.trigger t
         JOIN loops.loop_version v ON v.id = t.loop_version_id AND v.state = 'published'
         JOIN loops.loop l ON l.current_version_id = v.id
         WHERE t.kind = 'event' AND $1 = ANY (t.event_types)
           AND l.status = $2 AND l.deleted_at IS NULL
         ORDER BY l.id",
    )
    .bind(&event.event_type)
    .bind(LoopStatus::Active.as_str())
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    // The event's subject must be readable by the loop's owner before anything of the event
    // can matter to the loop: no payload filter is evaluated, no run and no trigger context
    // is made for an owner who cannot read it (ADR-0106 "As built"). The skip is silent, so a
    // filter match cannot be used to probe a restricted entity. One check per owner.
    // The loop's project is part of the check (ADR-0112): the owner must reach the loop's project
    // with Loops on, and the subject must live in that project, so an event of another project
    // never fires the loop. The answers are kept per (owner, project), not per owner.
    let mut may_read: BTreeMap<(Uuid, Uuid), bool> = BTreeMap::new();
    let mut loops = BTreeSet::new();
    for row in &rows {
        let loop_id: Uuid = row.try_get("loop_id").map_err(unavailable)?;
        let owner: Uuid = row.try_get("owner_id").map_err(unavailable)?;
        let project: Uuid = row
            .try_get::<Option<Uuid>, _>("project_id")
            .map_err(unavailable)?
            .unwrap_or(wrapt_projects_api::DEFAULT_PROJECT_ID);
        let readable = match may_read.get(&(owner, project)) {
            Some(known) => *known,
            None => {
                let known = owner_reads(deps, tx, owner, project, event.subject.id).await?;
                may_read.insert((owner, project), known);
                known
            }
        };
        if !readable {
            tracing::debug!(%loop_id, "event not delivered: its subject is not visible to the owner");
            continue;
        }
        let filter: BTreeMap<String, serde_json::Value> =
            serde_json::from_value(row.try_get("event_filter").map_err(unavailable)?)
                .unwrap_or_default();
        if matches(&filter, &event.payload) {
            loops.insert(loop_id);
        }
    }
    let context = context_of(event);
    let mut started = 0;
    for loop_id in loops {
        let row = match repo::lock(tx, cx.principal(), Which::Id(loop_id)).await {
            Ok(row) => row,
            Err(LoopsError::NotFound) => continue,
            Err(other) => return Err(other),
        };
        if row.status != LoopStatus::Active.as_str() {
            continue;
        }
        let Some(version_id) = row.current_version_id else {
            continue;
        };
        let version = repo::version_by_id(tx, version_id).await?;
        admit(
            deps,
            tx,
            cx,
            &row,
            &version,
            NewAdmission {
                mode: RunMode::Normal,
                trigger_kind: TriggerKind::Event,
                trigger_key: event.id.to_string(),
                requested_by: None,
                trigger_context: Some(context.clone()),
            },
        )
        .await?;
        started += 1;
    }
    Ok(started)
}

/// Whether the loop owner (as a session) may read the event's subject now, in the loop's
/// `project`: the owner reaches the project with Loops on, and the subject is in it. No active
/// owner means no.
async fn owner_reads(
    deps: &LoopsDeps,
    tx: &mut Tx,
    owner: Uuid,
    project: Uuid,
    subject: Uuid,
) -> Result<bool, LoopsError> {
    let principal = deps
        .identity
        .principal_for(UserId::from_uuid(owner), PrincipalKind::Session)
        .await
        .map_err(unavailable)?;
    let Some(principal) = principal else {
        return Ok(false);
    };
    match wrapt_projects_api::resolve_project(
        deps.directory.as_ref(),
        &principal,
        Some(&project.to_string()),
        wrapt_loops_api::MODULE,
        false,
    )
    .await
    {
        Ok(_) => {}
        Err(
            wrapt_projects_api::ProjectsError::NotFound
            | wrapt_projects_api::ProjectsError::ModuleDisabled,
        ) => return Ok(false),
        Err(other) => return Err(crate::scope::from_projects_error(other)),
    }
    // The subject's own project (a row with none is the first project's; the workspace-level
    // identity entities belong to no project and are never filtered by one).
    let home = deps
        .graph
        .entity_acl_any(tx, &[subject])
        .await
        .map_err(unavailable)?
        .remove(&subject);
    if let Some(home) = home
        && home.module != "identity"
        && home
            .project_id
            .unwrap_or(wrapt_projects_api::DEFAULT_PROJECT_ID)
            != project
    {
        return Ok(false);
    }
    let visible = deps
        .graph
        .filter_visible(tx, &principal, &[subject])
        .await
        .map_err(unavailable)?;
    Ok(visible.contains(&subject))
}
