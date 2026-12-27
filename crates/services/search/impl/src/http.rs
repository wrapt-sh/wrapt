//! `GET /api/v1/search` (plan D13): parameters are parsed from the raw query string into a
//! [`SearchRequest`] and handed to [`Search`], which validates every bound. The handler runs no
//! SQL and checks no permission itself.

use std::sync::Arc;

use axum::extract::{RawQuery, State};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use utoipa_axum::routes;
use wrapt_core::{ErrorCode, FieldError, Problem};
use wrapt_http::{ApiError, ApiRouter, Ctx, Json};
use wrapt_search_api::{
    FacetFilter, Group, Mode, SearchError, SearchRequest, SearchResults, SearchService,
};

use crate::query::{Search, SearchDeps};

#[derive(Clone)]
struct SearchHttp {
    search: Arc<Search>,
}

/// The search routes, over the handles the query service needs.
pub fn routes(deps: SearchDeps) -> ApiRouter {
    routes_with(Search::new(deps))
}

/// [`routes`] over a configured search service.
pub fn routes_with(search: Search) -> ApiRouter {
    let api = ApiRouter::<SearchHttp>::new().routes(routes!(search_query));
    ApiRouter::new()
        .nest("/api/v1", api)
        .with_state(SearchHttp {
            search: Arc::new(search),
        })
}

/// Searches the entities the caller may see.
///
/// Every hit is checked against the caller's visibility twice (in the index query and against
/// the link graph). `group=kind` (the default) returns up to `limit` hits per kind and no
/// cursor; `group=none` returns one flat list that continues with `cursor`.
#[utoipa::path(
    get,
    path = "/search",
    operation_id = "search_query",
    tag = "search",
    params(
        ("q" = String, Query, description = "The query, 1 to 200 characters.", example = "pilot week"),
        ("kinds" = Option<String>, Query,
            description = "Only these entity kinds, comma-separated (1 to 20). Absent means all."),
        ("facets" = Option<String>, Query,
            description = "Facet conditions: base64url (no padding) of the JSON filter \
                `{\"and\": [{\"field\": \"status\", \"op\": \"eq\", \"value\": \"open\"}]}`."),
        ("mode" = inline(Option<Mode>), Query, description = "Only `lexical` (the default) is available."),
        ("group" = inline(Option<Group>), Query,
            description = "`kind` (default) or `none` (one flat list)."),
        ("limit" = Option<u32>, Query,
            description = "Hits per group: 1 to 20, default 5, with `group=kind`; hits in the \
                list: 1 to 100, default 20, with `group=none`."),
        ("cursor" = Option<String>, Query,
            description = "From `next_cursor`; only with `group=none`."),
        ("project" = Option<String>, Query,
            description = "Only this project's entities: a slug or id; `all` (or no parameter) adds \
                no project filter, and what the caller may see is unchanged. A project the caller \
                cannot see is `404`. An exact reference query ignores it."),
    ),
    responses(
        (status = 200, description = "The hits", body = SearchResults),
        (status = 400, description = "A bad parameter (`invalid_query`) or a cursor issued for \
            another query (`cursor_mismatch`)", body = Problem,
            content_type = "application/problem+json"),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "A scoped token without `search:read`", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "The `project` is unknown or not visible to the caller",
            body = Problem, content_type = "application/problem+json"),
        (status = 429, description = "Too many searches", body = Problem,
            content_type = "application/problem+json"),
        (status = 503, description = "The query ran over its time budget", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn search_query(
    State(st): State<SearchHttp>,
    ctx: Ctx,
    RawQuery(query): RawQuery,
) -> Result<Json<SearchResults>, ApiError> {
    let request = parse_query(query.as_deref().unwrap_or_default())?;
    let results = st
        .search
        .query(&ctx, request)
        .await
        .map_err(search_problem)?;
    Ok(Json(results))
}

// ------------------------------------------------------------------------------ errors

/// A [`SearchError`] as a problem; an `invalid_query` carries its JSON pointer as a field error.
fn search_problem(error: SearchError) -> ApiError {
    match error {
        SearchError::InvalidQuery { pointer, reason } => {
            invalid_query(pointer, "invalid_value", reason)
        }
        other => ApiError::from(other),
    }
}

fn invalid_query(pointer: impl Into<String>, code: &str, message: impl Into<String>) -> ApiError {
    let message = message.into();
    ApiError::new(
        Problem::new(ErrorCode::InvalidQuery)
            .detail(message.clone())
            .field_error(FieldError::new(pointer, code, message)),
    )
}

fn invalid_parameter(name: &str, message: &str) -> ApiError {
    invalid_query(
        format!("/{name}"),
        "invalid_parameter",
        format!("Invalid query parameter `{name}`: {message}"),
    )
}

// ------------------------------------------------------------------------------ parsing

/// The query string as a [`SearchRequest`]: unknown and repeated parameters are refused, the
/// rest of the rules (bounds, defaults) belong to `SearchRequest::validate`.
fn parse_query(query: &str) -> Result<SearchRequest, ApiError> {
    let mut q = None;
    let mut kinds = None;
    let mut facets = None;
    let mut mode = None;
    let mut group = None;
    let mut limit = None;
    let mut cursor = None;
    let mut project = None;
    for (name, value) in url::form_urlencoded::parse(query.as_bytes()) {
        let value = value.into_owned();
        let seen = match name.as_ref() {
            "q" => q.replace(value).is_some(),
            "kinds" => kinds.replace(value).is_some(),
            "facets" => facets.replace(value).is_some(),
            "mode" => mode.replace(value).is_some(),
            "group" => group.replace(value).is_some(),
            "limit" => limit.replace(value).is_some(),
            "cursor" => cursor.replace(value).is_some(),
            "project" => project.replace(value).is_some(),
            other => return Err(invalid_parameter(other, "unknown parameter")),
        };
        if seen {
            return Err(invalid_parameter(&name, "given more than once"));
        }
    }
    let q = q.ok_or_else(|| invalid_parameter("q", "is required"))?;
    Ok(SearchRequest {
        q,
        kinds: kinds.map(|list| parse_kinds(&list)),
        facets: facets.as_deref().map(parse_facets).transpose()?,
        mode: match mode.as_deref() {
            None | Some("lexical") => Mode::Lexical,
            Some("hybrid") => Mode::Hybrid,
            Some("semantic") => Mode::Semantic,
            Some(_) => {
                return Err(invalid_parameter(
                    "mode",
                    "expected `lexical`, `hybrid` or `semantic`",
                ));
            }
        },
        group: match group.as_deref() {
            None | Some("kind") => Group::Kind,
            Some("none") => Group::None,
            Some(_) => return Err(invalid_parameter("group", "expected `kind` or `none`")),
        },
        limit: limit
            .map(|text| {
                text.parse::<u32>()
                    .map_err(|_| invalid_parameter("limit", "expected a whole number"))
            })
            .transpose()?,
        cursor,
        project,
    })
}

/// `kinds=a,b`; an empty value is an empty list, which the service refuses.
fn parse_kinds(list: &str) -> Vec<String> {
    if list.is_empty() {
        return Vec::new();
    }
    list.split(',').map(|kind| kind.trim().to_owned()).collect()
}

/// `facets`: base64url JSON of the filter; anything else is `invalid_query` at `/facets`.
fn parse_facets(text: &str) -> Result<FacetFilter, ApiError> {
    let bad = |why: &str| {
        invalid_query(
            "/facets",
            "invalid_value",
            format!("`facets` is not valid: {why}."),
        )
    };
    let bytes = URL_SAFE_NO_PAD
        .decode(text.trim_end_matches('='))
        .map_err(|_| bad("it is not base64url"))?;
    serde_json::from_slice(&bytes)
        .map_err(|_| bad("it is not a filter of the form {\"and\": [...]}"))
}

#[cfg(test)]
mod tests;
