//! Read-class Tasks queries, with a strict superset of the platform QueryRequest wire body.
use crate::{fields::fields, query_defaults::Options, service::Service};
use axum::extract::{FromRequest, FromRequestParts, Query, Request, State};
use axum::http::request::Parts;
use serde::Deserialize;
use utoipa::ToSchema;
use utoipa_axum::routes;
use wrapt_core::{
    ErrorCode, Problem,
    page::{Cursor, Limit},
    query::{Filter, GroupBy, QueryRequest, SortKey},
};
use wrapt_http::{ApiError, ApiRouter, Ctx, Json, ListQuery, query::QueryResult};
use wrapt_tasks_api::{CompletedWindow, TaskSummary};

/// The canonical query members followed by Tasks' view/default options.
#[derive(Debug, Default, Deserialize, ToSchema, garde::Validate)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct TasksQueryBody {
    /// Filter AST.
    #[garde(skip)]
    filter: Option<Filter>,
    /// Free-text search over title and description.
    #[garde(skip)]
    text: Option<String>,
    /// Sort keys; defaults to priority_rank, rank.
    #[garde(skip)]
    sort: Vec<SortKey>,
    /// Board grouping and per-column continuation.
    #[garde(skip)]
    group_by: Option<GroupBy>,
    /// Page size, 1 to 200.
    #[garde(skip)]
    limit: Limit,
    /// Continuation from the preceding page or column.
    #[garde(skip)]
    cursor: Option<Cursor>,
    /// Include the total, capped at 10,000; unavailable with grouping.
    #[garde(skip)]
    include_total: bool,
    /// Age window for closed tasks; explicit filters override it.
    #[garde(skip)]
    completed_window: CompletedWindow,
    /// Include suggestions in addition to the filter.
    #[garde(skip)]
    include_suggested: bool,
    /// Built-in view id whose filter is ANDed with the client's filter.
    #[garde(skip)]
    view: Option<String>,
}
fn invalid() -> ApiError {
    ApiError::from_code(ErrorCode::InvalidQuery)
        .with_detail("The Tasks query contains unknown members or invalid values.")
}
impl<S: Send + Sync> FromRequest<S> for TasksQueryBody {
    type Rejection = ApiError;
    async fn from_request(req: Request, state: &S) -> Result<Self, ApiError> {
        let Json(body) = Json::<Self>::from_request(req, state)
            .await
            .map_err(query_body_error)?;
        Ok(body)
    }
}

/// Keep the platform's body reader, limits, problem pointers and unknown-field diagnostics.
/// As QueryBody does, only query-data errors become invalid_query; malformed JSON and an
/// unknown top-level member retain their ordinary platform codes.
fn query_body_error(error: ApiError) -> ApiError {
    let p = error.problem();
    let data_error = match p.code {
        ErrorCode::MalformedRequest => p
            .errors
            .iter()
            .any(|field| matches!(field.code.as_str(), "invalid_value" | "missing_field")),
        ErrorCode::UnknownField => p
            .errors
            .iter()
            .any(|field| field.pointer.trim_start_matches('/').contains('/')),
        _ => false,
    };
    if !data_error {
        return error;
    }
    let problem = Problem::new(ErrorCode::InvalidQuery)
        .detail(
            p.detail
                .clone()
                .unwrap_or_else(|| "The Tasks query contains invalid values.".into()),
        )
        .errors(p.errors.clone());
    p.extensions()
        .iter()
        .fold(ApiError::new(problem), |error, (key, value)| {
            error.with_extension(key.clone(), value.clone())
        })
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ListParams {
    q: Option<String>,
    sort: Option<String>,
    limit: Limit,
    cursor: Option<Cursor>,
    include_total: bool,
    completed_window: CompletedWindow,
    include_suggested: bool,
    view: Option<String>,
    /// Read by `ProjectParam`; named here so the strict list parameters accept it.
    #[allow(dead_code)]
    project: Option<String>,
}
struct TasksList(ListQuery, Options);
impl<S: Send + Sync> FromRequestParts<S> for TasksList {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        let Query(p) = Query::<ListParams>::from_request_parts(parts, state)
            .await
            .map_err(|_| invalid())?;
        if p.cursor.as_ref().is_some_and(|c| c.as_str().is_empty()) {
            return Err(invalid());
        }
        let request = QueryRequest {
            sort: SortKey::parse_list(p.sort.as_deref().unwrap_or(""))?,
            limit: p.limit,
            cursor: p.cursor,
            include_total: p.include_total,
            ..QueryRequest::default()
        };
        Ok(Self(
            ListQuery { q: p.q, request },
            Options {
                completed_window: p.completed_window,
                include_suggested: p.include_suggested,
                view: p.view,
            },
        ))
    }
}

/// Runs a structured query; read class bypasses idempotency, including for agents.
#[utoipa::path(post,path="/tasks:query",operation_id="tasks_query",tag="tasks",request_body=TasksQueryBody,
    params(("project"=Option<String>,Query,description="Workspace project, slug or id, or `all`; absent lists every project the caller can see.")),
    responses((status=200,description="A page of Tasks or board columns",body=QueryResult<TaskSummary>)))]
async fn query(
    State(s): State<Service>,
    cx: Ctx,
    project: wrapt_http::ProjectParam,
    b: TasksQueryBody,
) -> Result<Json<QueryResult<TaskSummary>>, ApiError> {
    let request = QueryRequest {
        filter: b.filter,
        text: b.text,
        sort: b.sort,
        group_by: b.group_by,
        limit: b.limit,
        cursor: b.cursor,
        include_total: b.include_total,
    };
    s.list_tasks(
        &cx,
        request,
        Options {
            completed_window: b.completed_window,
            include_suggested: b.include_suggested,
            view: b.view,
        },
        project.as_deref(),
    )
    .await
    .map(Json)
}
/// Lists readable tasks using the platform text DSL and the Tasks defaults.
#[utoipa::path(get,path="/tasks",operation_id="tasks_list",tag="tasks",
    params(("q"=Option<String>,Query,description="Text DSL."),("sort"=Option<String>,Query,description="Comma-separated fields; - means descending."),("limit"=Option<u16>,Query,description="1 to 200; default 50."),("cursor"=Option<String>,Query),("include_total"=Option<bool>,Query),("completed_window"=Option<CompletedWindow>,Query),("include_suggested"=Option<bool>,Query),("view"=Option<String>,Query),("project"=Option<String>,Query,description="Workspace project, slug or id, or `all`; absent lists every project the caller can see.")),
    responses((status=200,description="A page of Tasks",body=QueryResult<TaskSummary>)))]
async fn list(
    State(s): State<Service>,
    cx: Ctx,
    project: wrapt_http::ProjectParam,
    TasksList(list, options): TasksList,
) -> Result<Json<QueryResult<TaskSummary>>, ApiError> {
    s.list_tasks(
        &cx,
        list.into_request(fields())?,
        options,
        project.as_deref(),
    )
    .await
    .map(Json)
}

/// Lists the code-defined Tasks views as plain queries plus layout/default options.
#[utoipa::path(get,path="/tasks/views",operation_id="tasks_views_list",tag="tasks",
    responses((status=200,description="Built-in Tasks views",body=Vec<wrapt_tasks_api::BuiltInView>)))]
async fn views(
    State(s): State<Service>,
    cx: Ctx,
) -> Result<Json<Vec<wrapt_tasks_api::BuiltInView>>, ApiError> {
    s.task_views(&cx).map(Json)
}
pub(super) fn routes() -> ApiRouter<Service> {
    ApiRouter::new()
        .routes(routes!(query))
        .routes(routes!(list))
        .routes(routes!(views))
}
