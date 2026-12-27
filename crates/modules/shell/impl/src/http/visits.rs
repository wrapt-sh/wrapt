//! The visits handlers (plan home-launchpad E8, HL1): recent items on the server.

use axum::extract::{RawQuery, State};
use axum::http::StatusCode;
use wrapt_core::refs::Prefix;
use wrapt_core::{ErrorCode, FieldError, Problem};
use wrapt_http::{ApiError, Ctx, IdempotencyKey, Json, ProjectParam};

use super::ShellHttp;
use super::dto::{Visit, VisitBody, VisitList};
use crate::visits;

/// The default and the largest `limit`.
const DEFAULT_LIMIT: u16 = 10;
const MAX_LIMIT: u16 = 50;

fn invalid_query(name: &str, message: &str) -> ApiError {
    ApiError::new(
        Problem::new(ErrorCode::InvalidQuery)
            .detail(format!("Invalid query parameter `{name}`: {message}"))
            .field_error(FieldError::new(
                format!("/{name}"),
                "invalid_parameter",
                message,
            )),
    )
}

/// `limit` (1 to 50, default 10), `prefix` (a key prefix such as `N`) and `project` (read by
/// [`ProjectParam`]); anything else, or a repeated parameter, is `invalid_query`.
fn parse_query(raw: Option<&str>) -> Result<(u16, Option<Prefix>), ApiError> {
    let mut limit = None;
    let mut prefix = None;
    for (name, value) in form_urlencoded::parse(raw.unwrap_or("").as_bytes()) {
        match name.as_ref() {
            "project" => {}
            "limit" if limit.is_some() => {
                return Err(invalid_query("limit", "given more than once"));
            }
            "limit" => {
                let n = value
                    .parse::<u16>()
                    .ok()
                    .filter(|n| (1..=MAX_LIMIT).contains(n))
                    .ok_or_else(|| invalid_query("limit", "expected a number from 1 to 50"))?;
                limit = Some(n);
            }
            "prefix" if prefix.is_some() => {
                return Err(invalid_query("prefix", "given more than once"));
            }
            "prefix" => {
                let parsed = Prefix::try_new(&value).map_err(|_| {
                    invalid_query("prefix", "expected a key prefix: 1 to 4 capital letters")
                })?;
                prefix = Some(parsed);
            }
            other => return Err(invalid_query(other, "unknown parameter")),
        }
    }
    Ok((limit.unwrap_or(DEFAULT_LIMIT), prefix))
}

/// Records that the caller opened an entity now (an upsert: a ref she opened before moves to the
/// top). The ref is resolved with her access; its project comes from the entity. She keeps her
/// newest 200 visits. Sessions and personal tokens with `harness:write` only: agents, plugin
/// tokens and guests get `403`.
#[utoipa::path(
    post,
    path = "/me/visits",
    operation_id = "visits_create",
    tag = "visits",
    params(("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome.")),
    request_body = VisitBody,
    responses((status = 204, description = "Recorded. `404 not_found` when the entity does not exist or the caller cannot read it; `422 validation_failed` when `ref` is not a key reference (malformed, or an external reference)."))
)]
pub(super) async fn create(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    _key: IdempotencyKey,
    Json(body): Json<VisitBody>,
) -> Result<StatusCode, ApiError> {
    let Some(reference) = visits::key_ref(&body.reference) else {
        return Err(ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail("`ref` is not a key reference.")
                .field_error(FieldError::new(
                    "/ref",
                    "invalid",
                    "Expected a key reference such as T-205 or L-3/run-42; external references are not recorded.",
                )),
        ));
    };
    visits::record(&st.deps, &ctx, &reference).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The caller's recent items, newest first: refs and times only (resolve each ref for its title,
/// which applies access). `project=<slug or id>` narrows to one project, `project=all` lists
/// every project the caller reaches (ADR-0112); while project isolation is off nothing is
/// narrowed. `prefix=N` lists only refs with that key prefix, so a module can show its own recent
/// items; `limit` counts after it. Sessions and personal tokens with `harness:read` or `harness:write` only.
#[utoipa::path(
    get,
    path = "/me/visits",
    operation_id = "visits_list",
    tag = "visits",
    params(
        ("project" = Option<String>, Query, description = "A project's slug or id, or `all`."),
        ("limit" = Option<u16>, Query, description = "1 to 50; default 10."),
        ("prefix" = Option<String>, Query, description = "Only refs with this key prefix, for example `N` for pages."),
    ),
    responses((status = 200, description = "The caller's recent items, newest first", body = VisitList))
)]
pub(super) async fn list(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    project: ProjectParam,
    RawQuery(raw): RawQuery,
) -> Result<Json<VisitList>, ApiError> {
    let (limit, prefix) = parse_query(raw.as_deref())?;
    let rows = visits::list(&st.deps, &ctx, project.as_deref(), prefix, limit).await?;
    Ok(Json(VisitList {
        items: rows
            .into_iter()
            .map(|r| Visit {
                reference: r.reference,
                visited_at: r.visited_at,
            })
            .collect(),
    }))
}
