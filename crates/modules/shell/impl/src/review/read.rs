//! Current-target visibility in the content statement; bounded, filter-bound keyset reads.
use super::repo::Row;
use crate::{ShellDeps, inbox::internal};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;
use wrapt_authz::{
    ModuleTerm, ProjectScope, ProjectTerm, Visible, module_readable,
    visibility_predicate_in_project,
};
use wrapt_core::principal::Principal;
use wrapt_core::refs::{HumanKey, Ref};
use wrapt_core::time::Timestamp;
use wrapt_core::{Ctx, ErrorCode, HasErrorCode};
use wrapt_db::Tx;
use wrapt_shell_api::{Proposal, ProposalState, ShellError};

#[derive(Debug, thiserror::Error)]
pub(crate) enum ReadError {
    #[error(transparent)]
    Shell(#[from] ShellError),
    #[error("the cursor is not valid")]
    BadCursor,
    #[error("the cursor belongs to other filters")]
    CursorMismatch,
}
impl HasErrorCode for ReadError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::Shell(e) => e.error_code(),
            Self::BadCursor => ErrorCode::InvalidQuery,
            Self::CursorMismatch => ErrorCode::CursorMismatch,
        }
    }
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Filters {
    pub state: Option<ProposalState>,
    pub source: Option<String>,
    pub kind: Option<String>,
    pub target: Option<String>,
    pub reviewer_me: bool,
    pub test: bool,
}
#[derive(Serialize, Deserialize)]
struct Cursor {
    filters: Filters,
    at: Timestamp,
    id: Uuid,
}
pub(crate) struct Page {
    pub rows: Vec<Row>,
    pub next: Option<String>,
}
pub(crate) fn require_read(p: &Principal) -> Result<(), ShellError> {
    let agent_without_scopes = (p.kind == wrapt_core::principal::PrincipalKind::Agent
        || p.agent.is_some()
        || p.plugin_id.is_some())
        && p.scopes.is_none();
    if !agent_without_scopes && module_readable(p, "review") {
        Ok(())
    } else {
        Err(ShellError::Forbidden)
    }
}

/// The copied PC ACL never authorizes content about an existing target. A proposal with a target
/// is as visible as the target, project included (the graph predicate carries the target's
/// current project); one with none (a creation not yet applied) is visible in its own
/// `project_id` (ADR-0112, Projects FU2). For an unscoped principal (isolation off) the
/// statement is the one the shell always issued.
pub(crate) fn push_visible(
    qb: &mut QueryBuilder<Postgres>,
    p: &Principal,
) -> Result<(), ShellError> {
    qb.push("(CASE WHEN p.target_id IS NOT NULL THEN ");
    wrapt_graph::sql::push_readable(qb, p, "p.target_id").map_err(internal)?;
    qb.push(" ELSE ");
    wrapt_db::fragment::push(
        qb,
        &visibility_predicate_in_project(
            p,
            "p",
            Visible::Content,
            ModuleTerm::Column("target_module"),
            ProjectTerm::own("project_id", ProjectScope::PerProject),
        )
        .map_err(internal)?,
    );
    qb.push(" END)");
    Ok(())
}
/// Every `Row` column the list decode, `present` and the redaction projection need. The wide
/// values (`payload`, `submitted`, `edits`, `validated`, `guards`) are never read for a list item,
/// so they are decoded from small placeholders of the same type: `'null'::jsonb` for the two
/// non-optional ones, SQL NULL for the optional ones. The detail path keeps `p.*`.
const LIST_COLUMNS: &str = "p.id, p.number, p.kind, p.class, p.target_ref, p.target_id, \
    p.target_module, p.base_version, 'null'::jsonb AS payload, p.rationale_md, p.sources, \
    p.confidence, p.source_ref, p.source_id, p.proposer, p.created_by, 'null'::jsonb AS submitted, \
    p.idempotency_key, p.state, p.decided_by, p.decision, NULL::jsonb AS guards, p.policy_outcome, \
    p.test, p.reviewers, p.applied, p.error, p.stale_at, p.expires_at, p.visibility, \
    p.acl_principals, p.data_class, p.version, p.created_at, p.updated_at, p.fields, \
    p.field_classes, NULL::jsonb AS edits, NULL::jsonb AS validated, p.op, p.op_actor, p.attempt, \
    p.op_attempts, p.last_attempt_at, p.project_id";
fn select(details: bool) -> QueryBuilder<Postgres> {
    let columns = if details { "p.*" } else { LIST_COLUMNS };
    let history = if details {
        ", (SELECT coalesce(jsonb_agg(jsonb_build_object('seq',t.seq,'from',t.from_state,'to',t.to_state,'actor',t.actor,'at',t.at,'note',t.note) ORDER BY t.seq),'[]'::jsonb) FROM shell.proposal_transition t WHERE t.proposal_id=p.id) AS history"
    } else {
        ""
    };
    QueryBuilder::new(format!(
        "SELECT {columns}{history} FROM shell.proposal p WHERE "
    ))
}
fn push_key(qb: &mut QueryBuilder<Postgres>, key: &str) -> Result<(), ShellError> {
    if let Ok(id) = key.parse::<Uuid>() {
        qb.push("p.id = ").push_bind(id);
    } else if let Ok(key) = key.parse::<HumanKey>() {
        if key.prefix() != wrapt_core::refs::Prefix::new("PC") {
            return Err(ShellError::NotFound);
        }
        qb.push("p.number = ")
            .push_bind(i64::try_from(key.number()).map_err(|_| ShellError::NotFound)?);
    } else {
        return Err(ShellError::NotFound);
    }
    Ok(())
}
pub(crate) async fn row(
    tx: &mut Tx,
    p: &Principal,
    key: &str,
    lock: bool,
) -> Result<Row, ShellError> {
    require_read(p)?;
    let mut qb = select(true);
    push_key(&mut qb, key)?;
    qb.push(" AND ");
    push_visible(&mut qb, p)?;
    if lock {
        qb.push(" FOR UPDATE OF p");
    }
    qb.build_query_as()
        .fetch_optional(&mut **tx)
        .await
        .map_err(internal)?
        .ok_or(ShellError::NotFound)
}

pub(crate) async fn present(
    deps: &ShellDeps,
    cx: &Ctx,
    row: &Row,
    details: bool,
) -> Result<Proposal, ShellError> {
    let mut p = row.proposal()?;
    if details {
        p.diff = if let Some(handler) = deps.registry.apply_handler(&row.kind) {
            Some(
                handler
                    .render_diff(cx, &row.view()?)
                    .await
                    .map_err(super::apply_error)?,
            )
        } else {
            None
        };
        p.transitions = Some(
            serde_json::from_value(row.history.clone().unwrap_or_else(|| serde_json::json!([])))
                .map_err(internal)?,
        );
    }
    Ok(super::project::project(
        p,
        wrapt_authz::effective_classes(cx.principal()),
        &row.classes()?,
    ))
}
pub(crate) async fn get(
    deps: &ShellDeps,
    cx: &Ctx,
    key: &str,
) -> Result<(Proposal, Option<Uuid>), ShellError> {
    require_read(cx.principal())?;
    let mut tx = Tx::begin(&deps.db, crate::SCHEMA, cx)
        .await
        .map_err(internal)?;
    let row = row(&mut tx, cx.principal(), key, false).await?;
    tx.rollback().await.map_err(internal)?;
    Ok((present(deps, cx, &row, true).await?, row.target_id))
}
pub(crate) async fn list(
    deps: &ShellDeps,
    cx: &Ctx,
    filters: &Filters,
    cursor: Option<&str>,
    limit: u16,
) -> Result<Page, ReadError> {
    require_read(cx.principal())?;
    if !(1..=200).contains(&limit) {
        return Err(ReadError::BadCursor);
    }
    let after = cursor
        .map(|s| {
            let bytes = URL_SAFE_NO_PAD
                .decode(s)
                .map_err(|_| ReadError::BadCursor)?;
            let c: Cursor = serde_json::from_slice(&bytes).map_err(|_| ReadError::BadCursor)?;
            if &c.filters != filters {
                return Err(ReadError::CursorMismatch);
            }
            Ok(c)
        })
        .transpose()?;
    let mut tx = Tx::begin(&deps.db, crate::SCHEMA, cx)
        .await
        .map_err(internal)?;
    let target = match &filters.target {
        Some(r) => {
            let r: Ref = r.parse().map_err(|_| ReadError::BadCursor)?;
            deps.graph
                .resolve_one(&mut tx, cx.principal(), &r)
                .await
                .map_err(internal)?
                .id
        }
        None => None,
    };
    let mut qb = select(false);
    push_visible(&mut qb, cx.principal())?;
    qb.push(" AND p.test = ").push_bind(filters.test);
    if filters.test && filters.source.is_none() {
        qb.push(" AND false");
    }
    if let Some(s) = &filters.state {
        qb.push(" AND p.state = ").push_bind(s.as_str());
    }
    if let Some(s) = &filters.source {
        qb.push(" AND p.source_ref = ").push_bind(s.clone());
    }
    if let Some(s) = &filters.kind {
        qb.push(" AND p.kind = ").push_bind(s.clone());
    }
    if filters.target.is_some() {
        qb.push(" AND p.target_id = ").push_bind(target);
    }
    if filters.reviewer_me {
        qb.push(" AND ")
            .push_bind(cx.actor().user_id().as_uuid())
            .push(" = ANY(p.reviewers)");
    }
    if let Some(c) = after {
        qb.push(" AND (p.created_at,p.id) < (")
            .push_bind(c.at)
            .push(",")
            .push_bind(c.id)
            .push(")");
    }
    qb.push(" ORDER BY p.created_at DESC,p.id DESC LIMIT ")
        .push_bind(i64::from(limit) + 1);
    let mut rows: Vec<Row> = qb
        .build_query_as()
        .fetch_all(&mut *tx)
        .await
        .map_err(internal)?;
    tx.rollback().await.map_err(internal)?;
    let more = rows.len() > usize::from(limit);
    rows.truncate(usize::from(limit));
    let next = if more {
        rows.last()
            .map(|row| {
                serde_json::to_vec(&Cursor {
                    filters: filters.clone(),
                    at: row.created_at,
                    id: row.id,
                })
                .map(|v| URL_SAFE_NO_PAD.encode(v))
                .map_err(internal)
            })
            .transpose()?
    } else {
        None
    };
    Ok(Page { rows, next })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn the_list_selects_no_star_and_no_wide_column_values() {
        let list = select(false).sql().as_str().to_owned();
        assert!(!list.contains("p.*"), "{list}");
        for wide in [
            "p.payload",
            "p.submitted",
            "p.edits",
            "p.validated",
            "p.guards",
        ] {
            assert!(!list.contains(wide), "{wide}: {list}");
        }
        for needed in [
            "p.field_classes",
            "p.sources",
            "p.rationale_md",
            "p.policy_outcome",
        ] {
            assert!(list.contains(needed), "{needed}: {list}");
        }
        let detail = select(true).sql().as_str().to_owned();
        assert!(
            detail.contains("p.*") && detail.contains("AS history"),
            "{detail}"
        );
    }
    use wrapt_authz::visibility_predicate;
    use wrapt_core::id::UserId;
    use wrapt_core::principal::{PrincipalKind, ProjectSet, Role};

    fn principal(projects: ProjectSet) -> Principal {
        Principal::new(
            UserId::from_uuid(Uuid::from_u128(1)),
            Role::Member,
            PrincipalKind::Session,
        )
        .with_projects(projects)
    }

    /// The statement the shell issued before projects (ADR-0112): no project term anywhere.
    fn legacy(p: &Principal) -> String {
        let mut qb = QueryBuilder::<Postgres>::new("");
        qb.push("(CASE WHEN p.target_id IS NOT NULL THEN ");
        wrapt_graph::sql::push_readable(&mut qb, p, "p.target_id").unwrap();
        qb.push(" ELSE ");
        wrapt_db::fragment::push(
            &mut qb,
            &visibility_predicate(
                p,
                "p",
                Visible::Content,
                ModuleTerm::Column("target_module"),
            )
            .unwrap(),
        );
        qb.push(" END)");
        qb.sql().as_str().to_owned()
    }

    fn current(p: &Principal) -> String {
        let mut qb = QueryBuilder::<Postgres>::new("");
        push_visible(&mut qb, p).unwrap();
        qb.sql().as_str().to_owned()
    }

    #[test]
    fn an_unscoped_principal_gets_the_statement_the_shell_always_issued() {
        let p = principal(ProjectSet::Unscoped);
        assert_eq!(current(&p), legacy(&p));
    }

    #[test]
    fn a_scoped_principal_gets_the_project_term_on_targetless_rows_only() {
        let p = principal(ProjectSet::list([Uuid::from_u128(7)]));
        let sql = current(&p);
        assert_ne!(sql, legacy(&p));
        assert!(sql.contains("p.project_id"), "{sql}");
        // the target arm is the graph's: no proposal column in it
        let (target_arm, own_arm) = sql.split_once(" ELSE ").unwrap();
        assert!(!target_arm.contains("p.project_id"), "{target_arm}");
        assert!(own_arm.contains("p.project_id"), "{own_arm}");
    }
}
