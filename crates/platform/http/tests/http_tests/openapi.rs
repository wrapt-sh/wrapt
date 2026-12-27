//! T10: the OpenAPI document (plan D12).

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use axum::body::Body;
use axum::extract::Path;
use axum::http::{Request, StatusCode, header};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tower::ServiceExt as _;
use utoipa::ToSchema;
use utoipa_axum::routes;
use wrapt_core::auth::LEGACY_SESSION_COOKIE;
use wrapt_core::page::{GroupedPage, Page};
use wrapt_http::{ApiRouter, RouterError, openapi};

// --- fixtures: fictional DTOs and handlers --------------------------------------------------

#[derive(Debug, Serialize, Deserialize, ToSchema)]
struct Gadget {
    name: String,
    parts: Vec<Part>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
struct Part {
    label: String,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
struct GadgetCreate {
    name: String,
}

#[utoipa::path(post, path = "/gadgets", operation_id = "gadgets_create",
    request_body = GadgetCreate,
    responses((status = 200, body = Page<Gadget>)))]
async fn create() {}

#[utoipa::path(post, path = "/gadgets:query", operation_id = "gadgets_query",
    responses((status = 200, body = GroupedPage<Gadget>)))]
async fn query() {}

#[utoipa::path(get, path = "/gadgets/{key}", operation_id = "gadgets_get",
    params(("key" = String, Path)),
    responses((status = 200, body = Gadget), (status = "default", description = "Its own default")))]
async fn get_one(Path(_key): Path<String>) {}

#[utoipa::path(post, path = "/gadgets/{key}:retire", operation_id = "gadgets_retire",
    params(("key" = String, Path)), responses((status = 204)))]
async fn retire(Path(_key): Path<String>) {}

#[utoipa::path(get, path = "/sprockets", operation_id = "sprockets_list",
    responses((status = 200, body = Vec<Part>)))]
async fn sprockets() {}

fn gadgets() -> ApiRouter<()> {
    ApiRouter::new()
        .routes(routes!(create))
        .routes(routes!(query))
        .routes(routes!(get_one))
        .routes(routes!(retire))
}

fn sprocket_routes() -> ApiRouter<()> {
    ApiRouter::new().routes(routes!(sprockets))
}

fn doc() -> utoipa::openapi::OpenApi {
    openapi::document([ApiRouter::new().nest("/api/v1", gadgets().merge(sprocket_routes()))])
        .unwrap()
}

fn json(doc: &utoipa::openapi::OpenApi) -> Value {
    serde_json::to_value(doc).unwrap()
}

/// Every `$ref` of `doc` must point at something that exists.
fn assert_refs_resolve(doc: &Value) {
    fn walk(root: &Value, node: &Value, seen: &mut usize) {
        match node {
            Value::Object(map) => {
                for (key, value) in map {
                    if key == "$ref"
                        && let Some(target) = value.as_str()
                    {
                        let pointer = target
                            .strip_prefix('#')
                            .unwrap_or_else(|| panic!("external ref {target}"));
                        assert!(
                            root.pointer(pointer).is_some(),
                            "the ref {target} does not resolve"
                        );
                        *seen += 1;
                    } else {
                        walk(root, value, seen);
                    }
                }
            }
            Value::Array(items) => items.iter().for_each(|i| walk(root, i, seen)),
            _ => {}
        }
    }
    let mut seen = 0;
    walk(doc, doc, &mut seen);
    assert!(seen > 0, "a document without any ref is suspicious");
}

// --- the document ---------------------------------------------------------------------------

#[test]
fn the_header_members() {
    let v = json(&doc());
    assert_eq!(v["openapi"], "3.1.0");
    assert_eq!(v["info"]["title"], "Wrapt API");
    assert_eq!(v["info"]["version"], "1");
    assert!(v.get("servers").is_none(), "no servers entry");
    assert!(v["paths"].is_object());
}

#[test]
fn nothing_from_openapi_3_2_is_emitted() {
    let text = serde_json::to_string(&json(&doc())).unwrap();
    for member in [
        "additionalOperations",
        "itemSchema",
        "\"$self\"",
        "mediaTypes",
        "\"3.2",
    ] {
        assert!(!text.contains(member), "{member} is OpenAPI 3.2 only");
    }
    for (path, item) in json(&doc())["paths"].as_object().unwrap() {
        assert!(item.get("query").is_none(), "{path} has a QUERY operation");
    }
}

#[test]
fn paths_carry_the_full_prefix() {
    let v = json(&doc());
    let paths: Vec<&str> = v["paths"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        paths,
        [
            "/api/v1/gadgets",
            "/api/v1/gadgets/{key}",
            "/api/v1/gadgets/{key}:retire",
            "/api/v1/gadgets:query",
            "/api/v1/sprockets",
        ]
    );
}

#[test]
fn the_problem_schemas_are_components() {
    let v = json(&doc());
    for name in ["Problem", "FieldError", "ErrorCode"] {
        assert!(v["components"]["schemas"][name].is_object(), "{name}");
    }
    assert_eq!(v["components"]["schemas"]["Problem"]["type"], "object");
    assert_eq!(v["components"]["schemas"]["ErrorCode"]["type"], "string");
    let response = &v["components"]["responses"]["Problem"];
    assert!(
        response["description"]
            .as_str()
            .is_some_and(|d| !d.is_empty())
    );
    assert_eq!(
        response["content"]["application/problem+json"]["schema"]["$ref"],
        "#/components/schemas/Problem"
    );
}

#[test]
fn every_operation_has_a_default_problem_response() {
    let v = json(&doc());
    let mut operations = 0;
    for (path, item) in v["paths"].as_object().unwrap() {
        for (method, operation) in item.as_object().unwrap() {
            operations += 1;
            let default = &operation["responses"]["default"];
            if path.ends_with("/gadgets/{key}") && method == "get" {
                // An operation that declares its own default keeps it.
                assert_eq!(default["description"], "Its own default", "{method} {path}");
            } else {
                assert_eq!(
                    default["$ref"], "#/components/responses/Problem",
                    "{method} {path}"
                );
            }
        }
    }
    assert_eq!(operations, 5);
}

#[test]
fn security_schemes_are_declared_and_global() {
    let v = json(&doc());
    let schemes = &v["components"]["securitySchemes"];
    assert_eq!(schemes["session"]["type"], "apiKey");
    assert_eq!(schemes["session"]["in"], "cookie");
    // The documented cookie name is unchanged this release (ADR-0113): the server accepts both.
    assert_eq!(schemes["session"]["name"], LEGACY_SESSION_COOKIE);
    assert_eq!(schemes["session"]["name"], "__Host-harness_session");
    assert_eq!(schemes["bearer"]["type"], "http");
    assert_eq!(schemes["bearer"]["scheme"], "bearer");
    let security = v["security"].as_array().unwrap();
    assert!(
        security.iter().any(|r| r.get("session").is_some()),
        "{security:?}"
    );
    assert!(
        security.iter().any(|r| r.get("bearer").is_some()),
        "{security:?}"
    );
    // Alternatives, not a conjunction: each requirement names one scheme.
    assert!(security.iter().all(|r| r.as_object().unwrap().len() == 1));
}

#[test]
fn request_and_page_schemas_resolve_every_ref() {
    let v = json(&doc());
    assert_refs_resolve(&v);
    let schemas = v["components"]["schemas"].as_object().unwrap();
    for name in ["GadgetCreate", "Gadget", "Part"] {
        assert!(
            schemas.contains_key(name),
            "{name} registered by the routes"
        );
    }
    assert!(
        schemas.keys().any(|k| k.starts_with("Page_")),
        "{:?}",
        schemas.keys()
    );
    assert!(
        schemas.keys().any(|k| k.starts_with("GroupedPage_")),
        "{:?}",
        schemas.keys()
    );
    let create = &v["paths"]["/api/v1/gadgets"]["post"];
    assert_eq!(
        create["requestBody"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/GadgetCreate"
    );
}

#[test]
fn a_handler_free_document_is_still_valid() {
    let v = json(&openapi::document(Vec::<ApiRouter<()>>::new()).unwrap());
    assert_eq!(v["openapi"], "3.1.0");
    assert_eq!(v["paths"], serde_json::json!({}));
    assert_refs_resolve(&v);
}

#[test]
fn finish_decorates_the_openapi_of_api_parts() {
    let parts = ApiRouter::<()>::new()
        .nest("/api/v1", gadgets().merge(sprocket_routes()))
        .split()
        .unwrap();
    let finished = openapi::finish(parts.openapi);
    assert_eq!(openapi::to_json(&finished), openapi::to_json(&doc()));
}

#[test]
fn document_reports_a_duplicate_across_routers() {
    let err = openapi::document([gadgets(), gadgets()]).err().unwrap();
    assert!(matches!(err, RouterError::DuplicatePath { .. }), "{err:?}");
}

// --- the text form --------------------------------------------------------------------------

#[test]
fn to_json_is_byte_identical_pretty_and_newline_terminated() {
    let a = openapi::to_json(&doc());
    let b = openapi::to_json(&doc());
    assert_eq!(a, b);
    assert!(a.ends_with("}\n"));
    assert!(!a.ends_with("\n\n"));
    assert!(a.contains("\n  \"openapi\": \"3.1.0\""), "pretty printed");
    let reparsed: Value = serde_json::from_str(&a).unwrap();
    assert_eq!(reparsed, json(&doc()));
}

#[test]
fn to_json_does_not_depend_on_registration_order() {
    let forward = openapi::document([gadgets(), sprocket_routes()]).unwrap();
    let backward = openapi::document([sprocket_routes(), gadgets()]).unwrap();
    assert_eq!(openapi::to_json(&forward), openapi::to_json(&backward));
    let reversed = ApiRouter::<()>::new()
        .routes(routes!(retire))
        .routes(routes!(get_one))
        .routes(routes!(query))
        .routes(routes!(create));
    let reordered = openapi::document([reversed, sprocket_routes()]).unwrap();
    assert_eq!(openapi::to_json(&forward), openapi::to_json(&reordered));
}

#[test]
fn the_keyed_maps_are_sorted() {
    let v: Value = serde_json::from_str(&openapi::to_json(&doc())).unwrap();
    for part in [
        &v["paths"],
        &v["components"]["schemas"],
        &v["components"]["responses"],
    ] {
        let keys: Vec<&String> = part.as_object().unwrap().keys().collect();
        let mut by_hand = keys.clone();
        by_hand.sort();
        assert_eq!(keys, by_hand);
    }
}

// --- the route ------------------------------------------------------------------------------

#[tokio::test]
async fn spec_route_serves_the_document() {
    let document = doc();
    let expected = openapi::to_json(&document);
    let app = openapi::spec_route(document);
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/openapi.json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()[header::CONTENT_TYPE], "application/json");
    let body = support::body_bytes(res).await;
    assert_eq!(String::from_utf8(body.to_vec()).unwrap(), expected);

    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/openapi.json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::METHOD_NOT_ALLOWED);
    let res = app
        .oneshot(
            Request::builder()
                .uri("/openapi.json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn spec_route_runs_inside_the_layer_stack() {
    let h = support::wrapt(openapi::spec_route(doc()));
    let res = support::send(&h.app, support::get("/api/v1/openapi.json")).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert!(res.headers().contains_key("x-request-id"));
    assert_eq!(
        support::header_str(&res, "x-content-type-options"),
        "nosniff"
    );
}
