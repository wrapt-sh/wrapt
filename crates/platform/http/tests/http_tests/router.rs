//! T9: `ApiRouter` and the pre-routing action rewrite (plan D11).

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{OriginalUri, Path, Request};
use axum::http::{StatusCode, header};
use axum::middleware::{Next, from_fn};
use axum::response::Response;
use axum::routing::get;
use serde::Deserialize;
use support::{body_bytes, body_json, header_str, send, wrapt_routes};
use utoipa_axum::routes;
use wrapt_core::ErrorCode;
use wrapt_http::{ApiError, ApiParts, ApiRouter, RequestInfo, RouterError};

// --- the spike, as tests that document why the rewrite exists -------------------------------

#[test]
#[should_panic(expected = "Only one parameter is allowed per path segment")]
fn axum_rejects_an_action_suffix_on_a_parameter_segment() {
    async fn h() {}
    let _: Router = Router::new().route("/x/{key}:stop", get(h));
}

#[test]
#[should_panic(expected = "Path segments must not start with `:`")]
fn axum_rejects_a_path_segment_that_starts_with_a_colon() {
    async fn h() {}
    let _: Router = Router::new().route("/x/:stop", get(h));
}

// --- handlers -------------------------------------------------------------------------------

#[utoipa::path(get, path = "/w/{key}", operation_id = "w_get",
    params(("key" = String, Path)), responses((status = 200, body = String)))]
async fn item_get(Path(key): Path<String>) -> String {
    format!("get:{key}")
}

#[utoipa::path(post, path = "/w/{key}", operation_id = "w_post",
    params(("key" = String, Path)), responses((status = 200, body = String)))]
async fn item_post(Path(key): Path<String>) -> String {
    format!("post:{key}")
}

#[utoipa::path(post, path = "/w/{key}:stop", operation_id = "w_stop",
    params(("key" = String, Path)), responses((status = 200, body = String)))]
async fn stop(Path(key): Path<String>) -> String {
    format!("stop:{key}")
}

#[derive(Deserialize)]
struct StopPath {
    key: String,
}

#[utoipa::path(post, path = "/v/{key}:stop", operation_id = "v_stop",
    params(("key" = String, Path)), responses((status = 200, body = String)))]
async fn stop_struct(Path(p): Path<StopPath>) -> String {
    format!("struct:{}", p.key)
}

#[utoipa::path(post, path = "/t/{thing}/parts/{part}:stop", operation_id = "parts_stop",
    params(("thing" = String, Path), ("part" = String, Path)), responses((status = 200, body = String)))]
async fn stop_nested(Path((thing, part)): Path<(String, String)>) -> String {
    format!("nested:{thing}:{part}")
}

#[utoipa::path(post, path = "/w:query", operation_id = "w_query",
    responses((status = 200, body = String)))]
async fn collection_query() -> String {
    "query".to_owned()
}

#[utoipa::path(post, path = "/w/{key}:fail", operation_id = "w_fail",
    params(("key" = String, Path)), responses((status = 200, body = String)))]
async fn fail(Path(_key): Path<String>) -> ApiError {
    ApiError::from_code(ErrorCode::Conflict).with_detail("The action failed.")
}

#[utoipa::path(post, path = "/w/{key}:echo", operation_id = "w_echo",
    params(("key" = String, Path)), responses((status = 200, body = String)))]
async fn echo(OriginalUri(uri): OriginalUri, request: Request) -> String {
    format!("{uri}|{}", request.uri())
}

fn api() -> ApiRouter<()> {
    ApiRouter::new()
        .routes(routes!(item_get, item_post))
        .routes(routes!(stop))
        .routes(routes!(stop_struct))
        .routes(routes!(stop_nested))
        .routes(routes!(collection_query))
        .routes(routes!(fail))
        .routes(routes!(echo))
}

fn parts() -> ApiParts<()> {
    api().split().unwrap()
}

fn app() -> support::Wrapt {
    let ApiParts { router, routes, .. } = parts();
    wrapt_routes(router, &routes)
}

fn post(path: &str) -> Request {
    Request::builder()
        .method("POST")
        .uri(path)
        .body(axum::body::Body::empty())
        .unwrap()
}

async fn text(res: Response) -> String {
    String::from_utf8(body_bytes(res).await.to_vec()).unwrap()
}

// --- routing through the full stack ---------------------------------------------------------

#[tokio::test]
async fn item_routes_still_work_next_to_actions() {
    let h = app();
    let res = send(&h.app, support::get("/w/T-1")).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(text(res).await, "get:T-1");
    let res = send(&h.app, post("/w/T-1")).await;
    assert_eq!(text(res).await, "post:T-1");
}

#[tokio::test]
async fn an_action_reaches_its_handler_with_a_scalar_path() {
    let res = send(&app().app, post("/w/T-1:stop")).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(text(res).await, "stop:T-1");
}

#[tokio::test]
async fn an_action_extracts_a_path_struct() {
    let res = send(&app().app, post("/v/T-2:stop")).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(text(res).await, "struct:T-2");
}

#[tokio::test]
async fn a_nested_template_extracts_both_parameters_once() {
    let res = send(&app().app, post("/t/WG-7/parts/p-3:stop")).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(text(res).await, "nested:WG-7:p-3");
}

#[tokio::test]
async fn an_unknown_method_on_an_action_is_405_with_allow() {
    let h = app();
    let res = send(&h.app, support::get("/w/T-1:stop")).await;
    support::assert_problem(405, "method_not_allowed", &res);
    assert_eq!(header_str(&res, "allow"), "POST");
    let body = body_json(res).await;
    assert_eq!(body["code"], "method_not_allowed");
    assert_eq!(body["instance"], "/w/T-1:stop");
}

#[tokio::test]
async fn an_unregistered_suffix_reaches_the_item_route_with_the_full_key() {
    let h = app();
    let res = send(&h.app, post("/w/T-1:nope")).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(text(res).await, "post:T-1:nope");
    let res = send(&h.app, support::get("/w/stripe:acme:cus_1")).await;
    assert_eq!(text(res).await, "get:stripe:acme:cus_1");
}

#[tokio::test]
async fn a_key_with_colons_can_take_an_action() {
    let res = send(&app().app, post("/w/stripe:acme:cus_1:stop")).await;
    assert_eq!(text(res).await, "stop:stripe:acme:cus_1");
}

#[tokio::test]
async fn an_empty_key_is_not_an_action() {
    // No key before the colon: it is the item route with the key `:stop`, not the action.
    let res = send(&app().app, post("/w/:stop")).await;
    assert_eq!(text(res).await, "post::stop");
}

#[tokio::test]
async fn a_collection_method_is_a_plain_static_route() {
    let res = send(&app().app, post("/w:query")).await;
    assert_eq!(text(res).await, "query");
}

#[tokio::test]
async fn the_query_string_survives_and_original_uri_stays_public() {
    let res = send(&app().app, post("/w/T-1:echo?a=1&b=2")).await;
    assert_eq!(
        text(res).await,
        "/w/T-1:echo?a=1&b=2|/w/T-1/__wrapt_action__/echo?a=1&b=2"
    );
}

#[tokio::test]
async fn the_internal_path_is_not_a_public_address() {
    let h = app();
    for path in [
        "/w/T-1/__wrapt_action__/stop",
        "/w/T-1/__wrapt_action__/stop?x=1",
        "/w/T-1/__wrapt_action__/nope",
        "/__wrapt_action__/stop",
    ] {
        let mut req = post(path);
        req.headers_mut().insert(
            "x-request-id",
            "0192f1a0-0000-7000-8000-000000000001".parse().unwrap(),
        );
        let res = send(&h.app, req).await;
        support::assert_problem(404, "not_found", &res);
        assert_eq!(
            header_str(&res, "x-request-id"),
            "0192f1a0-0000-7000-8000-000000000001"
        );
        assert_eq!(header_str(&res, "x-content-type-options"), "nosniff");
        assert!(res.headers().contains_key(header::CONTENT_SECURITY_POLICY));
        assert_eq!(header_str(&res, "referrer-policy"), "no-referrer");
        let body = body_json(res).await;
        assert_eq!(body["code"], "not_found");
        assert_eq!(body["request_id"], "0192f1a0-0000-7000-8000-000000000001");
        let instance = path.split('?').next().unwrap();
        assert_eq!(body["instance"], instance);
    }
}

#[tokio::test]
async fn a_problem_from_an_action_handler_carries_the_public_path() {
    let res = send(&app().app, post("/w/T-1:fail")).await;
    support::assert_problem(409, "conflict", &res);
    let body = body_json(res).await;
    assert_eq!(body["instance"], "/w/T-1:fail");
}

// --- the document and the table -------------------------------------------------------------

#[test]
fn the_document_keeps_public_paths_and_no_internal_path() {
    let ApiParts { openapi, .. } = parts();
    let doc = serde_json::to_value(&openapi).unwrap();
    let paths = doc["paths"].as_object().unwrap();
    for expected in [
        "/w/{key}",
        "/w/{key}:stop",
        "/w:query",
        "/t/{thing}/parts/{part}:stop",
    ] {
        assert!(paths.contains_key(expected), "{expected} in {paths:?}");
    }
    assert!(paths["/w/{key}"]["get"].is_object());
    assert!(paths["/w/{key}"]["post"].is_object());
    assert!(paths["/w/{key}:stop"]["post"].is_object());
    assert!(paths["/w:query"]["post"].is_object());
    assert!(!doc.to_string().contains("__wrapt_action__"));
}

#[test]
fn the_route_table_lists_public_and_internal_templates() {
    let ApiParts { routes, .. } = parts();
    let stop = routes
        .actions()
        .iter()
        .find(|a| a.public == "/w/{key}:stop")
        .expect("the stop action");
    assert_eq!(stop.internal, "/w/{key}/__wrapt_action__/stop");
    assert_eq!(stop.action, "stop");
    let nested = routes
        .actions()
        .iter()
        .find(|a| a.action == "stop" && a.public.starts_with("/t/"))
        .unwrap();
    assert_eq!(
        nested.internal,
        "/t/{thing}/parts/{part}/__wrapt_action__/stop"
    );
    // Plain routes and collection methods are not actions.
    assert!(routes.actions().iter().all(|a| a.public != "/w/{key}"));
    assert!(routes.actions().iter().all(|a| a.public != "/w:query"));
    assert_eq!(
        routes.public_template("/w/{key}/__wrapt_action__/stop"),
        Some("/w/{key}:stop")
    );
}

#[tokio::test]
async fn an_inner_layer_sees_the_public_operation_path() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let recorder = seen.clone();
    let ApiParts { router, routes, .. } = api().split().unwrap();
    // Added before `apply`, so it runs inside the request-context layer, like rate limiting.
    let router = router.layer(from_fn(move |req: Request, next: Next| {
        let recorder = recorder.clone();
        async move {
            let info = req.extensions().get::<RequestInfo>().cloned().unwrap();
            recorder.lock().unwrap().push(info.operation.0);
            next.run(req).await
        }
    }));
    let h = wrapt_routes(router, &routes);
    for path in [
        "/w/T-1:stop",
        "/v/T-1:stop",
        "/t/a/parts/b:stop",
        "/w:query",
    ] {
        let res = send(&h.app, post(path)).await;
        assert_eq!(res.status(), StatusCode::OK, "{path}");
    }
    let res = send(&h.app, support::get("/w/T-1")).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        *seen.lock().unwrap(),
        [
            "/w/{key}:stop",
            "/v/{key}:stop",
            "/t/{thing}/parts/{part}:stop",
            "/w:query",
            "/w/{key}"
        ]
    );
}

#[tokio::test]
async fn nesting_prefixes_routes_the_document_and_the_table() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let recorder = seen.clone();
    let ApiParts {
        router,
        openapi,
        routes,
    } = ApiRouter::<()>::new()
        .nest("/api/v1", api())
        .split()
        .unwrap();
    let router = router.layer(from_fn(move |req: Request, next: Next| {
        let recorder = recorder.clone();
        async move {
            let info = req.extensions().get::<RequestInfo>().cloned().unwrap();
            recorder.lock().unwrap().push(info.operation.0);
            next.run(req).await
        }
    }));

    let doc = serde_json::to_value(&openapi).unwrap();
    let paths = doc["paths"].as_object().unwrap();
    assert!(paths.contains_key("/api/v1/w/{key}:stop"));
    assert!(paths.contains_key("/api/v1/w:query"));
    assert!(!paths.contains_key("/w/{key}:stop"));
    let stop = routes
        .actions()
        .iter()
        .find(|a| a.action == "stop" && a.public.contains("/w/"))
        .unwrap();
    assert_eq!(stop.public, "/api/v1/w/{key}:stop");
    assert_eq!(stop.internal, "/api/v1/w/{key}/__wrapt_action__/stop");

    let h = wrapt_routes(router, &routes);
    let res = send(&h.app, post("/api/v1/w/T-1:stop")).await;
    assert_eq!(text(res).await, "stop:T-1");
    let res = send(&h.app, post("/api/v1/w/T-1:fail")).await;
    assert_eq!(body_json(res).await["instance"], "/api/v1/w/T-1:fail");
    let res = send(&h.app, post("/w/T-1:stop")).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        seen.lock().unwrap()[0],
        "/api/v1/w/{key}:stop",
        "the operation of a nested action is the full public template"
    );
}

#[tokio::test]
async fn merged_routers_register_every_route() {
    let a = ApiRouter::<()>::new().routes(routes!(stop));
    let b = ApiRouter::<()>::new().routes(routes!(stop_struct));
    let ApiParts { router, routes, .. } = a.merge(b).split().unwrap();
    assert_eq!(routes.actions().len(), 2);
    let h = wrapt_routes(router, &routes);
    assert_eq!(text(send(&h.app, post("/w/1:stop")).await).await, "stop:1");
    assert_eq!(
        text(send(&h.app, post("/v/2:stop")).await).await,
        "struct:2"
    );
}

#[test]
fn a_duplicate_path_across_routers_is_an_error_naming_both() {
    #[utoipa::path(post, path = "/w/{key}:stop", operation_id = "w_stop_again",
        params(("key" = String, Path)), responses((status = 200, body = String)))]
    async fn stop_again(Path(_key): Path<String>) {}

    let err = ApiRouter::<()>::new()
        .routes(routes!(stop))
        .merge(ApiRouter::new().routes(routes!(stop_again)))
        .split()
        .unwrap_err();
    let message = err.to_string();
    assert!(matches!(err, RouterError::DuplicatePath { .. }), "{err:?}");
    assert!(message.contains("/w/{key}:stop"), "{message}");
    assert!(message.contains("w_stop"), "{message}");
    assert!(message.contains("w_stop_again"), "{message}");
}

#[test]
fn a_duplicate_path_inside_one_router_is_an_error() {
    let err = ApiRouter::<()>::new()
        .routes(routes!(stop))
        .routes(routes!(stop))
        .split()
        .unwrap_err();
    assert!(matches!(err, RouterError::DuplicatePath { .. }), "{err:?}");
}

#[test]
fn a_duplicate_operation_id_across_routers_is_an_error_naming_both() {
    #[utoipa::path(post, path = "/other/{key}:stop", operation_id = "w_stop",
        params(("key" = String, Path)), responses((status = 200, body = String)))]
    async fn other_stop(Path(_key): Path<String>) {}

    let err = ApiRouter::<()>::new()
        .routes(routes!(stop))
        .merge(ApiRouter::new().routes(routes!(other_stop)))
        .split()
        .unwrap_err();
    let message = err.to_string();
    assert!(
        matches!(&err, RouterError::DuplicateOperationId { id, .. } if id == "w_stop"),
        "{err:?}"
    );
    assert!(message.contains("/w/{key}:stop"), "{message}");
    assert!(message.contains("/other/{key}:stop"), "{message}");
}

#[test]
fn a_duplicate_operation_id_inside_one_routes_tuple_is_an_error() {
    // Two methods on one path, one `operationId`.
    #[utoipa::path(post, path = "/w/{key}", operation_id = "w_get",
        params(("key" = String, Path)), responses((status = 200, body = String)))]
    async fn same_id_post(Path(key): Path<String>) -> String {
        key
    }

    let err = ApiRouter::<()>::new()
        .routes(routes!(item_get, same_id_post))
        .split()
        .unwrap_err();
    assert!(
        matches!(&err, RouterError::DuplicateOperationId { id, .. } if id == "w_get"),
        "{err:?}"
    );
}

#[test]
fn the_same_path_with_different_methods_in_two_routers_merges() {
    let ApiParts {
        routes, openapi, ..
    } = ApiRouter::<()>::new()
        .routes(routes!(item_get))
        .merge(ApiRouter::new().routes(routes!(item_post)))
        .split()
        .unwrap();
    assert!(routes.actions().is_empty());
    let doc = serde_json::to_value(&openapi).unwrap();
    assert!(doc["paths"]["/w/{key}"]["get"].is_object());
    assert!(doc["paths"]["/w/{key}"]["post"].is_object());
}

#[test]
fn a_parameter_segment_with_a_bad_suffix_is_an_error_not_a_panic() {
    #[utoipa::path(post, path = "/w/{key}:Bad_name", operation_id = "w_bad",
        params(("key" = String, Path)), responses((status = 200, body = String)))]
    async fn bad(Path(_key): Path<String>) {}

    let err = ApiRouter::<()>::new()
        .routes(routes!(bad))
        .split()
        .unwrap_err();
    assert!(matches!(err, RouterError::InvalidPath { .. }), "{err:?}");
    assert!(err.to_string().contains("/w/{key}:Bad_name"));
}

#[test]
fn an_action_must_be_the_last_segment() {
    #[utoipa::path(post, path = "/w/{key}:stop/parts", operation_id = "w_mid",
        params(("key" = String, Path)), responses((status = 200, body = String)))]
    async fn mid(Path(_key): Path<String>) {}

    let err = ApiRouter::<()>::new()
        .routes(routes!(mid))
        .split()
        .unwrap_err();
    assert!(matches!(err, RouterError::InvalidPath { .. }), "{err:?}");
}

#[tokio::test]
async fn with_state_and_layer_pass_through() {
    use axum::extract::State;

    #[utoipa::path(post, path = "/s/{key}:go", operation_id = "s_go",
        params(("key" = String, Path)), responses((status = 200, body = String)))]
    async fn go(State(name): State<&'static str>, Path(key): Path<String>) -> String {
        format!("{name}:{key}")
    }

    let router: ApiRouter<&'static str> = ApiRouter::new().routes(routes!(go));
    let ApiParts { router, routes, .. } = router
        .layer(from_fn(|req: Request, next: Next| async move {
            let mut res = next.run(req).await;
            res.headers_mut()
                .insert("x-layered", "yes".parse().unwrap());
            res
        }))
        .with_state("fictional")
        .split()
        .unwrap();
    let h = wrapt_routes(router, &routes);
    let res = send(&h.app, post("/s/k1:go")).await;
    assert_eq!(header_str(&res, "x-layered"), "yes");
    assert_eq!(text(res).await, "fictional:k1");
}

// --- schema names ---------------------------------------------------------------------------

mod one {
    #[derive(serde::Serialize, utoipa::ToSchema)]
    pub struct Payload {
        pub a: String,
    }
}
mod two {
    #[derive(serde::Serialize, utoipa::ToSchema)]
    pub struct Payload {
        pub b: i64,
    }
}

#[utoipa::path(get, path = "/p", operation_id = "p_get", responses((status = 200, body = one::Payload)))]
async fn p_get() -> axum::Json<one::Payload> {
    axum::Json(one::Payload { a: String::new() })
}

#[utoipa::path(post, path = "/p", operation_id = "p_post", responses((status = 200, body = two::Payload)))]
async fn p_post() -> axum::Json<two::Payload> {
    axum::Json(two::Payload { b: 0 })
}

#[test]
fn two_types_with_one_schema_name_in_one_routes_tuple_are_an_error() {
    let err = ApiRouter::<()>::new()
        .routes(routes!(p_get, p_post))
        .split()
        .unwrap_err();
    assert!(
        matches!(&err, RouterError::DuplicateSchema { name, .. } if name == "Payload"),
        "{err:?}"
    );
}
