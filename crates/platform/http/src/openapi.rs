//! The OpenAPI document (plan D12): assembly, the shared problem response, the security schemes
//! and the route that serves it.
//!
//! ```ignore
//! let parts = ApiRouter::new().nest("/api/v1", widgets::api()).split()?;
//! let doc = openapi::finish(parts.openapi);          // or openapi::document([routers])
//! let json = openapi::to_json(&doc);                  // deterministic, for the exported file
//! let route = openapi::spec_route(doc);               // GET /api/v1/openapi.json
//! ```

use std::sync::{Arc, LazyLock};

use axum::Router;
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use utoipa::openapi::content::ContentBuilder;
use utoipa::openapi::path::{Operation, PathItem};
use utoipa::openapi::response::ResponseBuilder;
use utoipa::openapi::schema::Ref;
use utoipa::openapi::security::{
    ApiKey, ApiKeyValue, Http, HttpAuthScheme, SecurityRequirement, SecurityScheme,
};
use utoipa::openapi::{Components, Info, OpenApi, OpenApiVersion, RefOr};
use utoipa::{PartialSchema, ToSchema};
use wrapt_core::auth::LEGACY_SESSION_COOKIE;
use wrapt_core::{ErrorCode, FieldError, Problem};

use crate::api_router::{ApiRouter, RouterError};

/// The path the document is served at.
pub const SPEC_PATH: &str = "/api/v1/openapi.json";

/// The name of the shared problem response in `components.responses`.
const PROBLEM_RESPONSE: &str = "Problem";

/// Merges `routers` and finishes the document (see [`finish`]).
///
/// The routers carry their own prefix (`ApiRouter::nest("/api/v1", …)`); `S` is whatever state
/// they share, which a document never needs.
///
/// # Errors
///
/// The first registration problem of any router, or a duplicate route or `operationId` between
/// them (see [`ApiRouter::split`]).
pub fn document<S>(routers: impl IntoIterator<Item = ApiRouter<S>>) -> Result<OpenApi, RouterError>
where
    S: Clone + Send + Sync + 'static,
{
    let merged = routers
        .into_iter()
        .fold(ApiRouter::<S>::new(), ApiRouter::merge);
    Ok(finish(merged.split()?.openapi))
}

/// Turns the paths and schemas the handlers collected into the Wrapt API document: OpenAPI
/// 3.1.0, the title and version, no `servers`, the `Problem`, `FieldError` and `ErrorCode`
/// components, a `default` problem response on every operation without one, and the `session` and
/// `bearer` security schemes applied globally.
#[must_use]
pub fn finish(mut doc: OpenApi) -> OpenApi {
    doc.openapi = OpenApiVersion::Version31;
    doc.info = Info::new("Wrapt API", "1");
    doc.servers = None;

    let components = doc.components.get_or_insert_with(Components::new);
    for (name, schema) in problem_schemas() {
        components.schemas.entry(name).or_insert(schema);
    }
    components.responses.insert(
        PROBLEM_RESPONSE.to_owned(),
        RefOr::T(
            ResponseBuilder::new()
                .description("An error as an RFC 9457 problem document; `code` is stable.")
                .content(
                    "application/problem+json",
                    ContentBuilder::new()
                        .schema(Some(Ref::from_schema_name(Problem::name())))
                        .build(),
                )
                .build(),
        ),
    );
    components.security_schemes.insert(
        "session".to_owned(),
        RefOr::T(SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::new(
            // The documented name stays the pre-rename one this release: the server accepts both
            // names (ADR-0113) and a renamed security scheme would be an API break.
            LEGACY_SESSION_COOKIE,
        )))),
    );
    components.security_schemes.insert(
        "bearer".to_owned(),
        RefOr::T(SecurityScheme::Http(Http::new(HttpAuthScheme::Bearer))),
    );
    doc.security = Some(vec![
        SecurityRequirement::new("session", Vec::<String>::new()),
        SecurityRequirement::new("bearer", Vec::<String>::new()),
    ]);

    for item in doc.paths.paths.values_mut() {
        for operation in operations(item) {
            operation
                .responses
                .responses
                .entry("default".to_owned())
                .or_insert_with(|| RefOr::Ref(Ref::from_response_name(PROBLEM_RESPONSE)));
        }
    }
    doc
}

/// The schemas every document carries, with what they refer to.
fn problem_schemas() -> Vec<(String, RefOr<utoipa::openapi::Schema>)> {
    let mut out = vec![
        (Problem::name().into_owned(), Problem::schema()),
        (FieldError::name().into_owned(), FieldError::schema()),
        (ErrorCode::name().into_owned(), ErrorCode::schema()),
    ];
    Problem::schemas(&mut out);
    out
}

/// The operations of a path item that OpenAPI 3.1 has (`query` and extra methods are 3.2).
fn operations(item: &mut PathItem) -> impl Iterator<Item = &mut Operation> {
    [
        &mut item.get,
        &mut item.put,
        &mut item.post,
        &mut item.delete,
        &mut item.options,
        &mut item.head,
        &mut item.patch,
        &mut item.trace,
    ]
    .into_iter()
    .filter_map(Option::as_mut)
}

/// The document as text: pretty printed, keys in sorted order and a trailing newline, so equal
/// documents are byte-identical and a committed copy diffs cleanly.
///
/// The maps in the document are sorted by construction (paths, schemas and responses are ordered
/// maps); struct members come in declaration order.
#[must_use]
pub fn to_json(doc: &OpenApi) -> String {
    // Serialising plain data into a `String` does not fail; the fallback keeps the signature
    // infallible without a panic path.
    let mut text = serde_json::to_string_pretty(doc)
        .unwrap_or_else(|error| format!("{{\"error\": \"{error}\"}}"));
    text.push('\n');
    text
}

/// A router serving `doc` at `GET /api/v1/openapi.json` as `application/json`.
///
/// The text is rendered once, on the first request. The composition root merges the router into the app before
/// [`layers::apply`](crate::layers::apply), so it gets the same headers and request ids.
// The plan's signature takes the document by value: the route owns what it serves.
#[allow(clippy::needless_pass_by_value)]
pub fn spec_route(doc: OpenApi) -> Router {
    let body = Arc::new(LazyLock::new(move || to_json(&doc)));
    Router::new().route(
        SPEC_PATH,
        get(move || {
            let body = body.clone();
            async move { json_response(&body) }
        }),
    )
}

fn json_response(body: &str) -> Response {
    (
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )],
        body.to_owned(),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_document_is_finished() {
        let doc = finish(OpenApi::default());
        assert_eq!(doc.info.title, "Wrapt API");
        assert!(doc.servers.is_none());
        let components = doc.components.as_ref().unwrap();
        assert!(components.schemas.contains_key("Problem"));
        assert!(components.responses.contains_key("Problem"));
        assert_eq!(components.security_schemes.len(), 2);
        assert!(to_json(&doc).ends_with("}\n"));
    }
}
