//! Recent items on the server, "visits" (plan home-launchpad E8, HL1; ADR-0090 "As built (HL1)").
//!
//! `shell.visit (user_id, ref, project_id, visited_at)` holds one row per person and entity she
//! opened, so Home's Jump back in and the palette's recents show the same list on every device.
//!
//! * **Recording** resolves the ref through the graph with the caller's access (C17, ADR-0008):
//!   only a live entity she may read is recorded, under its canonical ref (an alias or a merged
//!   entity leads to its survivor; the anchor is dropped; a child such as `L-3/run-42` is kept),
//!   and its project comes from the graph, never from the request. The write keeps her newest
//!   [`KEEP`] rows, in the same transaction.
//! * **Listing** returns refs and times only, newest first; the client resolves each ref again,
//!   so access is applied at display time and refs that are gone drop out.
//! * **Who** (`require_personal`): sessions, and personal tokens with `harness:write` to record
//!   or `harness:read` to list; agents, plugin tokens and guests are refused. A person's visits
//!   are hers alone: no other caller, administrators included, reads them.

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::{Principal, ProjectSet, Role};
use wrapt_core::refs::{KeyRef, Prefix, Ref};
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_graph::ResolveState;
use wrapt_projects_api::{ProjectChoice, resolve_project_or_all};
use wrapt_shell_api::ShellError;

use crate::access::{Level, require_personal};
use crate::inbox::internal;
use crate::review::destination::from_projects;
use crate::{SCHEMA, ShellDeps};

/// The most visits kept per person; the write trims the rest, oldest first.
pub(crate) const KEEP: i64 = 200;

/// The longest ref accepted (the table's check).
pub(crate) const MAX_REF_LEN: usize = 128;

/// The module id given to the project resolver: the shell is never switched off in a project.
const MODULE: &str = "shell";

/// One visit, as listed.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub(crate) struct VisitRow {
    /// The canonical ref.
    #[sqlx(rename = "ref")]
    pub reference: String,
    /// When she last opened it.
    pub visited_at: Timestamp,
}

/// Which visits a list returns.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Filter {
    /// Every visit: isolation is off for the caller, or she reaches every project.
    Everything,
    /// One project's.
    Project(Uuid),
    /// The projects she reaches, and visits recorded without a project.
    Reachable(Vec<Uuid>),
}

/// Visits are a person's own: `require_personal`, and never a guest (PRD-00 §11: a guest's Home
/// has no Jump back in).
///
/// # Errors
/// [`ShellError::Forbidden`].
fn require_visits(cx: &Ctx, level: Level) -> Result<(), ShellError> {
    require_personal(cx, level)?;
    if cx.principal().role == Role::Guest {
        return Err(ShellError::Forbidden);
    }
    Ok(())
}

/// The key ref `text` names, without its anchor; `None` for text that is not a key ref (an
/// external ref, a malformed one, or one longer than the table allows).
pub(crate) fn key_ref(text: &str) -> Option<Ref> {
    match text.trim().parse::<Ref>().ok()? {
        Ref::Key(k) => {
            let canonical = Ref::Key(KeyRef { anchor: None, ..k });
            (canonical.to_string().len() <= MAX_REF_LEN).then_some(canonical)
        }
        Ref::External(_) => None,
    }
}

/// The project a visit is filed under: the entity's own when the viewer reaches it, otherwise the
/// first project it is shared into that she reaches (PJ4S), otherwise its own.
fn project_for(viewer: &Principal, own: Option<Uuid>, shared: &[Uuid]) -> Option<Uuid> {
    match own {
        Some(p) if viewer.projects.contains(p) => Some(p),
        _ => shared
            .iter()
            .copied()
            .find(|p| viewer.projects.contains(*p))
            .or(own),
    }
}

/// Records that the caller opened `reference` now.
///
/// # Errors
/// [`ShellError::Forbidden`] for a caller who may not record; [`ShellError::NotFound`] when the
/// ref is unknown, deleted or not readable by her (not told apart); [`ShellError::Invalid`] when
/// it leads to an external ref; otherwise a database failure.
pub(crate) async fn record(deps: &ShellDeps, cx: &Ctx, reference: &Ref) -> Result<(), ShellError> {
    require_visits(cx, Level::Write)?;
    let principal = cx.principal();
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(internal)?;
    let found = deps
        .graph
        .resolve_one(&mut tx, principal, reference)
        .await
        .map_err(internal)?;
    let readable = matches!(
        found.state,
        ResolveState::Active | ResolveState::Archived | ResolveState::Merged
    ) && found.id.is_some();
    if !readable {
        return Err(ShellError::NotFound);
    }
    let canonical = match found.canonical_ref.unwrap_or_else(|| reference.clone()) {
        Ref::Key(k) => Ref::Key(KeyRef { anchor: None, ..k }),
        Ref::External(_) => {
            return Err(ShellError::Invalid(
                "an external reference is not recorded".to_owned(),
            ));
        }
    };
    let project = project_for(principal, found.project_id, &found.shared_project_ids);
    let user = principal.user_id.as_uuid();
    // One writer per person at a time, so two trims never wait on each other's rows.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('shell.visit:' || $1::text, 0))")
        .bind(user)
        .execute(&mut *tx)
        .await
        .map_err(internal)?;
    sqlx::query(
        "INSERT INTO shell.visit (user_id, ref, project_id, visited_at) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (user_id, ref) DO UPDATE SET project_id = EXCLUDED.project_id, \
         visited_at = GREATEST(shell.visit.visited_at, EXCLUDED.visited_at)",
    )
    .bind(user)
    .bind(canonical.to_string())
    .bind(project)
    .bind(cx.now())
    .execute(&mut *tx)
    .await
    .map_err(internal)?;
    sqlx::query(
        "DELETE FROM shell.visit WHERE user_id = $1 AND ref IN (\
             SELECT ref FROM shell.visit WHERE user_id = $1 \
             ORDER BY visited_at DESC, ref DESC OFFSET $2)",
    )
    .bind(user)
    .bind(KEEP)
    .execute(&mut *tx)
    .await
    .map_err(internal)?;
    tx.commit().await.map_err(internal)
}

/// Which visits `project` (`<slug or id>`, `all`, or absent) selects for the caller (ADR-0112
/// "Creating and listing"). While isolation is off for her nothing is narrowed, as in the other
/// lists.
async fn filter(deps: &ShellDeps, cx: &Ctx, project: Option<&str>) -> Result<Filter, ShellError> {
    let principal = cx.principal();
    if !principal.projects.is_scoped() {
        return Ok(Filter::Everything);
    }
    let choice = resolve_project_or_all(deps.projects.as_ref(), principal, project, MODULE, false)
        .await
        .map_err(from_projects)?;
    Ok(match (choice, &principal.projects) {
        (ProjectChoice::One(p), _) => Filter::Project(p.project.id.as_uuid()),
        (ProjectChoice::All, ProjectSet::List(ids)) => Filter::Reachable(ids.clone()),
        (ProjectChoice::All, _) => Filter::Everything,
    })
}

/// The caller's newest `limit` visits in `project`, newest first; with `prefix`, only those whose
/// ref has that key prefix.
///
/// # Errors
/// [`ShellError::Forbidden`] for a caller who may not list; the project resolver's refusals
/// (`NotFound`, `ProjectRequired`); otherwise a database failure.
pub(crate) async fn list(
    deps: &ShellDeps,
    cx: &Ctx,
    project: Option<&str>,
    prefix: Option<Prefix>,
    limit: u16,
) -> Result<Vec<VisitRow>, ShellError> {
    require_visits(cx, Level::Read)?;
    let filter = filter(deps, cx, project).await?;
    let (one, reachable): (Option<Uuid>, Option<Vec<Uuid>>) = match filter {
        Filter::Everything => (None, None),
        Filter::Project(id) => (Some(id), None),
        Filter::Reachable(ids) => (None, Some(ids)),
    };
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(internal)?;
    let rows: Vec<VisitRow> = sqlx::query_as(
        "SELECT ref, visited_at FROM shell.visit WHERE user_id = $1 \
         AND ($2::uuid IS NULL OR project_id = $2) \
         AND ($3::uuid[] IS NULL OR project_id IS NULL OR project_id = ANY($3)) \
         AND ($4::text IS NULL OR starts_with(ref, $4)) \
         ORDER BY visited_at DESC, ref DESC LIMIT $5",
    )
    .bind(cx.principal().user_id.as_uuid())
    .bind(one)
    .bind(reachable)
    // `N-` and not `N`, so that no longer prefix matches.
    .bind(prefix.map(|p| format!("{p}-")))
    .bind(i64::from(limit))
    .fetch_all(&mut *tx)
    .await
    .map_err(internal)?;
    tx.rollback().await.map_err(internal)?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wrapt_core::id::UserId;
    use wrapt_core::principal::PrincipalKind;

    #[test]
    fn a_key_ref_is_canonical_and_anything_else_is_refused() {
        let text = |r: &str| key_ref(r).map(|r| r.to_string());
        assert_eq!(text("t-205@01:40").as_deref(), Some("T-205"));
        assert_eq!(text(" L-3/run-42#b7f3 ").as_deref(), Some("L-3/run-42"));
        for bad in ["", "T-", "not a ref", "stripe:main:cus_1", "tx:thing"] {
            assert_eq!(key_ref(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_shared_entity_is_filed_under_a_project_the_viewer_reaches() {
        let (own, shared, other) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let viewer = |projects: ProjectSet| {
            Principal::new(
                UserId::from_uuid(Uuid::now_v7()),
                Role::Member,
                PrincipalKind::Session,
            )
            .with_projects(projects)
        };
        let member_of_own = viewer(ProjectSet::list([own, shared]));
        assert_eq!(project_for(&member_of_own, Some(own), &[shared]), Some(own));
        let member_of_shared = viewer(ProjectSet::list([shared]));
        assert_eq!(
            project_for(&member_of_shared, Some(own), &[other, shared]),
            Some(shared)
        );
        let neither = viewer(ProjectSet::list([other]));
        assert_eq!(project_for(&neither, Some(own), &[shared]), Some(own));
        let unscoped = viewer(ProjectSet::Unscoped);
        assert_eq!(project_for(&unscoped, Some(own), &[shared]), Some(own));
        assert_eq!(project_for(&unscoped, None, &[]), None);
    }
}
