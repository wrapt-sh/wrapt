//! The catalog REST routes through the layered HTTP stack (ADR-0004, ADR-0111, CP0): the page
//! and the problem reasons, for a caller without `dc:revenue`.
//! Needs `WRAPT_TEST_CLICKHOUSE_*` (skipped without it).

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::Value;
use uuid::Uuid;
use wrapt_core::auth::Authenticated;
#[allow(non_upper_case_globals)]
const Revenue: wrapt_core::principal::DataClass = wrapt_core::principal::DataClass::Revenue;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{HttpApp, HttpConfig, HttpContext, layers};
use wrapt_testkit::manual_clock;

use crate::mapping::put;
use crate::support::{World, classes, member, user};

use wrapt_revenue::raw::Table;

const PRICES: &str =
    include_str!("../../../../../services/integrations/stripe/fixtures/acacia/prices.json");
const PRODUCTS: &str =
    include_str!("../../../../../services/integrations/stripe/fixtures/acacia/products.json");

fn fixture(list: &str, n: u32, kind: &str) -> Value {
    let id = format!("{kind}_DT7aFixture{n:04}");
    serde_json::from_str::<Vec<Value>>(list)
        .unwrap()
        .into_iter()
        .find(|p| p["id"] == id.as_str())
        .unwrap()
}

fn caller(principal: Principal) -> Authenticated {
    Authenticated {
        principal: Arc::new(principal),
        credential_id: Uuid::now_v7(),
        access_fingerprint: "fp-fictional".to_owned(),
        csrf_token: None,
    }
}

fn app(w: &World) -> HttpApp {
    let parts = wrapt_revenue::routes(w.deps.clone()).split().unwrap();
    let auth = StaticAuthenticator::new()
        .with_token("member", caller(member(&[])))
        .with_token("holder", caller(member(&[Revenue])))
        .with_token(
            "guest",
            caller(Principal::new(user(1), Role::Guest, PrincipalKind::Session)),
        );
    let cx = HttpContext::new(
        HttpConfig::new("https://wrapt.example"),
        Arc::new(auth),
        manual_clock(),
    );
    let _ = classes(&[]);
    layers::apply(parts.router, &parts.routes, Arc::new(cx))
}

async fn get(app: &HttpApp, token: &str, path: &str) -> (u16, Value) {
    let req = Request::builder()
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let res = tower::ServiceExt::oneshot(app.clone(), req).await.unwrap();
    let status = res.status().as_u16();
    let bytes = http_body_util::BodyExt::collect(res.into_body())
        .await
        .unwrap()
        .to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn world(name: &str, sources: usize) -> Option<World> {
    let w = World::with_clickhouse(name).await?;
    w.gate(true).await;
    for i in 0..sources {
        let source = w
            .bare_source(if i == 0 { "toucan" } else { "second" })
            .await;
        if i == 0 {
            for n in 1..=3 {
                put(&w, &source, Table::Products, &fixture(PRODUCTS, n, "prod")).await;
            }
            for n in 1..=9 {
                put(&w, &source, Table::Prices, &fixture(PRICES, n, "price")).await;
            }
        }
    }
    Some(w)
}

#[tokio::test]
async fn the_routes_serve_the_catalog_without_the_data_class() {
    let Some(w) = world("cat_rest", 1).await else {
        return;
    };
    let app = app(&w);
    let (status, page) = get(
        &app,
        "member",
        "/api/v1/revenue/catalog/prices?currency=usd",
    )
    .await;
    assert_eq!(status, 200, "{page}");
    let items = page["items"].as_array().unwrap();
    assert!(!items.is_empty());
    assert!(page.get("next_cursor").is_some() || page["next_cursor"].is_null());
    let id = items[0]["price_id"].as_str().unwrap().to_owned();
    // Paging by cursor.
    let (status, first) = get(
        &app,
        "member",
        "/api/v1/revenue/catalog/prices?currency=usd&limit=1",
    )
    .await;
    assert_eq!(status, 200);
    let cursor = first["next_cursor"].as_str().unwrap();
    let (status, second) = get(
        &app,
        "member",
        &format!("/api/v1/revenue/catalog/prices?currency=usd&limit=1&cursor={cursor}"),
    )
    .await;
    assert_eq!(status, 200);
    assert_ne!(
        first["items"][0]["price_id"],
        second["items"][0]["price_id"]
    );
    let (status, one) = get(
        &app,
        "member",
        &format!("/api/v1/revenue/catalog/prices/{id}?currency=usd"),
    )
    .await;
    assert_eq!(status, 200, "{one}");
    assert_eq!(one["price_id"], id.as_str());
    let (status, products) = get(&app, "member", "/api/v1/revenue/catalog/products").await;
    assert_eq!(status, 200);
    assert!(!products["items"].as_array().unwrap().is_empty());
    let (status, _) = get(&app, "member", "/api/v1/revenue/catalog/prices/price_nope").await;
    assert_eq!(status, 404);
    // The same caller is refused the revenue figures, as a 403 data_class_required.
    for path in ["/api/v1/revenue/summary", "/api/v1/revenue/customers"] {
        let (status, problem) = get(&app, "member", path).await;
        assert_eq!(status, 403, "{path}");
        assert_eq!(problem["reason"], "data_class_required");
    }
    // A guest does not see the module.
    let (status, _) = get(&app, "guest", "/api/v1/revenue/catalog/prices").await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn the_state_of_the_catalog_tells_not_installed_from_not_connected() {
    let Some(w) = world("cat_rest_state", 2).await else {
        return;
    };
    let path = "/api/v1/revenue/catalog";
    let (status, state) = get(&app(&w), "member", path).await;
    assert_eq!(status, 200, "{state}");
    assert_eq!(state["available"], true);
    let keys: Vec<&str> = state["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, ["second", "toucan"]);
    assert!(!state["sources"][0]["label"].as_str().unwrap().is_empty());
    let (status, _) = get(&app(&w), "guest", path).await;
    assert_eq!(status, 404);

    let Some(empty) = world("cat_rest_state_none", 0).await else {
        return;
    };
    let (_, state) = get(&app(&empty), "member", path).await;
    assert_eq!(state, serde_json::json!({"available": true, "sources": []}));
}

#[tokio::test]
async fn the_routes_report_an_ambiguous_or_missing_source() {
    let Some(w) = world("cat_rest_src", 2).await else {
        return;
    };
    let app = app(&w);
    let (status, problem) = get(&app, "member", "/api/v1/revenue/catalog/prices").await;
    assert_eq!(status, 409);
    assert_eq!(problem["reason"], "source_ambiguous");
    let (status, problem) = get(&app, "member", "/api/v1/revenue/catalog/products").await;
    assert_eq!(
        (status, &problem["reason"]),
        (409, &Value::from("source_ambiguous"))
    );
    let Some(empty) = world("cat_rest_none", 0).await else {
        return;
    };
    let app = self::app(&empty);
    let (status, problem) = get(&app, "member", "/api/v1/revenue/catalog/prices").await;
    assert_eq!(status, 409);
    assert_eq!(problem["reason"], "no_source");
}
