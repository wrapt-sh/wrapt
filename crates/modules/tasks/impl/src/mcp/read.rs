//! Authorized Tasks reads, composing collection queries and measuring full tool results.

use std::collections::HashSet;

use serde::{Deserialize, de::DeserializeOwned};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;
use wrapt_core::{
    Ctx, ErrorCode,
    page::{Cursor, Limit, Page},
    query::{Filter, QueryRequest},
};
use wrapt_db::Tx;
use wrapt_graph::{LinkDirection, LinksQuery};
use wrapt_http::{
    ApiError,
    query::{QueryResult, dsl},
};
use wrapt_mcp_api::{ToolCall, ToolError, ToolOutput};
use wrapt_tasks_api::{CompletedWindow, TaskSummary, TasksError, TasksService};

use super::{Deps, args, shape};
use crate::{
    SCHEMA,
    query_defaults::{self, Options},
    service::Service,
};

fn parse<T: DeserializeOwned>(call: &ToolCall) -> Result<T, ToolError> {
    serde_json::from_value(call.args.clone()).map_err(|_| {
        ToolError::new(
            ErrorCode::ValidationFailed,
            "the arguments do not match the input schema",
        )
    })
}

fn query_error(error: &ApiError) -> ToolError {
    let problem = error.problem();
    ToolError::new(
        problem.code,
        problem
            .detail
            .as_deref()
            .unwrap_or("the Tasks query failed"),
    )
    .sanitized()
}

fn flat(result: QueryResult<TaskSummary>) -> Result<Page<TaskSummary>, ToolError> {
    match result {
        QueryResult::Page(page) => Ok(page),
        QueryResult::Grouped(_) => Err(shape::internal()),
    }
}

#[derive(Default, Deserialize)]
struct Layout {
    base_view: Option<String>,
    completed_window: Option<CompletedWindow>,
    include_suggested: Option<bool>,
}

async fn request(
    deps: &Deps,
    cx: &Ctx,
    input: args::Search,
) -> Result<(QueryRequest, Options, Vec<String>), ToolError> {
    let mut query = QueryRequest::default();
    let mut options = Options::default();
    if let Some(selector) = input.view {
        if let Some(view) = deps
            .service
            .task_views(cx)
            .map_err(|error| query_error(&error))?
            .into_iter()
            .find(|v| v.id == selector)
        {
            query = view.query;
            options.completed_window = view.layout.completed_window;
            options.include_suggested = view.layout.include_suggested;
        } else {
            let view = deps
                .views
                .read(cx, "tasks", &selector)
                .await?
                .ok_or_else(|| ToolError::new(ErrorCode::NotFound, "saved Tasks view not found"))?;
            query = view.query;
            let layout: Layout = serde_json::from_value(view.layout).map_err(|_| {
                ToolError::new(
                    ErrorCode::InvalidQuery,
                    "the saved Tasks view has invalid layout options",
                )
            })?;
            options.view = layout.base_view;
            options.completed_window = layout.completed_window.unwrap_or_default();
            options.include_suggested = layout.include_suggested.unwrap_or(false);
        }
    }
    // A saved view persisted before PJ8d may still name the removed Threads `project` field
    // (the SPA saved it with the old Project filter and grouping). Drop those at the loading
    // boundary; an explicit `q` or `filter` naming it still fails as an unknown field.
    drop_removed_project(&mut query);
    let (dsl_filter, dsl_text) = input
        .q
        .as_deref()
        .map(|q| dsl::parse(q, crate::fields::fields()))
        .transpose()?
        .unwrap_or_default();
    query.filter = query_defaults::and(
        query
            .filter
            .into_iter()
            .chain(dsl_filter)
            .chain(input.filter),
    );
    // The query runner's text is one literal substring. Keep the remaining independent
    // substrings as extra AND predicates, rather than concatenating them into one phrase.
    let texts: Vec<_> = query
        .text
        .take()
        .into_iter()
        .chain(dsl_text)
        .chain(input.text)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    query.text = texts.first().cloned();
    if let Some(sort) = input.sort {
        query.sort = sort;
    }
    query.group_by = None;
    query.include_total = false;
    let limit = input.limit.unwrap_or(20);
    if !(1..=100).contains(&limit) {
        return Err(ToolError::new(
            ErrorCode::ValidationFailed,
            "limit must be 1 to 100",
        ));
    }
    query.limit = Limit::new(limit)?;
    options.completed_window = input
        .completed_window
        .or(input.include_completed.map(|v| {
            if v {
                CompletedWindow::All
            } else {
                CompletedWindow::default()
            }
        }))
        .unwrap_or(options.completed_window);
    options.include_suggested = input.include_suggested.unwrap_or(options.include_suggested);
    let hash = cursor_hash(&query, &options, &texts)?;
    query.cursor = input
        .cursor
        .map(|raw| {
            raw.strip_prefix(&format!("s1.{hash}."))
                .filter(|s| !s.is_empty())
                .map(Cursor::new)
                .ok_or_else(shape::invalid_cursor)
        })
        .transpose()?;
    Ok((query, options, texts))
}

/// Whether a field name is the removed Threads project (PJ8d); the workspace project is scoped
/// by the caller's grant, never by a query field.
fn is_removed_project(field: &str) -> bool {
    field == "project"
}

/// Removes conditions, sort keys and the grouping on the removed `project` field from a persisted
/// saved-view query, keeping everything else.
fn drop_removed_project(query: &mut QueryRequest) {
    fn prune(filter: Filter) -> Option<Filter> {
        match filter {
            Filter::Condition(c) if is_removed_project(&c.field) => None,
            Filter::Condition(c) => Some(Filter::Condition(c)),
            Filter::And { and } => {
                let and: Vec<Filter> = and.into_iter().filter_map(prune).collect();
                (!and.is_empty()).then_some(Filter::And { and })
            }
            Filter::Or { or } => {
                let or: Vec<Filter> = or.into_iter().filter_map(prune).collect();
                (!or.is_empty()).then_some(Filter::Or { or })
            }
        }
    }
    query.filter = query.filter.take().and_then(prune);
    query.sort.retain(|key| !is_removed_project(&key.field));
    if query
        .group_by
        .as_ref()
        .is_some_and(|g| is_removed_project(&g.field))
    {
        query.group_by = None;
    }
}

fn cursor_hash(
    query: &QueryRequest,
    options: &Options,
    texts: &[String],
) -> Result<String, ToolError> {
    let value = json!({"filter":query.filter,"text":texts,"sort":query.sort,
        "view":options.view,"completed_window":options.completed_window,"include_suggested":options.include_suggested});
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&value).map_err(|_| shape::internal())?)
    ))
}

/// Adds independent text terms with the same literal ILIKE semantics as the collection
/// runner. Only ids from its authorized page are candidates; recheck visibility here too.
async fn matches_texts(
    service: &Service,
    cx: &Ctx,
    items: &[TaskSummary],
    texts: &[String],
) -> Result<HashSet<Uuid>, ToolError> {
    let ids: Vec<_> = items.iter().map(|t| t.id.as_uuid()).collect();
    if texts.len() <= 1 || ids.is_empty() {
        return Ok(ids.into_iter().collect());
    }
    // fence-ok: a read of text filters.
    let mut tx = Tx::begin(&service.deps.db, SCHEMA, cx).await?;
    let mut sql = QueryBuilder::<Postgres>::new("SELECT t.id FROM tasks.task t WHERE t.id=ANY(");
    sql.push_bind(ids)
        .push("::uuid[]) AND t.deleted_at IS NULL AND ");
    crate::repo::visible(&mut sql, cx.principal(), "t")?;
    for text in &texts[1..] {
        let pattern = format!(
            "%{}%",
            text.replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        );
        sql.push(" AND (t.title ILIKE ")
            .push_bind(pattern.clone())
            .push(" ESCAPE '\\' OR t.description_md ILIKE ")
            .push_bind(pattern)
            .push(" ESCAPE '\\')");
    }
    let matches: Vec<Uuid> = sql
        .build_query_scalar()
        .fetch_all(&mut *tx)
        .await
        .map_err(wrapt_db::DbError::from)?;
    tx.rollback().await?;
    Ok(matches.into_iter().collect())
}

pub(super) async fn search(deps: &Deps, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let input: args::Search = parse(&call)?;
    let project = input.project.clone();
    let (mut query, options, texts) = request(deps, &call.cx, input).await?;
    let hash = cursor_hash(&query, &options, &texts)?;
    loop {
        let page = flat(
            deps.service
                .list_tasks(&call.cx, query.clone(), options.clone(), project.as_deref())
                .await
                .map_err(|error| query_error(&error))?,
        )?;
        let matches = matches_texts(&deps.service, &call.cx, &page.items, &texts).await?;
        let shown: Vec<&TaskSummary> = page
            .items
            .iter()
            .filter(|task| matches.contains(&task.id.as_uuid()))
            .collect();
        let names = shape::names(
            deps.service.deps.people.as_ref(),
            deps.service.deps.clock.clone(),
            shown.iter().filter_map(|task| task.assignee_id),
        )
        .await?;
        let items: Vec<_> = shown.iter().map(|task| shape::row(&names, task)).collect();
        let next = page
            .next_cursor
            .map(|c| format!("s1.{hash}.{}", c.as_str()));
        let value = json!({"items":items,"truncated":next.is_some(),"next_cursor":next});
        if shape::chars(&value)? <= shape::BUDGET {
            return Ok(ToolOutput::ok(value));
        }
        // Re-run from the same start with a smaller limit. The query runner then makes
        // the cursor from exactly the last row retained, including non-default sorts.
        if query.limit.get() == 1 {
            return Err(shape::too_large());
        }
        query.limit = Limit::new(u32::from(query.limit.get() / 2))?;
    }
}

/// The sub-tasks of `key`. They are in its project, and the tool has no argument for one: so it
/// asks in every project the caller reaches, which also works for a caller of several.
async fn children(
    service: &Service,
    cx: &Ctx,
    key: &str,
) -> Result<Vec<serde_json::Value>, ToolError> {
    let mut query = QueryRequest {
        filter: Some(query_defaults::condition(
            "parent",
            wrapt_core::query::Op::Eq,
            wrapt_core::query::Value::String(key.to_owned()),
        )),
        limit: Limit::new(200)?,
        ..QueryRequest::default()
    };
    let options = Options {
        completed_window: CompletedWindow::All,
        include_suggested: true,
        view: None,
    };
    let mut items = Vec::new();
    loop {
        let page = flat(
            service
                .list_tasks(cx, query.clone(), options.clone(), Some("all"))
                .await
                .map_err(|error| query_error(&error))?,
        )?;
        items.extend(
            page.items
                .into_iter()
                .map(|c| json!({"key":c.key,"title":c.title,"status":c.status})),
        );
        let Some(next) = page.next_cursor else {
            break;
        };
        query.cursor = Some(next);
    }
    Ok(items)
}

pub(super) async fn get(service: &Service, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let input: args::Get = parse(&call)?;
    let task = service.get(&call.cx, &input.key).await?;
    let mut value = shape::task(service.deps.people.as_ref(), &task).await?;
    value["sub_tasks"] = json!(children(service, &call.cx, &task.key).await?);
    let (relations, _) = service
        .relations_list(&call.cx, &task.key)
        .await
        .map_err(TasksError::from)?;
    value["relations"] = serde_json::to_value(relations).map_err(|_| shape::internal())?;
    let (code_links, _) = service
        .code_links_list(&call.cx, &task.key)
        .await
        .map_err(TasksError::from)?;
    let (rows, more) = shape::code_links(&code_links)?;
    value["code_links"] = json!(rows);
    value["code_links_truncated"] = json!(more);
    // fence-ok: a read of links.
    let mut tx = Tx::begin(&service.deps.db, SCHEMA, &call.cx).await?;
    let links = service
        .deps
        .graph
        .links(
            &mut tx,
            call.cx.principal(),
            task.id.as_uuid(),
            &LinksQuery {
                limit: 50,
                ..LinksQuery::default()
            },
        )
        .await?;
    let mut query = LinksQuery {
        kind: Some("attached".into()),
        prefix: Some(wrapt_core::refs::Prefix::new("N")),
        direction: LinkDirection::Both,
        limit: 200,
        ..LinksQuery::default()
    };
    let mut notes = Vec::new();
    loop {
        let page = service
            .deps
            .graph
            .links(&mut tx, call.cx.principal(), task.id.as_uuid(), &query)
            .await?;
        notes.extend(
            page.items
                .into_iter()
                .map(|n| json!({"key":n.other.canonical_ref.to_string(),"title":n.other.title})),
        );
        let Some(next) = page.next else {
            break;
        };
        query.after = Some(next);
    }
    tx.rollback().await?;
    value["links"] = json!(links.items.iter().map(shape::link).collect::<Vec<_>>());
    value["attached_notes"] = json!(notes);
    value["truncated"] = json!(links.next.is_some());
    Ok(ToolOutput::ok(shape::description(
        value,
        &task,
        input.description_cursor.as_deref(),
    )?))
}

pub(super) async fn branch(service: &Service, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let input: args::Branch = parse(&call)?;
    let task = service.get(&call.cx, &input.key).await?;
    Ok(ToolOutput::ok(
        json!({"key":task.key,"branch":crate::branch::branch_name(&task.key,&task.title)}),
    ))
}
