//! `GET/POST /ab` and `GET/PATCH /ab/{key}`.

use axum::extract::{FromRequestParts, Path, State};
use axum::http::request::Parts;
use axum::response::Response;
use utoipa_axum::routes;
use wrapt_ab_api::{
    CreateExperiment, Experiment, ExperimentSummary, ListExperiments, ListView, UpdateExperiment,
};
use wrapt_core::page::Page;
use wrapt_core::query::{Condition, Filter, Op, Scalar, Value};
use wrapt_core::{ErrorCode, Problem};
use wrapt_http::{ApiError, ApiRouter, Ctx, IfMatch, Json, ListQuery, ProjectParam, precondition};

use super::{body, ok, problem, versioned};
use crate::fields;
use crate::service::Service;

body!(CreateBody, CreateExperiment);
body!(UpdateBody, UpdateExperiment);

fn invalid(detail: impl Into<String>) -> ApiError {
    ApiError::new(Problem::new(ErrorCode::InvalidQuery).detail(detail.into()))
}

/// The list parameters of the platform plus the registry's `view` and the named filters of
/// ABT-FR-38, which are shorthand for conditions of the same name.
struct ExperimentsList {
    list: ListQuery,
    view: ListView,
    filters: Vec<Filter>,
}

fn condition(field: &str, op: Op, value: Value) -> Filter {
    Filter::Condition(Condition {
        field: field.to_owned(),
        op,
        value,
    })
}

fn boolean(name: &str, value: &str) -> Result<Value, ApiError> {
    match value {
        "true" => Ok(Value::Bool(true)),
        "false" => Ok(Value::Bool(false)),
        _ => Err(invalid(format!(
            "The parameter `{name}` is `true` or `false`."
        ))),
    }
}

impl<S: Send + Sync> FromRequestParts<S> for ExperimentsList {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        let mut view = None;
        let mut filters = Vec::new();
        let mut rest = url::form_urlencoded::Serializer::new(String::new());
        for (name, value) in url::form_urlencoded::parse(parts.uri.query().unwrap_or("").as_bytes())
        {
            let name = name.as_ref();
            let value = value.as_ref();
            match name {
                "view" => {
                    if view.is_some() {
                        return Err(invalid("The parameter `view` is given more than once."));
                    }
                    view = Some(ListView::parse(value).ok_or_else(|| {
                        invalid("The parameter `view` is running, drafts, past or all.")
                    })?);
                }
                // Read by the `ProjectParam` extractor.
                "project" => {}
                "owner" | "surface" | "property" | "decision" | "origin_task" => {
                    filters.push(condition(name, Op::Eq, Value::String(value.to_owned())));
                }
                "metric" => {
                    filters.push(condition(
                        name,
                        Op::ContainsAny,
                        Value::List(vec![Scalar::String(value.to_owned())]),
                    ));
                }
                "has_alert" | "needs_decision" => {
                    filters.push(condition(name, Op::Eq, boolean(name, value)?));
                }
                _ => {
                    rest.append_pair(name, value);
                }
            }
        }
        Ok(Self {
            list: ListQuery::parse(&rest.finish())?,
            view: view.unwrap_or(ListView::All),
            filters,
        })
    }
}

/// Lists experiments of a view, filtered and paged.
#[utoipa::path(get, path = "/ab", operation_id = "ab_list", tag = "ab",
    params(
        ("view" = Option<String>, Query, description = "running, drafts (draft and review), past (stopped, decided, archived) or all; default all."),
        ("owner" = Option<String>, Query, description = "A user id or `@me`."),
        ("surface" = Option<String>, Query, description = "web or product."),
        ("property" = Option<String>, Query, description = "A property slug."),
        ("metric" = Option<String>, Query, description = "A metric key or name."),
        ("decision" = Option<String>, Query, description = "ship, rollback or iterate."),
        ("has_alert" = Option<bool>, Query),
        ("needs_decision" = Option<bool>, Query),
        ("origin_task" = Option<String>, Query, description = "The task key, for example `T-12`."),
        ("q" = Option<String>, Query, description = "Text expression, for example `owner:@me annual`."),
        ("sort" = Option<String>, Query, description = "Comma-separated fields; `-` means descending."),
        ("limit" = Option<u16>, Query, description = "1 to 200; default 50."),
        ("cursor" = Option<String>, Query),
        ("include_total" = Option<bool>, Query),
        ("project" = Option<String>, Query, description = "The project (slug or id); `all` lists every project the caller reaches. Ignored while project isolation is off.")),
    responses((status = 200, description = "A page of experiments", body = Page<ExperimentSummary>)))]
async fn list(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    ExperimentsList {
        list,
        view,
        mut filters,
    }: ExperimentsList,
) -> Result<Json<Page<ExperimentSummary>>, ApiError> {
    // `project=<p>` narrows the list to one project; without it (or with `all`) the visibility
    // predicate already keeps the projects the caller reaches (ADR-0112).
    filters.extend(
        s.project_filter(&cx, project.as_deref())
            .await
            .map_err(problem)?,
    );
    let mut query = list.into_request(fields::experiments())?;
    if !filters.is_empty() {
        let mut all: Vec<Filter> = query.filter.take().into_iter().collect();
        all.extend(filters);
        query.filter = Some(if all.len() == 1 {
            all.remove(0)
        } else {
            Filter::And { and: all }
        });
    }
    s.list_experiments(&cx, ListExperiments { view, query })
        .await
        .map(Json)
        .map_err(problem)
}

/// Creates a draft experiment from an accepted task.
#[utoipa::path(post, path = "/ab", operation_id = "ab_create", tag = "ab",
    params(("Idempotency-Key" = Option<String>, Header),
        ("project" = Option<String>, Query, description = "The project (slug or id); the caller's only project, or the first while isolation is off, when absent.")),
    request_body = CreateBody,
    responses((status = 201, description = "Created experiment", body = Experiment, headers(("Location" = String), ("ETag" = String)))))]
pub(crate) async fn create(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Json(body): Json<CreateBody>,
) -> Result<Response, ApiError> {
    let e = s
        .create_experiment(&cx, body.0, project.as_deref())
        .await
        .map_err(problem)?;
    let location = format!("/api/v1/ab/{}", e.key);
    Ok(versioned(e.version, e.id.as_uuid(), e).created(location))
}

/// Reads an experiment by key or id.
#[utoipa::path(get, path = "/ab/{key}", operation_id = "ab_get", tag = "ab",
    params(("key" = String, Path)),
    responses((status = 200, description = "Experiment", body = Experiment, headers(("ETag" = String)))))]
pub(crate) async fn get(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Response, ApiError> {
    let e = s.get_experiment(&cx, &key).await.map_err(problem)?;
    Ok(ok(versioned(e.version, e.id.as_uuid(), e)))
}

/// Merge patch. Structure changes only in draft or review; `If-Match` is checked against the
/// version.
#[utoipa::path(patch, path = "/ab/{key}", operation_id = "ab_update", tag = "ab",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    request_body = UpdateBody,
    responses((status = 200, description = "Updated experiment", body = Experiment, headers(("ETag" = String)))))]
pub(crate) async fn update(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(body): Json<UpdateBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    let e = s
        .update_experiment(&cx, &key, body.0, expected)
        .await
        .map_err(problem)?;
    Ok(ok(versioned(e.version, e.id.as_uuid(), e)))
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new()
        .routes(routes!(list, create))
        .routes(routes!(get, update))
}
