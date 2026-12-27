//! The thread list: groups, filters and keyset pages (plan D20).

use sqlx::{Postgres, QueryBuilder, Row};
use uuid::Uuid;
use wrapt_core::{
    Ctx, FieldError,
    refs::{HumanKey, KeyRef, Prefix, Ref},
};
use wrapt_graph::{LinkDirection, ResolveState};
use wrapt_threads_api::{
    CountThreads, ListThreads, ThreadAgent, ThreadCounts, ThreadGroup, ThreadPage, ThreadsError,
};

use super::{Service, invalid, unavailable};
use crate::repo::{self, LIST_COLUMNS};
use crate::view;

/// The default and largest page.
const DEFAULT_LIMIT: u16 = 50;
const MAX_LIMIT: u16 = 200;

/// The cursor is the id of the last thread of the page: ids are UUIDv7, so they order by
/// creation, newest first.
fn parse_cursor(cursor: &str) -> Result<Uuid, ThreadsError> {
    cursor
        .strip_prefix("t_")
        .and_then(|id| Uuid::parse_str(id).ok())
        .ok_or_else(|| {
            ThreadsError::Invalid(vec![FieldError::new(
                "/cursor",
                "invalid_value",
                "The cursor is not valid.",
            )])
        })
}

/// Whether the text is a cursor this module issued.
pub(crate) fn cursor_is_valid(cursor: &str) -> bool {
    parse_cursor(cursor).is_ok()
}

fn escape_like(q: &str) -> String {
    q.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn parse_task(task: Option<&str>) -> Result<Option<i64>, ThreadsError> {
    task.map(|t| {
        t.parse::<HumanKey>()
            .ok()
            .filter(|k| k.prefix() == Prefix::new("T") && k.to_string() == t)
            .and_then(|k| i64::try_from(k.number()).ok())
            .ok_or_else(|| invalid("/task", "That is not a task key."))
    })
    .transpose()
}

impl Service {
    /// ` AND <the thread works on task T-number>`: the task is resolved for the viewer through the
    /// graph, then the link filter is the graph's own fragment. A task the viewer cannot read
    /// matches nothing.
    async fn push_task_filter(
        &self,
        tx: &mut wrapt_db::Tx,
        cx: &Ctx,
        q: &mut QueryBuilder<Postgres>,
        number: i64,
    ) -> Result<(), ThreadsError> {
        let reference = Ref::Key(KeyRef {
            key: HumanKey::new(
                Prefix::new("T"),
                u64::try_from(number).map_err(unavailable)?,
            )
            .map_err(unavailable)?,
            child: None,
            anchor: None,
        });
        let resolved = self
            .deps
            .graph
            .resolve_one(tx, cx.principal(), &reference)
            .await
            .map_err(unavailable)?;
        match (resolved.id, resolved.state) {
            (Some(target), ResolveState::Active | ResolveState::Archived) => {
                q.push(" AND ");
                wrapt_graph::sql::linked_to(
                    q,
                    self.deps.graph.registry(),
                    "t.id",
                    "works_on",
                    target,
                    LinkDirection::Out,
                )
                .map_err(unavailable)?;
            }
            _ => {
                q.push(" AND false");
            }
        }
        Ok(())
    }
}

/// ` AND <the thread is in project>`.
fn push_project(q: &mut QueryBuilder<Postgres>, project: Uuid) {
    q.push(" AND t.platform_project_id = ").push_bind(project);
}

/// ` AND <the thread's agent is one of agents>`; nothing for an empty include-list.
fn push_agents(q: &mut QueryBuilder<Postgres>, agents: &[ThreadAgent]) {
    if agents.is_empty() {
        return;
    }
    let names: Vec<&str> = agents.iter().map(|a| a.as_str()).collect();
    q.push(" AND t.agent = ANY(").push_bind(names).push(")");
}

impl Service {
    /// The visible threads by group, the caller's own and by agent (one query, the list's
    /// visibility and filters).
    pub(crate) async fn counts_for(
        &self,
        cx: &Ctx,
        query: CountThreads,
    ) -> Result<ThreadCounts, ThreadsError> {
        let task = parse_task(query.task.as_deref())?;
        let mut tx = self.begin(cx).await?;
        let project = self.project_filter(cx, query.project.as_deref()).await?;
        let mut q = QueryBuilder::<Postgres>::new(
            "SELECT count(*) FILTER (WHERE t.status NOT IN ('done', 'failed')) AS open, \
             count(*) FILTER (WHERE t.status IN ('done', 'failed')) AS finished, \
             count(*) FILTER (WHERE t.status IN ('running', 'provisioning', 'resuming')) AS running, \
             count(*) FILTER (WHERE t.owner_id = ",
        );
        q.push_bind(cx.principal().user_id.as_uuid());
        q.push(") AS mine");
        for (i, agent) in ThreadAgent::ALL.iter().enumerate() {
            q.push(", count(*) FILTER (WHERE t.agent = ")
                .push_bind(agent.as_str())
                .push(format!(") AS agent_{i}"));
        }
        q.push(" FROM threads.thread t WHERE t.deleted_at IS NULL AND ");
        repo::push_visible(&mut q, cx.principal(), "t")?;
        if let Some(project) = project {
            push_project(&mut q, project);
        }
        if let Some(owner) = query.owner {
            q.push(" AND t.owner_id = ").push_bind(owner.as_uuid());
        }
        push_agents(&mut q, &query.agent);
        if let Some(number) = task {
            self.push_task_filter(&mut tx, cx, &mut q, number).await?;
        }
        let row = q.build().fetch_one(&mut *tx).await.map_err(unavailable)?;
        let mut by_agent = std::collections::BTreeMap::new();
        for (i, agent) in ThreadAgent::ALL.iter().enumerate() {
            let n: i64 = row
                .try_get(format!("agent_{i}").as_str())
                .map_err(unavailable)?;
            by_agent.insert(agent.as_str().to_owned(), n);
        }
        Ok(ThreadCounts {
            open: row.try_get("open").map_err(unavailable)?,
            finished: row.try_get("finished").map_err(unavailable)?,
            running: row.try_get("running").map_err(unavailable)?,
            mine: row.try_get("mine").map_err(unavailable)?,
            by_agent,
        })
    }

    pub(crate) async fn list_for(
        &self,
        cx: &Ctx,
        query: ListThreads,
    ) -> Result<ThreadPage, ThreadsError> {
        let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
        if !(1..=MAX_LIMIT).contains(&limit) {
            return Err(invalid("/limit", "The limit is between 1 and 200."));
        }
        let after = query.cursor.as_deref().map(parse_cursor).transpose()?;
        let task = parse_task(query.task.as_deref())?;
        let mut tx = self.begin(cx).await?;
        let project = self.project_filter(cx, query.project.as_deref()).await?;
        let mut q = QueryBuilder::<Postgres>::new(format!(
            "SELECT {LIST_COLUMNS} FROM threads.thread t WHERE t.deleted_at IS NULL AND "
        ));
        repo::push_visible(&mut q, cx.principal(), "t")?;
        if let Some(project) = project {
            push_project(&mut q, project);
        }
        match query.group {
            Some(ThreadGroup::Open) => {
                q.push(" AND t.status NOT IN ('done', 'failed')");
            }
            Some(ThreadGroup::Finished) => {
                q.push(" AND t.status IN ('done', 'failed')");
            }
            None => {}
        }
        if let Some(owner) = query.owner {
            q.push(" AND t.owner_id = ").push_bind(owner.as_uuid());
        }
        push_agents(&mut q, &query.agent);
        if let Some(number) = task {
            self.push_task_filter(&mut tx, cx, &mut q, number).await?;
        }
        if let Some(text) = query.q.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            q.push(" AND t.title ILIKE ")
                .push_bind(format!("%{}%", escape_like(text)));
        }
        if let Some(after) = after {
            q.push(" AND t.id < ").push_bind(after);
        }
        q.push(" ORDER BY t.id DESC LIMIT ")
            .push_bind(i64::from(limit) + 1);
        let rows = q.build().fetch_all(&mut *tx).await.map_err(unavailable)?;
        let mut thread_rows = rows
            .iter()
            .map(repo::row_of)
            .collect::<Result<Vec<_>, _>>()
            .map_err(unavailable)?;
        let mut next_cursor = None;
        if thread_rows.len() > usize::from(limit) {
            thread_rows.truncate(usize::from(limit));
            next_cursor = thread_rows.last().map(|last| format!("t_{}", last.id));
        }
        let items = view::summaries(&mut tx, &self.deps, cx.principal(), &thread_rows).await?;
        Ok(ThreadPage { items, next_cursor })
    }
}
