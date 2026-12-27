//! Router-level tests of the search route: parameter parsing, the problem shapes and the
//! authentication and scope gates, through the standard layer stack with fictional callers.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, header};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use tower::ServiceExt as _;
use uuid::Uuid;
use wrapt_core::auth::Authenticated;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::Clock;
use wrapt_graph::{Graph, GraphRegistry};
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{HttpApp, HttpConfig, HttpContext, layers, openapi, problems};
use wrapt_testkit::{TestDb, manual_clock};

use super::*;

struct Api {
    _test: TestDb,
    app: HttpApp,
    doc: Value,
}

fn caller(principal: Principal) -> Authenticated {
    Authenticated {
        principal: Arc::new(principal),
        credential_id: Uuid::now_v7(),
        access_fingerprint: "fp-fictional".to_owned(),
        csrf_token: None,
    }
}

async fn api() -> Api {
    let test = TestDb::new().await.unwrap();
    let graph = Graph::new(GraphRegistry::builder().build().unwrap());
    let parts = routes(SearchDeps {
        db: test.db().clone(),
        graph,
        projects: None,
    })
    .split()
    .unwrap();
    let doc = openapi::finish(parts.openapi);
    let doc_json = serde_json::to_value(&doc).unwrap();
    let router = parts
        .router
        .merge(problems::router())
        .merge(openapi::spec_route(doc));
    let user = UserId::from_uuid(Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0001));
    let auth = StaticAuthenticator::new()
        .with_token(
            "tok-ann",
            caller(Principal::new(user, Role::Member, PrincipalKind::Pat)),
        )
        .with_token(
            "tok-ann-tasks",
            caller(
                Principal::new(user, Role::Member, PrincipalKind::Pat)
                    .with_scopes(["tasks:read".parse().unwrap()].into_iter().collect()),
            ),
        );
    let clock: Arc<dyn Clock> = manual_clock();
    // The `expensive` class (5 a second per principal) is the app's business; these tests send
    // many requests in no time.
    let mut config = HttpConfig::new("https://wrapt.example");
    config.rate_limits.expensive = wrapt_http::ratelimit::RateQuota::new(1000, 1, 1000);
    let cx = Arc::new(HttpContext::new(config, Arc::new(auth), clock));
    Api {
        _test: test,
        app: layers::apply(router, &parts.routes, cx),
        doc: doc_json,
    }
}

struct Reply {
    status: u16,
    body: Value,
}

impl Api {
    /// One request.
    async fn get(&self, query: &str, token: Option<&str>) -> Reply {
        let mut req = Request::builder().uri(format!("/api/v1/search{query}"));
        if let Some(token) = token {
            req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let res = self
            .app
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = res.status().as_u16();
        let bytes = http_body_util::BodyExt::collect(res.into_body())
            .await
            .unwrap()
            .to_bytes();
        Reply {
            status,
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        }
    }
}

fn facets(value: &Value) -> String {
    URL_SAFE_NO_PAD.encode(serde_json::to_vec(value).unwrap())
}

#[tokio::test]
async fn the_document_declares_the_operation_and_every_parameter() {
    let api = api().await;
    let op = &api.doc["paths"]["/api/v1/search"]["get"];
    assert_eq!(op["operationId"], "search_query");
    assert_eq!(op["tags"], json!(["search"]));
    let names: Vec<&str> = op["parameters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "q", "kinds", "facets", "mode", "group", "limit", "cursor", "project"
        ]
    );
    let q = &op["parameters"][0];
    assert_eq!(q["required"], true);
    assert_eq!(q["in"], "query");
    assert!(op["responses"]["200"].is_object());
}

#[tokio::test]
async fn no_credentials_is_401_and_a_token_without_search_scope_is_403() {
    let api = api().await;
    let r = api.get("?q=pilot", None).await;
    assert_eq!(
        (r.status, r.body["code"].as_str()),
        (401, Some("unauthenticated"))
    );
    let r = api.get("?q=pilot", Some("tok-ann-tasks")).await;
    assert_eq!(
        (r.status, r.body["code"].as_str()),
        (403, Some("forbidden"))
    );
}

#[tokio::test]
async fn a_valid_request_answers_the_documented_empty_shape() {
    let api = api().await;
    let r = api.get("?q=pilot&kinds=widget", Some("tok-ann")).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.body["groups"].is_array(), "{}", r.body);
    assert_eq!(r.body["next_cursor"], Value::Null);
    assert_eq!(r.body["truncated"], false);
}

#[tokio::test]
async fn parameter_errors_are_invalid_query_with_the_pointer() {
    let api = api().await;
    let bad_facets = facets(&json!({"or": []}));
    let cases: Vec<(String, &str)> = vec![
        (String::new(), "/q"),
        ("?q=".to_owned(), "/q"),
        ("?q=a&kinds=".to_owned(), "/kinds"),
        ("?q=a&kinds=Bad".to_owned(), "/kinds/0"),
        ("?q=a&nope=1".to_owned(), "/nope"),
        ("?q=a&q=b".to_owned(), "/q"),
        ("?q=a&limit=2&limit=3".to_owned(), "/limit"),
        ("?q=a&mode=hybrid".to_owned(), "/mode"),
        ("?q=a&mode=fuzzy".to_owned(), "/mode"),
        ("?q=a&group=bucket".to_owned(), "/group"),
        ("?q=a&limit=abc".to_owned(), "/limit"),
        ("?q=a&limit=21".to_owned(), "/limit"),
        ("?q=a&group=none&limit=101".to_owned(), "/limit"),
        ("?q=a&group=kind&cursor=x".to_owned(), "/cursor"),
        ("?q=a&facets=***".to_owned(), "/facets"),
        (format!("?q=a&facets={bad_facets}"), "/facets"),
        (
            format!("?q=a&facets={}", URL_SAFE_NO_PAD.encode(b"not json")),
            "/facets",
        ),
        ("?q=a&group=none&cursor=%25%25".to_owned(), "/cursor"),
    ];
    for (query, pointer) in cases {
        let r = api.get(&query, Some("tok-ann")).await;
        assert_eq!(r.status, 400, "{query}: {}", r.body);
        assert_eq!(r.body["code"], "invalid_query", "{query}: {}", r.body);
        assert_eq!(
            r.body["errors"][0]["pointer"], pointer,
            "{query}: {}",
            r.body
        );
    }
}

#[tokio::test]
async fn unknown_and_repeated_parameters_say_so() {
    let api = api().await;
    let r = api.get("?q=a&nope=1", Some("tok-ann")).await;
    assert!(
        r.body["detail"]
            .as_str()
            .unwrap()
            .contains("unknown parameter")
    );
    let r = api.get("?q=a&q=b", Some("tok-ann")).await;
    assert!(
        r.body["detail"]
            .as_str()
            .unwrap()
            .contains("given more than once")
    );
}

#[tokio::test]
async fn the_project_parameter_is_read_once_and_needs_the_directory() {
    let api = api().await;
    let r = api.get("?q=a&project=all", Some("tok-ann")).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = api.get("?q=a&project=halcyon", Some("tok-ann")).await;
    assert_eq!(r.status, 503, "{}: no directory is wired here", r.body);
    let r = api.get("?q=a&project=x&project=y", Some("tok-ann")).await;
    assert_eq!(r.status, 400);
    assert!(
        r.body["detail"]
            .as_str()
            .unwrap()
            .contains("given more than once")
    );
    let request = parse_query("q=a&project=halcyon").unwrap();
    assert_eq!(request.project.as_deref(), Some("halcyon"));
    assert_eq!(parse_query("q=a").unwrap().project, None);
}

#[tokio::test]
async fn valid_facets_in_either_padding_parse() {
    let api = api().await;
    let filter = json!({"and": [{"field": "status", "op": "eq", "value": "open"}]});
    let unpadded = facets(&filter);
    let padded =
        base64::engine::general_purpose::URL_SAFE.encode(serde_json::to_vec(&filter).unwrap());
    for f in [unpadded, padded] {
        let r = api.get(&format!("?q=a&facets={f}"), Some("tok-ann")).await;
        assert_eq!(r.status, 200, "{}", r.body);
    }
}
