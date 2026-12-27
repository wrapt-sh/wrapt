//! Who may do what to a note, for the collaboration socket and the server operations (plan D9).
//!
//! One statement per call reads the notes, their spaces, the caller's member rows and the
//! visibility predicate of ADR-0009 (the `wrapt-authz` fragment), so a verdict is one
//! consistent snapshot. The role comes from [`effective_role`] or from a share that reaches the
//! page (NTS-FR-91), whichever is higher; write permission is
//! `decide(Write)` (scopes, data class, agent ceiling) **and** a role of editor or above; the
//! `notes.enabled` switch is applied by the caller, who knows the principal's gate.

use std::collections::HashMap;

use sqlx::{PgConnection, QueryBuilder, Row};
use uuid::Uuid;
use wrapt_authz::{
    Action, ModuleTerm, ProjectDecision, ProjectFacts, ProjectScope, Resource, Visibility, Visible,
    decide_in_project,
};
use wrapt_core::Ctx;
use wrapt_core::principal::{DataClass, Principal};
use wrapt_db::{DbError, Tx, fragment};
use wrapt_notes_api::{MODULE, SpaceKind, SpaceRole};

use super::session::ClosedReason;
use crate::SCHEMA;
use crate::roles::{Need, allows, effective_role};

/// What a principal may do on an open note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NoteAccess {
    /// The effective role on the note: its space's or a share's, whichever is higher.
    pub(crate) role: SpaceRole,
    /// The note's space.
    pub(crate) space: Uuid,
    /// Whether `decide_in_project(Write)` allows and the role is editor or above (the module
    /// switch and an archived project are not included: see [`refine_archived`]).
    pub(crate) may_write: bool,
    /// The note's project (ADR-0112).
    pub(crate) project: Option<Uuid>,
}

/// The answer for one note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// The note is live and readable.
    Open(NoteAccess),
    /// The session on it must end, for this reason.
    Closed(ClosedReason),
}

/// The database failed; the caller keeps what it knew.
#[derive(Debug, thiserror::Error)]
#[error("the access check could not run")]
pub(crate) struct AccessUnavailable;

impl From<sqlx::Error> for AccessUnavailable {
    fn from(error: sqlx::Error) -> Self {
        tracing::warn!(%error, "the access check failed");
        Self
    }
}

impl From<DbError> for AccessUnavailable {
    fn from(error: DbError) -> Self {
        tracing::warn!(%error, "the access check failed");
        Self
    }
}

/// Reads the verdicts of `principal` on `notes` in one statement. With `lock`, the note rows
/// are locked (`FOR UPDATE OF n`), for a write transaction. A note that does not exist has no
/// entry in the result.
pub(crate) async fn verdicts(
    conn: &mut PgConnection,
    principal: &Principal,
    notes: &[Uuid],
    lock: bool,
) -> Result<HashMap<Uuid, Verdict>, AccessUnavailable> {
    let predicate = wrapt_authz::visibility_predicate_in_project(
        principal,
        "n",
        Visible::Content,
        ModuleTerm::Fixed(MODULE),
        crate::page_sql::PROJECT_TERM,
    )
    .map_err(|_| AccessUnavailable)?;
    let mut qb = QueryBuilder::<sqlx::Postgres>::new(
        "SELECT n.id, n.space_id, n.visibility, n.acl_principals, n.data_class, n.project_id,
                n.deleted_at IS NOT NULL AS trashed, ",
    );
    qb.push("(");
    fragment::push(&mut qb, &predicate);
    qb.push(") AS visible, s.kind, s.owner_id, s.default_role, m.role AS member_role, ");
    qb.push(crate::page_sql::SHARE_ROLE_HEAD)
        .push_bind(principal.user_id.as_uuid())
        .push(crate::page_sql::SHARE_ROLE_TAIL);
    qb.push(
        " AS share_role
         FROM notes.note n
         JOIN notes.space s ON s.id = n.space_id
         LEFT JOIN notes.space_member m ON m.space_id = s.id AND m.user_id = ",
    );
    qb.push_bind(principal.user_id.as_uuid());
    qb.push(" WHERE n.id = ANY(");
    qb.push_bind(notes.to_vec());
    qb.push(")");
    if lock {
        qb.push(" FOR UPDATE OF n");
    }
    let rows = qb.build().fetch_all(conn).await?;
    let mut out = HashMap::with_capacity(rows.len());
    for row in &rows {
        let id: Uuid = row.try_get("id")?;
        out.insert(id, verdict_of(principal, row)?);
    }
    Ok(out)
}

fn verdict_of(
    principal: &Principal,
    row: &sqlx::postgres::PgRow,
) -> Result<Verdict, AccessUnavailable> {
    let id: Uuid = row.try_get("id")?;
    let space: Uuid = row.try_get("space_id")?;
    let visible: bool = row.try_get("visible")?;
    let trashed: bool = row.try_get("trashed")?;
    if !visible {
        return Ok(Verdict::Closed(ClosedReason::Removed));
    }
    if trashed {
        return Ok(Verdict::Closed(ClosedReason::Trashed));
    }
    let kind: String = row.try_get("kind")?;
    let default_role: String = row.try_get("default_role")?;
    let member: Option<String> = row.try_get("member_role")?;
    let (Some(kind), Some(default_role)) =
        (SpaceKind::parse(&kind), SpaceRole::parse(&default_role))
    else {
        return Err(AccessUnavailable);
    };
    let member = member.as_deref().and_then(SpaceRole::parse);
    let share: Option<String> = row.try_get("share_role")?;
    let share = share.as_deref().and_then(SpaceRole::parse);
    let owner: Option<Uuid> = row.try_get("owner_id")?;
    // The system principal (a job appending a child-page link) acts in every space.
    let role = effective_role(principal, kind, owner, default_role, member)
        .max(share)
        .or_else(|| principal.is_system().then_some(SpaceRole::Admin));
    let Some(role) = role else {
        return Ok(Verdict::Closed(ClosedReason::Removed));
    };
    let visibility: String = row.try_get("visibility")?;
    let acl: Vec<Uuid> = row.try_get("acl_principals")?;
    let class: Option<String> = row.try_get("data_class")?;
    let resource = Resource {
        id,
        module: MODULE,
        visibility: Visibility::parse(&visibility).ok_or(AccessUnavailable)?,
        acl_principals: &acl,
        data_class: class.as_deref().and_then(|c| c.parse::<DataClass>().ok()),
    };
    let project: Option<Uuid> = row.try_get("project_id")?;
    // Project membership and the module switch of the project are in the predicate above; an
    // archived project is applied by `refine_archived`, which needs the registry.
    let facts = ProjectFacts {
        project,
        scope: ProjectScope::PerProject,
        archived: false,
        project_admin: false,
        started_run: false,
    };
    let may_write = decide_in_project(principal, Action::Write, &resource, &facts)
        == ProjectDecision::Allow
        && allows(Some(role), Need::Write);
    Ok(Verdict::Open(NoteAccess {
        role,
        space,
        may_write,
        project,
    }))
}

/// An archived project is read-only (ADR-0112): clears `may_write` of every open verdict whose
/// project the registry reports archived. Nothing is looked up for the system principal and
/// while isolation is off (`ProjectSet::Unscoped`), or when no verdict can write.
pub(crate) async fn refine_archived(
    directory: &dyn wrapt_projects_api::ProjectDirectory,
    principal: &Principal,
    verdicts: &mut HashMap<Uuid, Verdict>,
) -> Result<(), AccessUnavailable> {
    if principal.is_system() || !principal.projects.is_scoped() {
        return Ok(());
    }
    let mut archived: HashMap<Uuid, bool> = HashMap::new();
    for verdict in verdicts.values_mut() {
        let Verdict::Open(access) = verdict else {
            continue;
        };
        let Some(project) = access.project.filter(|_| access.may_write) else {
            continue;
        };
        if let std::collections::hash_map::Entry::Vacant(slot) = archived.entry(project) {
            let status = directory
                .find(&project.to_string())
                .await
                .map_err(|error| {
                    tracing::warn!(%error, "the project lookup failed");
                    AccessUnavailable
                })?
                .map(|found| found.project.status == wrapt_projects_api::ProjectStatus::Archived);
            slot.insert(status.unwrap_or(false));
        }
        if archived[&project] {
            access.may_write = false;
        }
    }
    Ok(())
}

/// The verdicts of `principal` on `notes`, read in a short read-only transaction, with an
/// archived project's notes read-only.
pub(crate) async fn verdicts_of(
    deps: &crate::NotesDeps,
    principal: &Principal,
    notes: &[Uuid],
) -> Result<HashMap<Uuid, Verdict>, AccessUnavailable> {
    let cx = Ctx::system("notes.collab", std::sync::Arc::clone(&deps.clock));
    let mut tx = Tx::begin(&deps.db, SCHEMA, &cx).await?;
    let result = verdicts(&mut tx, principal, notes, false).await;
    let _ = tx.rollback().await;
    let mut result = result?;
    refine_archived(&*deps.directory, principal, &mut result).await?;
    Ok(result)
}

/// A change of who may access notes, from `pg_notify('notes_access', …)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AccessEvent {
    /// Members or settings of a space changed (the payload is the space id).
    Space(Uuid),
    /// One note changed (`note:<id>`).
    Note(Uuid),
    /// Everything may have changed (the listener reconnected, or the payload was not understood).
    All,
}

impl AccessEvent {
    /// Reads a notification payload; anything unknown affects everyone.
    pub(crate) fn parse(payload: &str) -> Self {
        if let Some(id) = payload.strip_prefix("note:") {
            return Uuid::parse_str(id).map_or(Self::All, Self::Note);
        }
        Uuid::parse_str(payload).map_or(Self::All, Self::Space)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn payloads_parse_in_both_forms() {
        let id = Uuid::now_v7();
        assert_eq!(AccessEvent::parse(&id.to_string()), AccessEvent::Space(id));
        assert_eq!(
            AccessEvent::parse(&format!("note:{id}")),
            AccessEvent::Note(id)
        );
        assert_eq!(AccessEvent::parse("nonsense"), AccessEvent::All);
        assert_eq!(AccessEvent::parse("note:nonsense"), AccessEvent::All);
    }
}
