//! Meetings shared with other projects (ADR-0112 "Meetings shared with other projects", PJ4S).
//!
//! A meeting keeps one home project (`meeting.project_id`) and may be shared with other projects
//! where Meetings is on. `meetings.meeting_project` is the source of truth; `apply_shares` is the
//! only writer and keeps its three copies in one transaction: the table, the local mirror
//! `meeting.shared_project_ids` (read by the predicate and the list filter) and
//! `graph.entity.shared_project_ids` (read by search, the graph and realtime; the graph call also
//! emits `graph.entity.acl_changed`). It then bumps the version and emits
//! `meetings.meeting.updated`, whose ACL snapshot carries `shared_projects`.
//!
//! * **Who:** `share` needs write on the meeting (the home project's rules), membership of the
//!   target (a workspace admin counts), a standard meeting (`org` visibility), an active target
//!   with Meetings on, and a target other than the home project. `unshare` needs write on the
//!   meeting or the admin role in the target project. Agents never share by themselves: the MCP
//!   tool is always a proposal that applies through these functions.
//! * **Restricted:** a meeting that becomes restricted loses every share in the same transaction
//!   ([`clear_all`], called from the one ACL writer).
//! * **Archive:** [`project_archived_consumer`] removes the shares into an archived project; a
//!   restore brings nothing back.
//! * **Repair:** `meetings.shared_projects_sync` makes the local and graph arrays match the table.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use uuid::Uuid;
use wrapt_core::principal::{Principal, Role};
use wrapt_core::refs::Ref;
use wrapt_core::{Ctx, Version};
use wrapt_db::Tx;
use wrapt_events::audit::{self, AuditCategory, AuditDraft, AuditOutcome};
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_meetings_api::dto::MeetingShares;
use wrapt_meetings_api::{MODULE, MeetingsError};
use wrapt_projects_api::events::{PROJECT_ARCHIVED, ProjectArchivedV1};
use wrapt_projects_api::{DEFAULT_PROJECT_ID, ProjectStatus, ProjectsError, ResolvedProject};

use crate::SCHEMA;
use crate::access::{
    Chips, facts_for, is_agent, load_visible, require_edit, require_write_scope, unavailable,
};
use crate::deps::{LateMeetings, MeetingsDeps};
use crate::events::emit_updated;
use crate::failure::Failure;
use crate::fence::dedupe;
use crate::meeting::{self, MeetingRow};
use crate::settings::ensure_enabled;

/// The consumer name of the archive hook.
pub const PROJECT_ARCHIVED_CONSUMER: &str = "meetings.project_archived";
/// The job kind and the schedule name of the repair.
pub const SHARED_PROJECTS_SYNC_KIND: &str = "meetings.shared_projects_sync";
/// Meetings per batch of the repair.
const BATCH: i64 = 500;

// ---- the one writer ------------------------------------------------------------------------------

/// The projects `meeting` is shared with according to the table, sorted.
async fn table_projects(tx: &mut Tx, meeting: Uuid) -> Result<Vec<Uuid>, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT project_id FROM meetings.meeting_project WHERE meeting_id = $1 ORDER BY project_id",
    )
    .bind(meeting)
    .fetch_all(&mut **tx)
    .await?)
}

/// Adds `add` and removes `remove` in the table, then writes the local mirror and the graph
/// array, bumps the version and emits `meetings.meeting.updated` (`announce`). The meeting row
/// must be locked by the caller. Returns the projects it is shared with afterwards; writes
/// nothing when the table already holds exactly that.
pub(crate) async fn apply_shares(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    id: Uuid,
    add: &[Uuid],
    remove: &[Uuid],
    announce: bool,
) -> Result<Vec<Uuid>, Failure> {
    let before = table_projects(tx, id).await?;
    let actor = cx.actor().user_id().as_uuid();
    for project in add {
        sqlx::query(
            "INSERT INTO meetings.meeting_project (meeting_id, project_id, shared_by, shared_at) \
             VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
        )
        .bind(id)
        .bind(project)
        .bind(actor)
        .bind(cx.now())
        .execute(&mut **tx)
        .await?;
    }
    if !remove.is_empty() {
        sqlx::query(
            "DELETE FROM meetings.meeting_project WHERE meeting_id = $1 AND project_id = ANY($2)",
        )
        .bind(id)
        .bind(remove)
        .execute(&mut **tx)
        .await?;
    }
    let after = table_projects(tx, id).await?;
    if after == before {
        return Ok(after);
    }
    write_mirrors(deps, tx, cx, id, &after, announce).await?;
    Ok(after)
}

/// Writes `projects` to the local array and the graph array, bumps the version and announces.
async fn write_mirrors(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    id: Uuid,
    projects: &[Uuid],
    announce: bool,
) -> Result<(), Failure> {
    let actor = cx.actor();
    sqlx::query(
        "UPDATE meetings.meeting SET shared_project_ids = $2, version = version + 1, \
         updated_at = $3, updated_by = $4, updated_via = $5 WHERE id = $1",
    )
    .bind(id)
    .bind(projects)
    .bind(cx.now())
    .bind(actor.user_id().as_uuid())
    .bind(serde_json::to_value(actor).map_err(|_| Failure::Invalid("actor"))?)
    .execute(&mut **tx)
    .await?;
    if projects.is_empty() {
        // Clearing works on a merged or erased entity too (set_shared_projects refuses those): a
        // terminal meeting keeps no audience, and a graph array left behind would be drift the
        // repair selects forever.
        deps.graph.clear_shared_projects(tx, id).await?;
    } else {
        deps.graph.set_shared_projects(tx, id, projects).await?;
    }
    if announce {
        emit_updated(deps, tx, id, &["shared_projects"]).await?;
    }
    Ok(())
}

/// Removes every share of the meeting (it became restricted, or it is being deleted), in the
/// caller's transaction; `announce` also emits the change event (a delete emits its own).
pub(crate) async fn clear_all(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    id: Uuid,
    announce: bool,
) -> Result<(), Failure> {
    let held = table_projects(tx, id).await?;
    let local: Vec<Uuid> =
        sqlx::query_scalar("SELECT shared_project_ids FROM meetings.meeting WHERE id = $1")
            .bind(id)
            .fetch_one(&mut **tx)
            .await?;
    if held.is_empty() && local.is_empty() {
        return Ok(());
    }
    sqlx::query("DELETE FROM meetings.meeting_project WHERE meeting_id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    write_mirrors(deps, tx, cx, id, &[], announce).await?;
    if !held.is_empty() {
        let row = meeting::load(tx, id, false).await?;
        audit_entry(
            tx,
            &row,
            "meetings.unshared",
            json!({"projects": held, "reason": "no_longer_shareable"}),
        )
        .await?;
    }
    Ok(())
}

async fn audit_entry(
    tx: &mut Tx,
    row: &MeetingRow,
    action: &str,
    details: serde_json::Value,
) -> Result<(), Failure> {
    audit::record(
        tx,
        AuditDraft::new(AuditCategory::Security, action, AuditOutcome::Success)
            .subject(
                row.key()
                    .parse::<Ref>()
                    .map_err(|_| Failure::Invalid("bad meeting key"))?,
                row.id,
            )
            .details(details),
    )
    .await?;
    Ok(())
}

// ---- the service calls ---------------------------------------------------------------------------

fn project_error(e: ProjectsError) -> MeetingsError {
    match e {
        ProjectsError::NotFound => MeetingsError::NotFound,
        ProjectsError::Invalid(errors) => MeetingsError::Invalid(errors),
        other => {
            tracing::warn!(error = %other, "the projects registry failed");
            MeetingsError::Unavailable
        }
    }
}

/// The target project of a share or unshare. A project the caller is not in is `NotFound`, never
/// confirmed. For a share the project must be active and have Meetings on; an unshare must stay
/// possible whatever the state of the target, so it checks membership only.
async fn target_of(
    deps: &MeetingsDeps,
    p: &Principal,
    param: &str,
    sharing: bool,
) -> Result<ResolvedProject, MeetingsError> {
    let key = param.trim();
    if key.is_empty() {
        return Err(MeetingsError::Invalid(vec![wrapt_core::FieldError::new(
            "/project",
            "required",
            "Name the project by its slug or id.",
        )]));
    }
    let found = deps
        .projects
        .find(key)
        .await
        .map_err(project_error)?
        .ok_or(MeetingsError::NotFound)?;
    let id = found.project.id.as_uuid();
    if !p.projects.contains(id) {
        return Err(MeetingsError::NotFound);
    }
    if sharing {
        if found.project.status == ProjectStatus::Archived {
            return Err(MeetingsError::ProjectArchived);
        }
        if p.modules_off
            .iter()
            .any(|off| off.project == id && off.module == MODULE)
        {
            return Err(MeetingsError::ShareModuleOff);
        }
    }
    Ok(found)
}

/// The result the routes return: the projects the caller reaches among those the meeting is
/// shared with, and the version.
async fn result_of(
    deps: &MeetingsDeps,
    p: &Principal,
    tx: &mut Tx,
    id: Uuid,
    changed: bool,
) -> Result<MeetingShares, MeetingsError> {
    let row = meeting::load(tx, id, false).await.map_err(unavailable)?;
    let chips = Chips::load(deps, p, row.shared_project_ids.iter().copied().map(Some)).await?;
    let mut shared: Vec<_> = row
        .shared_project_ids
        .iter()
        .filter_map(|id| chips.of(Some(*id)))
        .collect();
    shared.sort_by(|a, b| a.slug.cmp(&b.slug));
    Ok(MeetingShares {
        id: row.id,
        meeting: row.key(),
        version: Version::try_from(row.version).map_err(|_| MeetingsError::Unavailable)?,
        shared_projects: shared,
        changed,
    })
}

/// Serialises a share into `project` with the archive consumer of that project: the share holds
/// the lock shared, the consumer exclusively, so the consumer sees every committed share and a
/// share that waits for it re-reads the project's status afterwards. Taken before any meeting row
/// is locked (the consumer locks the lock, then rows).
async fn lock_target(tx: &mut Tx, project: Uuid, exclusive: bool) -> Result<(), sqlx::Error> {
    let sql = if exclusive {
        "SELECT pg_advisory_xact_lock(hashtextextended('meetings.share_target:' || $1::text, 0))"
    } else {
        "SELECT pg_advisory_xact_lock_shared(hashtextextended('meetings.share_target:' || $1::text, 0))"
    };
    sqlx::query(sql).bind(project).execute(&mut **tx).await?;
    Ok(())
}

/// Shares the meeting `key` with `project`.
///
/// # Errors
/// See [`wrapt_meetings_api::MeetingsService::share`].
pub(crate) async fn share(
    deps: &MeetingsDeps,
    cx: &Ctx,
    key: &str,
    project: &str,
) -> Result<MeetingShares, MeetingsError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    let out = share_in_tx(deps, &mut tx, cx, key, project).await?;
    tx.commit().await.map_err(unavailable)?;
    Ok(out)
}

/// [`share`] in the caller's transaction: the proposal apply commits the share, its inverse and
/// the ledger row together (ADR-0090). The caller commits.
///
/// # Errors
/// See [`wrapt_meetings_api::MeetingsService::share`].
pub(crate) async fn share_in_tx(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    key: &str,
    project: &str,
) -> Result<MeetingShares, MeetingsError> {
    ensure_enabled(&deps.settings, cx.principal())?;
    let p = cx.principal();
    let target = target_of(deps, p, project, true).await?;
    let target_id = target.project.id.as_uuid();
    // Serialise with the archive consumer, then look the project up again: one archived since the
    // first lookup is refused here, and one archived later has its consumer wait for this commit.
    lock_target(tx, target_id, false)
        .await
        .map_err(unavailable)?;
    let current = deps
        .projects
        .find(&target_id.to_string())
        .await
        .map_err(project_error)?
        .ok_or(MeetingsError::NotFound)?;
    if current.project.status == ProjectStatus::Archived {
        return Err(MeetingsError::ProjectArchived);
    }
    let row = load_visible(tx, p, key, true).await?;
    if p.role == Role::Guest {
        return Err(MeetingsError::Forbidden);
    }
    let facts = facts_for(deps, p, &row).await?;
    require_edit(p, &row, &facts)?;
    if row.project_id.unwrap_or(DEFAULT_PROJECT_ID) == target_id {
        return Err(MeetingsError::ShareHome);
    }
    if row.visibility != "org" {
        return Err(MeetingsError::ShareRestricted);
    }
    let changed = if row.shared_project_ids.contains(&target_id) {
        false
    } else {
        apply_shares(deps, tx, cx, row.id, &[target_id], &[], true)
            .await
            .map_err(unavailable)?;
        audit_entry(
            tx,
            &row,
            "meetings.shared",
            json!({"project": target.project.slug, "project_id": target_id}),
        )
        .await
        .map_err(unavailable)?;
        true
    };
    result_of(deps, p, tx, row.id, changed).await
}

/// Takes the meeting `key`'s share from `project`.
///
/// # Errors
/// See [`wrapt_meetings_api::MeetingsService::unshare`].
pub(crate) async fn unshare(
    deps: &MeetingsDeps,
    cx: &Ctx,
    key: &str,
    project: &str,
) -> Result<MeetingShares, MeetingsError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    let out = unshare_in_tx(deps, &mut tx, cx, key, project).await?;
    tx.commit().await.map_err(unavailable)?;
    Ok(out)
}

/// [`unshare`] in the caller's transaction (the proposal revert commits it with its ledger row).
///
/// # Errors
/// See [`wrapt_meetings_api::MeetingsService::unshare`].
pub(crate) async fn unshare_in_tx(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    key: &str,
    project: &str,
) -> Result<MeetingShares, MeetingsError> {
    ensure_enabled(&deps.settings, cx.principal())?;
    let p = cx.principal();
    let target = target_of(deps, p, project, false).await?;
    let target_id = target.project.id.as_uuid();
    let row = load_visible(tx, p, key, true).await?;
    if is_agent(p) {
        return Err(MeetingsError::Forbidden);
    }
    // The token's write scope is a ceiling the admin exception below does not lift.
    require_write_scope(p)?;
    // Someone who may edit the meeting, or an admin of the project the share goes into.
    let facts = facts_for(deps, p, &row).await?;
    if let Err(refused) = require_edit(p, &row, &facts) {
        let admin = p.role == Role::Admin
            || deps
                .projects
                .is_project_admin(p.user_id.as_uuid(), target_id)
                .await
                .map_err(project_error)?;
        if !admin {
            return Err(refused);
        }
    }
    let changed = if row.shared_project_ids.contains(&target_id) {
        apply_shares(deps, tx, cx, row.id, &[], &[target_id], true)
            .await
            .map_err(unavailable)?;
        audit_entry(
            tx,
            &row,
            "meetings.unshared",
            json!({"project": target.project.slug, "project_id": target_id}),
        )
        .await
        .map_err(unavailable)?;
        true
    } else {
        false
    };
    result_of(deps, p, tx, row.id, changed).await
}

// ---- an archived project --------------------------------------------------------------------------

/// Removes the shares into a project when it is archived (`projects.project.archived` with
/// `archived: true`). A restore (`archived: false`) changes nothing: the shares do not come back.
#[must_use]
pub fn project_archived_consumer(late: LateMeetings) -> ConsumerSpec {
    ConsumerSpec::new(
        PROJECT_ARCHIVED_CONSUMER,
        EventFilter::Types(vec![PROJECT_ARCHIVED]),
        Arc::new(Archived(late)),
    )
}

/// Removes every share into the archived project `project_id`, in the caller's transaction.
async fn revoke_into(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    project_id: Uuid,
    slug: &str,
) -> Result<(), Failure> {
    // Wait for the shares into this project that are being written, then see them.
    lock_target(tx, project_id, true).await?;
    let meetings: Vec<Uuid> = sqlx::query_scalar(
        "SELECT meeting_id FROM meetings.meeting_project WHERE project_id = $1 ORDER BY meeting_id",
    )
    .bind(project_id)
    .fetch_all(&mut **tx)
    .await?;
    for id in meetings {
        let row = meeting::load(tx, id, true).await?;
        apply_shares(deps, tx, cx, id, &[], &[project_id], true).await?;
        audit_entry(
            tx,
            &row,
            "meetings.unshared",
            json!({"project": slug, "project_id": project_id, "reason": "project_archived"}),
        )
        .await?;
    }
    Ok(())
}

struct Archived(LateMeetings);

fn retryable<T: std::fmt::Display>(error: T) -> HandlerError {
    tracing::warn!(%error, "the project archive consumer failed");
    HandlerError::retryable("the meetings store is unavailable")
}

impl EventHandler for Archived {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known || event.event_type != PROJECT_ARCHIVED {
                return Err(HandlerError::unsupported(
                    "the event type or version is unknown",
                ));
            }
            let payload: ProjectArchivedV1 = serde_json::from_value(event.payload.clone())
                .map_err(|_| HandlerError::permanent("the archive event payload is invalid"))?;
            let deps = self
                .0
                .get()
                .ok_or_else(|| HandlerError::retryable("meetings are not wired yet"))?;
            let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
                .await
                .map_err(retryable)?;
            if !dedupe(&mut tx, cx.consumer(), event.id).await? {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            if payload.archived {
                revoke_into(deps, &mut tx, cx.ctx(), payload.project_id, &payload.slug)
                    .await
                    .map_err(retryable)?;
            }
            tx.commit().await.map_err(retryable)?;
            Ok(())
        })
    }
}

// ---- repair ----------------------------------------------------------------------------------------

/// The meetings whose table, local array and graph array disagree. The graph's copy comes from
/// the graph crate's fragment, so this module names no platform table (ADR-0002).
fn drift() -> String {
    // `m.id` is a valid row id column, so this never fails; were it to, the empty text would be
    // a SQL error the callers already report, not a panic.
    let graph_copy = wrapt_graph::sql::shared_project_ids_of("m.id").unwrap_or_default();
    format!(
        "FROM meetings.meeting m WHERE \
         m.shared_project_ids IS DISTINCT FROM COALESCE((SELECT array_agg(p.project_id ORDER BY p.project_id) \
             FROM meetings.meeting_project p WHERE p.meeting_id = m.id), '{{}}'::uuid[]) \
         OR {graph_copy} IS DISTINCT FROM \
            COALESCE((SELECT array_agg(p.project_id ORDER BY p.project_id) \
             FROM meetings.meeting_project p WHERE p.meeting_id = m.id), '{{}}'::uuid[])"
    )
}

/// How many meetings disagree with their share table: the rollout gate counts them as unfinished
/// work (a drifted mirror means a reader sees the wrong meetings).
pub(crate) async fn drifted(tx: &mut Tx) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) {}", drift())))
        .fetch_one(&mut **tx)
        .await
}

/// Removes the shares into projects the registry reports archived (a share written after the
/// archive consumer ran, or an event that never arrived); returns the meetings it changed.
async fn revoke_archived(deps: &MeetingsDeps, cx: &Ctx) -> Result<u64, Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    let targets: Vec<Uuid> =
        sqlx::query_scalar("SELECT DISTINCT project_id FROM meetings.meeting_project")
            .fetch_all(&mut *tx)
            .await?;
    tx.rollback().await?;
    let mut changed = 0_u64;
    let found_all = deps
        .projects
        .find_many(&targets)
        .await
        .map_err(|e| Failure::from(project_error(e)))?;
    for found in found_all {
        if found.project.status != ProjectStatus::Archived {
            continue;
        }
        let id = found.project.id.as_uuid();
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
        let before: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM meetings.meeting_project WHERE project_id = $1",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        revoke_into(deps, &mut tx, cx, id, &found.project.slug).await?;
        tx.commit().await?;
        changed += u64::try_from(before).unwrap_or(0);
    }
    Ok(changed)
}

/// Makes the local and graph arrays of every drifted meeting equal to the table; returns how many
/// meetings it repaired. `cancelled` is checked between meetings (call again to resume).
///
/// # Errors
/// [`Failure`] on a database or graph failure; the meetings repaired before it stay.
pub(crate) async fn sync(
    deps: &MeetingsDeps,
    cx: &Ctx,
    cancelled: impl Fn() -> bool,
) -> Result<u64, Failure> {
    let mut repaired = revoke_archived(deps, cx).await?;
    loop {
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
        let ids: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT m.id {} ORDER BY m.id LIMIT $1 FOR UPDATE OF m SKIP LOCKED",
            drift()
        )))
        .bind(BATCH)
        .fetch_all(&mut *tx)
        .await?;
        if ids.is_empty() {
            tx.rollback().await?;
            return Ok(repaired);
        }
        for id in &ids {
            if cancelled() {
                tx.commit().await?;
                return Ok(repaired);
            }
            // A deleted meeting has no shares.
            sqlx::query(
                "DELETE FROM meetings.meeting_project WHERE meeting_id = $1 AND EXISTS \
                 (SELECT 1 FROM meetings.meeting m WHERE m.id = $1 AND m.deleted_at IS NOT NULL)",
            )
            .bind(id)
            .execute(&mut *tx)
            .await?;
            let expected = table_projects(&mut tx, *id).await?;
            write_mirrors(deps, &mut tx, cx, *id, &expected, true).await?;
            repaired += 1;
        }
        tx.commit().await?;
        if cancelled() {
            return Ok(repaired);
        }
    }
}

struct Handler(MeetingsDeps);

impl JobHandler for Handler {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system(SHARED_PROJECTS_SYNC_KIND, self.0.clock.clone());
            match sync(&self.0, &cx, || job.cancelled().is_cancelled()).await {
                Ok(repaired) => {
                    if job.cancelled().is_cancelled() {
                        return Err(JobError::Cancelled);
                    }
                    tracing::info!(repaired, "meetings shared projects sync done");
                    Ok(())
                }
                Err(e) => Err(e.job_error()),
            }
        })
    }
}

/// The `meetings.shared_projects_sync` kind and its handler (idempotent).
#[must_use]
pub fn shared_projects_sync_job(deps: MeetingsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: SHARED_PROJECTS_SYNC_KIND,
            queue: "maintenance",
            max_attempts: 5,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(Handler(deps)),
    )
}

/// Daily at 04:07 UTC; a missed fire runs once and a running job is not doubled.
#[must_use]
pub fn shared_projects_sync_schedule() -> StaticSchedule {
    StaticSchedule {
        name: SHARED_PROJECTS_SYNC_KIND,
        cron: "7 4 * * *",
        timezone: "UTC",
        kind: SHARED_PROJECTS_SYNC_KIND,
        args: serde_json::json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_drift_condition_names_the_table_the_local_and_the_graph_copy() {
        let drift = drift();
        assert!(drift.contains("meetings.meeting_project"));
        assert!(drift.contains("m.shared_project_ids"));
        assert!(drift.contains(&wrapt_graph::sql::shared_project_ids_of("m.id").unwrap()));
    }
}
