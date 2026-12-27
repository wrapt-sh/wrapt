//! Collection reads use the platform query runner; only the summary projection belongs here.
use super::Service;
use crate::repo;
use crate::{
    SCHEMA,
    fields::{SUMMARY_COLUMNS, fields},
    query_defaults::{self, Options},
};
use sqlx::{Postgres, QueryBuilder, Row, postgres::PgRow};
use std::collections::HashMap;
use uuid::Uuid;
use wrapt_core::principal::Principal;
use wrapt_core::{
    Ctx,
    id::UserId,
    query::{Filter, QueryRequest, Value},
};
use wrapt_db::DbError;
use wrapt_db::Tx;
use wrapt_http::{
    ApiError,
    query::{self, QueryResult, RunInputs, RunOptions, RunProject},
};
use wrapt_tasks_api::{ChildCounts, Priority, TaskId, TaskSummary};

fn summary(row: &PgRow) -> Result<TaskSummary, sqlx::Error> {
    Ok(TaskSummary {
        id: TaskId::from_uuid(row.try_get("id")?),
        key: format!("T-{}", row.try_get::<i64, _>("number")?),
        title: row.try_get("title")?,
        status: row
            .try_get::<String, _>("status")?
            .parse()
            .map_err(|e| sqlx::Error::Decode(Box::new(e)))?,
        priority: Priority::from_i64(row.try_get("priority")?)
            .ok_or_else(|| sqlx::Error::Decode("unknown Tasks priority".into()))?,
        visibility: row
            .try_get::<String, _>("visibility")?
            .parse()
            .map_err(|e| sqlx::Error::Decode(Box::new(e)))?,
        assignee_id: row
            .try_get::<Option<uuid::Uuid>, _>("assignee_id")?
            .map(UserId::from_uuid),
        project: row
            .try_get::<Option<uuid::Uuid>, _>("platform_project_id")?
            .map(|id| wrapt_tasks_api::ProjectRef {
                id,
                slug: String::new(),
                name: String::new(),
            }),
        type_key: row.try_get("type_key")?,
        labels: Vec::new(),
        due_date: row.try_get("due_date")?,
        parent: None,
        rank: row.try_get("rank")?,
        children: ChildCounts { total: 0, done: 0 },
        blocked: false,
        updated_at: row.try_get("updated_at")?,
        version: row.try_get("version")?,
    })
}
/// Whether the query reads a local date: a relative value in the defaults or in any filter, or
/// the due buckets (`group_by: due`, which compare against local `today`). Any other query is the
/// same in every zone.
fn uses_local_date(request: &QueryRequest, base_filter: Option<&Filter>) -> bool {
    fn relative(filter: &Filter) -> bool {
        match filter {
            Filter::Condition(c) => matches!(c.value, Value::Relative { .. }),
            Filter::And { and: children } | Filter::Or { or: children } => {
                children.iter().any(relative)
            }
        }
    }
    request.filter.iter().chain(base_filter).any(relative)
        || request
            .group_by
            .as_ref()
            .is_some_and(|group| group.field == "due")
}

impl Service {
    /// Built-ins are read-class metadata and honor the module gate.
    pub(crate) fn task_views(
        &self,
        cx: &Ctx,
    ) -> Result<Vec<wrapt_tasks_api::BuiltInView>, ApiError> {
        self.module_access(cx, wrapt_authz::Action::Read)
            .map_err(crate::http::problem)?;
        Ok(crate::views::built_ins())
    }
    /// Reads a page or board under the viewer's visibility and lifecycle predicates.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn list_tasks(
        &self,
        cx: &Ctx,
        request: QueryRequest,
        options: Options,
        project: Option<&str>,
    ) -> Result<QueryResult<TaskSummary>, ApiError> {
        self.enabled(cx).map_err(crate::http::problem)?;
        // `project`: one named project (a member's own, or any for an admin), `all` or absent for
        // every project the predicate lets the caller see. While rows may have no project, the
        // first project also matches them.
        let only = self
            .list_project(cx, project)
            .await
            .map_err(crate::http::problem)?
            .map(|id| (id, id == wrapt_projects_api::DEFAULT_PROJECT_ID));
        let (request, base_filter) = query_defaults::apply(request, &options)?;
        // The viewer's zone costs a lookup, so it is resolved only when the query, after the
        // defaults, uses a local date.
        let zone = if uses_local_date(&request, base_filter.as_ref()) {
            let name = self
                .deps
                .zones
                .time_zone(cx.principal().user_id)
                .await
                .map_err(|error| crate::http::problem(super::unavailable(error)))?;
            Some(jiff::tz::TimeZone::get(&name).unwrap_or(jiff::tz::TimeZone::UTC))
        } else {
            None
        };
        // fence-ok: a query is a read.
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await?;
        let mut result = query::run_in_project(
            &mut tx,
            &self.deps.graph,
            fields(),
            &request,
            &RunInputs {
                principal: cx.principal(),
                me: cx.principal().user_id,
                now: cx.now(),
            },
            RunOptions {
                zone: zone.as_ref(),
                base_filter: base_filter.as_ref(),
            },
            RunProject {
                term: repo::PROJECT_TERM,
                only,
            },
            SUMMARY_COLUMNS,
            summary,
        )
        .await?;
        enrich(&mut tx, cx.principal(), &mut result).await?;
        tx.rollback().await?;
        let ids: Vec<Uuid> = match &result {
            QueryResult::Page(p) => p
                .items
                .iter()
                .filter_map(|i| i.project.as_ref())
                .map(|r| r.id)
                .collect(),
            QueryResult::Grouped(p) => p
                .groups
                .iter()
                .flat_map(|g| g.items.iter())
                .filter_map(|i| i.project.as_ref())
                .map(|r| r.id)
                .collect(),
        };
        let names = self
            .project_names(&ids)
            .await
            .map_err(crate::http::problem)?;
        let items: Vec<&mut TaskSummary> = match &mut result {
            QueryResult::Page(p) => p.items.iter_mut().collect(),
            QueryResult::Grouped(p) => p
                .groups
                .iter_mut()
                .flat_map(|g| g.items.iter_mut())
                .collect(),
        };
        for item in items {
            if let Some(id) = item.project.as_ref().map(|r| r.id) {
                item.project = names.get(&id).cloned();
            }
        }
        Ok(result)
    }
}

/// One statement for every returned id, including all board columns. Each related task has
/// its own Content predicate, and deleted tasks cannot contribute a parent, child or blocker.
async fn enrich(
    tx: &mut Tx,
    principal: &Principal,
    result: &mut QueryResult<TaskSummary>,
) -> Result<(), ApiError> {
    let items: Vec<&mut TaskSummary> = match result {
        QueryResult::Page(p) => p.items.iter_mut().collect(),
        QueryResult::Grouped(p) => p
            .groups
            .iter_mut()
            .flat_map(|g| g.items.iter_mut())
            .collect(),
    };
    let ids: Vec<Uuid> = items.iter().map(|i| i.id.as_uuid()).collect();
    if ids.is_empty() {
        return Ok(());
    }
    let mut q = QueryBuilder::<Postgres>::new(
        "SELECT t.id, 'T-' || p.number AS parent_key, counts.total, counts.done, ",
    );
    q.push("COALESCE((SELECT jsonb_agg(jsonb_build_object('id',l.id,'name',l.name,'color',l.color) ORDER BY lower(l.name),l.id) FROM tasks.task_label tl JOIN tasks.label l ON l.id=tl.label_id WHERE tl.task_id=t.id),'[]'::jsonb) AS labels, ");
    q.push(crate::fields::blocked_sql());
    repo::visible(&mut q, principal, "b")?;
    q.push(") AS blocked FROM tasks.task t LEFT JOIN tasks.task p ON p.id=t.parent_id AND p.deleted_at IS NULL AND ");
    repo::visible(&mut q, principal, "p")?;
    q.push(" LEFT JOIN LATERAL (SELECT count(*) AS total, count(*) FILTER (WHERE c.status='done') AS done FROM tasks.task c WHERE c.parent_id=t.id AND c.deleted_at IS NULL AND ");
    repo::visible(&mut q, principal, "c")?;
    q.push(") counts ON TRUE WHERE t.id=ANY(")
        .push_bind(ids)
        .push("::uuid[]) AND t.deleted_at IS NULL AND ");
    repo::visible(&mut q, principal, "t")?;
    let rows = q
        .build()
        .fetch_all(&mut **tx)
        .await
        .map_err(DbError::from)?;
    let extra: HashMap<Uuid, PgRow> = rows
        .into_iter()
        .map(|r| r.try_get("id").map(|id| (id, r)))
        .collect::<Result<_, _>>()
        .map_err(DbError::from)?;
    for item in items {
        if let Some(row) = extra.get(&item.id.as_uuid()) {
            item.parent = row.try_get("parent_key").map_err(DbError::from)?;
            item.blocked = row.try_get("blocked").map_err(DbError::from)?;
            let count = |name| -> Result<u32, ApiError> {
                u32::try_from(row.try_get::<i64, _>(name).map_err(DbError::from)?)
                    .map_err(|_| ApiError::from_code(wrapt_core::ErrorCode::Internal))
            };
            item.children = ChildCounts {
                total: count("total")?,
                done: count("done")?,
            };
            item.labels = serde_json::from_value(row.try_get("labels").map_err(DbError::from)?)
                .map_err(|_| ApiError::from_code(wrapt_core::ErrorCode::Internal))?;
        }
    }
    Ok(())
}
