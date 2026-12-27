//! Collection reads and the board (CC4 D5, D6): `GET` with the text DSL and `POST ...:query`
//! with the structured AST for companies, deals and people, the company views, and the board.

use axum::extract::{FromRequestParts, Path, Query, State};
use axum::http::request::Parts;
use serde::Deserialize;
use utoipa::IntoParams;
use utoipa_axum::routes;
use wrapt_core::{ErrorCode, Problem, query::QueryRequest};
use wrapt_crm_api::{
    Board, BoardColumn, CompanyRow, CompanyView, DealCard, PersonRow, PipelineSummary,
};
use wrapt_http::{
    ApiError, ApiRouter, Ctx, Json, ListQuery, ProjectParam, QueryBody, query::QueryResult,
};

use crate::{fields, service::Service};

fn invalid(detail: impl Into<String>) -> ApiError {
    ApiError::new(Problem::new(ErrorCode::InvalidQuery).detail(detail.into()))
}

/// The list parameters of the platform plus the company `view`.
struct CompaniesList {
    list: ListQuery,
    view: Option<String>,
}

impl<S: Send + Sync> FromRequestParts<S> for CompaniesList {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        let mut view = None;
        let mut rest = url::form_urlencoded::Serializer::new(String::new());
        for (name, value) in url::form_urlencoded::parse(parts.uri.query().unwrap_or("").as_bytes())
        {
            if name == "project" {
                // Read by the `ProjectParam` extractor.
                continue;
            }
            if name == "view" {
                if view.is_some() {
                    return Err(invalid("The parameter `view` is given more than once."));
                }
                view = Some(value.into_owned());
            } else {
                rest.append_pair(&name, &value);
            }
        }
        Ok(Self {
            list: ListQuery::parse(&rest.finish())?,
            view,
        })
    }
}

/// The platform list parameters without `project`, which [`ProjectParam`] reads.
struct Listed(ListQuery);

impl<S: Send + Sync> FromRequestParts<S> for Listed {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        let mut rest = url::form_urlencoded::Serializer::new(String::new());
        for (name, value) in url::form_urlencoded::parse(parts.uri.query().unwrap_or("").as_bytes())
        {
            if name != "project" {
                rest.append_pair(&name, &value);
            }
        }
        Ok(Self(ListQuery::parse(&rest.finish())?))
    }
}

/// The view of a company query.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub(crate) struct ViewParam {
    /// The project (ADR-0112), read by the `project` extractor.
    #[param(ignore)]
    #[allow(dead_code)]
    project: Option<String>,
    /// `relevant`, `all` or `hidden`; no view filter when absent.
    view: Option<String>,
}

/// Lists readable companies with the text DSL; `view` narrows to Relevant, All or Hidden.
#[utoipa::path(get, path = "/companies", operation_id = "companies_list", tag = "crm",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off; `all` lists every project the caller can see."), ("q" = Option<String>, Query, description = "Text expression, for example `owner:@me stage:demo`."),
        ("view" = Option<String>, Query, description = "relevant, all or hidden."),
        ("sort" = Option<String>, Query, description = "Comma-separated fields; `-` means descending."),
        ("limit" = Option<u16>, Query, description = "1 to 200; default 50."),
        ("cursor" = Option<String>, Query),
        ("include_total" = Option<bool>, Query)),
    responses((status = 200, description = "A page of companies", body = QueryResult<CompanyRow>)))]
async fn companies_list(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    CompaniesList { list, view }: CompaniesList,
) -> Result<Json<QueryResult<CompanyRow>>, ApiError> {
    let s = s.in_project(project.0);
    let request = list.into_request(fields::companies())?;
    s.list_companies(&cx, request, view.as_deref())
        .await
        .map(Json)
}

/// Runs a structured company query, flat or grouped. A read: it bypasses idempotency.
#[utoipa::path(post, path = "/companies:query", operation_id = "companies_query", tag = "crm",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off; `all` lists every project the caller can see."), ViewParam), request_body = QueryRequest,
    responses((status = 200, description = "A page of companies, or groups of them", body = QueryResult<CompanyRow>)))]
async fn companies_query(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Query(view): Query<ViewParam>,
    QueryBody(request): QueryBody,
) -> Result<Json<QueryResult<CompanyRow>>, ApiError> {
    let s = s.in_project(project.0);
    s.list_companies(&cx, request, view.view.as_deref())
        .await
        .map(Json)
}

/// The company list views and which one is the default.
#[utoipa::path(get, path = "/companies/views", operation_id = "companies_views", tag = "crm",
    responses((status = 200, description = "Views", body = Vec<CompanyView>)))]
async fn companies_views(
    State(s): State<Service>,
    cx: Ctx,
) -> Result<Json<Vec<CompanyView>>, ApiError> {
    s.company_views(&cx).map(Json)
}

/// Lists readable deals with the text DSL.
#[utoipa::path(get, path = "/deals", operation_id = "deals_list", tag = "crm",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off; `all` lists every project the caller can see."), ("q" = Option<String>, Query, description = "Text expression, for example `stage:demo has_next_action:false`."),
        ("sort" = Option<String>, Query, description = "Comma-separated fields; `-` means descending."),
        ("limit" = Option<u16>, Query, description = "1 to 200; default 50."),
        ("cursor" = Option<String>, Query),
        ("include_total" = Option<bool>, Query)),
    responses((status = 200, description = "A page of deal cards", body = QueryResult<DealCard>)))]
async fn deals_list(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Listed(list): Listed,
) -> Result<Json<QueryResult<DealCard>>, ApiError> {
    let s = s.in_project(project.0);
    let request = list.into_request(fields::deals())?;
    s.list_deals(&cx, request).await.map(Json)
}

/// Runs a structured deal query, flat or grouped. A read: it bypasses idempotency.
#[utoipa::path(post, path = "/deals:query", operation_id = "deals_query", tag = "crm",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off; `all` lists every project the caller can see.")),
    request_body = QueryRequest,
    responses((status = 200, description = "A page of deal cards, or groups of them", body = QueryResult<DealCard>)))]
async fn deals_query(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    QueryBody(request): QueryBody,
) -> Result<Json<QueryResult<DealCard>>, ApiError> {
    let s = s.in_project(project.0);
    s.list_deals(&cx, request).await.map(Json)
}

/// Lists readable people with the text DSL; emails are not searchable.
#[utoipa::path(get, path = "/people", operation_id = "people_list", tag = "crm",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off; `all` lists every project the caller can see."), ("q" = Option<String>, Query, description = "Text expression, for example `company:C-12 kestrel`."),
        ("sort" = Option<String>, Query, description = "Comma-separated fields; `-` means descending."),
        ("limit" = Option<u16>, Query, description = "1 to 200; default 50."),
        ("cursor" = Option<String>, Query),
        ("include_total" = Option<bool>, Query)),
    responses((status = 200, description = "A page of people", body = QueryResult<PersonRow>)))]
async fn people_list(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Listed(list): Listed,
) -> Result<Json<QueryResult<PersonRow>>, ApiError> {
    let s = s.in_project(project.0);
    let request = list.into_request(fields::people())?;
    s.list_people(&cx, request).await.map(Json)
}

/// Runs a structured people query, flat or grouped. A read: it bypasses idempotency.
#[utoipa::path(post, path = "/people:query", operation_id = "people_query", tag = "crm",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off; `all` lists every project the caller can see.")),
    request_body = QueryRequest,
    responses((status = 200, description = "A page of people, or groups of them", body = QueryResult<PersonRow>)))]
async fn people_query(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    QueryBody(request): QueryBody,
) -> Result<Json<QueryResult<PersonRow>>, ApiError> {
    let s = s.in_project(project.0);
    s.list_people(&cx, request).await.map(Json)
}

/// Board parameters.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub(crate) struct BoardParams {
    /// The project (ADR-0112), read by the `project` extractor.
    #[param(ignore)]
    #[allow(dead_code)]
    project: Option<String>,
    /// The deal query DSL, for example `owner:@me`.
    q: Option<String>,
    /// Cards per column on the first page, 1 to 200; default 50.
    limit_per_stage: Option<u32>,
}

/// Continuation parameters of one column.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub(crate) struct ColumnParams {
    /// The project (ADR-0112), read by the `project` extractor.
    #[param(ignore)]
    #[allow(dead_code)]
    project: Option<String>,
    /// The same filter as the board request.
    q: Option<String>,
    /// The column's `next_cursor`.
    cursor: Option<String>,
    /// Cards per page, 1 to 200; default 50.
    limit: Option<u32>,
}

/// The board of a pipeline: one column per stage with counts, values and the first cards.
#[utoipa::path(get, path = "/crm/pipelines/{slug}/board", operation_id = "crm_board", tag = "crm",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off."), ("slug" = String, Path), BoardParams),
    responses((status = 200, description = "Board", body = Board)))]
async fn board(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Path(slug): Path<String>,
    Query(p): Query<BoardParams>,
) -> Result<Json<Board>, ApiError> {
    let s = s.in_project(project.0);
    s.board_in(&cx, &slug, p.q.as_deref(), p.limit_per_stage)
        .await
        .map(Json)
}

/// The per-stage counts and summed values of a pipeline, without cards: the same numbers as the
/// board's column headers, for the CRM header and the Home panel, in one statement.
#[utoipa::path(get, path = "/crm/pipelines/{slug}/summary", operation_id = "crm_pipeline_summary", tag = "crm",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off."), ("slug" = String, Path)),
    responses((status = 200, description = "Per-stage counts and values", body = PipelineSummary)))]
async fn pipeline_summary(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Path(slug): Path<String>,
) -> Result<Json<PipelineSummary>, ApiError> {
    let s = s.in_project(project.0);
    s.pipeline_summary_in(&cx, &slug).await.map(Json)
}

/// The next page of one board column; the cursor is bound to the stage and the filter.
#[utoipa::path(get, path = "/crm/pipelines/{slug}/board/stages/{key}", operation_id = "crm_board_column", tag = "crm",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off."), ("slug" = String, Path), ("key" = String, Path), ColumnParams),
    responses((status = 200, description = "Column", body = BoardColumn)))]
async fn board_column(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Path((slug, key)): Path<(String, String)>,
    Query(p): Query<ColumnParams>,
) -> Result<Json<BoardColumn>, ApiError> {
    let s = s.in_project(project.0);
    s.board_column_in(
        &cx,
        &slug,
        &key,
        p.q.as_deref(),
        p.cursor.as_deref(),
        p.limit,
    )
    .await
    .map(Json)
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new()
        .routes(routes!(companies_list))
        .routes(routes!(companies_query))
        .routes(routes!(companies_views))
        .routes(routes!(deals_list))
        .routes(routes!(deals_query))
        .routes(routes!(people_list))
        .routes(routes!(people_query))
        .routes(routes!(board))
        .routes(routes!(board_column))
        .routes(routes!(pipeline_summary))
}
