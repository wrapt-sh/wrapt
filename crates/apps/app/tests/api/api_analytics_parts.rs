//! `GET /api/v1/analytics/parts` (ADR-0133 section 6): what the setups of the analytics plugins ask
//! before they ask an administrator anything.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use axum::http::{HeaderMap, StatusCode};
use axum::{Json, Router, routing::get};
use serde_json::{Value, json};
use wrapt_app::ProcessRole;
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_testkit::TestDb;

use crate::support::admin::check;
use crate::support::settings::SettingsApi;
use crate::support::{self, build_on, config, grant_platform_roles};

const PATH: &str = "/api/v1/analytics/parts";
const TOKEN: &str = "test-only-token-0123456789abcdef-0123";

/// A port nothing listens on.
const NOBODY: &str = "http://127.0.0.1:9";

/// The service that calculates revenue, as far as the report asks it: any run is unknown to it, and
/// it says so only to whoever has the token.
async fn revenue_service() -> String {
    let run = async |headers: HeaderMap| {
        let given = headers.get("authorization").and_then(|v| v.to_str().ok());
        if given == Some(&format!("Bearer {TOKEN}")) {
            (
                StatusCode::NOT_FOUND,
                Json(json!({"error": "unknown_run", "message": ""})),
            )
        } else {
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": "unauthorized", "message": ""})),
            )
        }
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().route("/runs/{id}", get(run));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

async fn api(settings: &[(&str, &str)]) -> SettingsApi {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let config = config(&test, settings);
    SettingsApi::on(build_on(test, config, ProcessRole::Server, vec![]).await).await
}

async fn report(api: &SettingsApi) -> Value {
    check(api, api.maya.request("GET", PATH, None), PATH, 200).await
}

fn revenue<'a>(url: &'a str, token: &'a str) -> [(&'a str, &'a str); 3] {
    [
        ("WRAPT__REVENUE__DBT__RUNNER", "service"),
        ("WRAPT__REVENUE__DBT__URL", url),
        ("WRAPT__REVENUE__DBT__TOKEN", token),
    ]
}

#[tokio::test]
async fn a_normal_installation_has_no_parts_and_only_administrators_are_told() {
    let api = api(&[]).await;
    check(&api, support::get(PATH), PATH, 401).await;
    check(&api, api.tom.request("GET", PATH, None), PATH, 403).await;
    assert_eq!(
        report(&api).await,
        json!({"store": "missing", "revenue": "missing"})
    );
}

#[tokio::test]
async fn parts_that_are_set_up_and_do_not_answer_are_unreachable() {
    let mut settings = revenue(NOBODY, TOKEN).to_vec();
    settings.extend([
        ("WRAPT__CLICKHOUSE__URL", NOBODY),
        ("WRAPT__CLICKHOUSE__USER", "nobody"),
        ("WRAPT__CLICKHOUSE__PASSWORD", "test-only"),
    ]);
    let api = api(&settings).await;
    assert_eq!(
        report(&api).await,
        json!({"store": "unreachable", "revenue": "unreachable"})
    );
}

#[tokio::test]
async fn a_service_that_refuses_the_token_is_not_ready() {
    let url = revenue_service().await;
    let api = api(&revenue(&url, "another-token-0123456789abcdef-012345")).await;
    assert_eq!(report(&api).await["revenue"], "unreachable");
}

#[tokio::test]
async fn both_parts_are_ready_when_they_answer() {
    let Some(ch) = TestClickHouse::require("analytics_parts") else {
        return;
    };
    let url = revenue_service().await;
    let mut settings = revenue(&url, TOKEN).to_vec();
    settings.extend([
        ("WRAPT__CLICKHOUSE__URL", ch.config().url.as_str()),
        ("WRAPT__CLICKHOUSE__USER", ch.config().user.as_str()),
        ("WRAPT__CLICKHOUSE__PASSWORD", ch.config().password.expose()),
    ]);
    let api = api(&settings).await;
    assert_eq!(
        report(&api).await,
        json!({"store": "ready", "revenue": "ready"})
    );
}
