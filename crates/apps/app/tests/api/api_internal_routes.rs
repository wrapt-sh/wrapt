//! `AppBuilder::internal_routes_with` (AG6a G2): a module's routes under `/api/internal` are
//! served on the sandbox listener, inside the standard layers, and are absent from the public
//! listener and from the OpenAPI document; `AppBuilder::agent_alarm` accepts one hook. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, header};
use axum::routing::{get, post};
use serde_json::{Value, json};
use support::{
    TestApp, body_json, body_text, build_on, config, grant_platform_roles, http_app,
    load_fixture_people, send,
};
use wrapt_app::{AppBuilder, ProcessRole};
use wrapt_core::Ctx;
use wrapt_core::alarm::{AgentAlarm, AgentAlarmKind};
use wrapt_core::principal::Scope;
use wrapt_identity::CreateServiceAccount;
use wrapt_testkit::TestDb;

const SANDBOX_LISTEN: &str = "127.0.0.1:18082";

struct NoAlarm;

impl AgentAlarm for NoAlarm {
    fn raise(&self, _cx: &Ctx, _kind: AgentAlarmKind) {}
}

fn module_routes(app: &mut AppBuilder) {
    app.internal_routes_with(|platform| {
        Router::new()
            .route("/fictional/ping", get(ping))
            .route("/fictional/echo", post(ping))
            .with_state(platform.env_name.clone())
    });
}

async fn ping(State(env): State<String>, cx: wrapt_http::Ctx) -> axum::Json<Value> {
    axum::Json(json!({"env": env, "kind": format!("{:?}", cx.principal().kind)}))
}

async fn app_with(extra: Vec<support::Adapter>, listen: Option<&str>) -> TestApp {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let settings: Vec<(&str, &str)> = listen
        .map(|l| vec![("WRAPT__SERVER__SANDBOX_LISTEN", l)])
        .unwrap_or_default();
    let cfg = config(&test, &settings);
    let t = build_on(test, cfg, ProcessRole::Server, extra).await;
    load_fixture_people(&t).await;
    t
}

async fn service_account(t: &TestApp) -> wrapt_identity::CreatedServiceAccount {
    t.app
        .platform
        .identity
        .service_accounts()
        .create(
            &Ctx::system("test", t.clock.clone()),
            CreateServiceAccount {
                name: "control-plane".to_owned(),
                scopes: vec!["sandbox:admin".parse::<Scope>().unwrap()],
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
}

fn get_req(path: &str, token: Option<&str>) -> Request<Body> {
    let mut b = Request::builder().method("GET").uri(path);
    if let Some(t) = token {
        b = b.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    b.body(Body::empty()).unwrap()
}

#[tokio::test]
async fn a_module_route_is_served_on_the_sandbox_listener_only() {
    let t = app_with(vec![Box::new(module_routes)], Some(SANDBOX_LISTEN)).await;
    // The same account is the egress tier's: it lists it, so AG3's routes answer it.
    let account = service_account(&t).await;
    let t = support::rebuild_with(
        t,
        &[("WRAPT__SERVER__SANDBOX_LISTEN", SANDBOX_LISTEN)],
        vec![Box::new(module_routes)],
        |cfg| cfg.sandbox.egress_accounts = vec![account.id],
    )
    .await;
    let token = account.token;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let public = http_app(&t);

    // Sandbox listener: served, inside the standard layers (authentication runs; the principal is
    // the service account), next to AG3's routes.
    let res = send(
        &sandbox,
        get_req("/api/internal/fictional/ping", Some(&token)),
        None,
    )
    .await;
    assert_eq!(res.status(), 200);
    assert!(res.headers().contains_key("x-request-id"));
    let body = body_json(res).await;
    assert_eq!(body["kind"], "ServiceAccount");
    assert_eq!(body["env"], t.app.platform.env_name);
    let anonymous = send(
        &sandbox,
        get_req("/api/internal/fictional/ping", None),
        None,
    )
    .await;
    assert_eq!(anonymous.status(), 401, "the Ctx extractor wants a caller");
    let bad = send(
        &sandbox,
        get_req("/api/internal/fictional/ping", Some("hrn_sat_not-a-token")),
        None,
    )
    .await;
    assert_eq!(
        bad.status(),
        401,
        "a bad credential never reaches the handler"
    );
    assert_ne!(
        send(
            &sandbox,
            get_req("/api/internal/sandbox/egress", Some(&token)),
            None
        )
        .await
        .status(),
        404,
        "AG3's routes are still there"
    );

    // Public listener: not there, with or without the token.
    for token in [Some(token.as_str()), None] {
        let res = send(
            &public,
            get_req("/api/internal/fictional/ping", token),
            None,
        )
        .await;
        assert_eq!(res.status(), 404);
    }
    // Not in the public document.
    let res = send(&public, get_req("/api/v1/openapi.json", None), None).await;
    let doc = body_text(res).await;
    assert!(!doc.contains("/api/internal") && !doc.contains("fictional"));
}

#[tokio::test]
async fn an_app_without_internal_routes_serves_only_the_egress_routes() {
    let t = app_with(vec![], Some(SANDBOX_LISTEN)).await;
    let token = service_account(&t).await.token;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let res = send(
        &sandbox,
        get_req("/api/internal/fictional/ping", Some(&token)),
        None,
    )
    .await;
    assert_eq!(res.status(), 404);
}

#[tokio::test]
async fn a_second_agent_alarm_is_a_build_error_and_one_is_accepted() {
    // Threads registers the one hook (AG6a G8), so an app has exactly one already.
    let t = app_with(vec![], None).await;
    assert!(!t.app.platform.identity.set_agent_alarm(Arc::new(NoAlarm)));

    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let cfg = config(&test, &[]);
    let two: Vec<support::Adapter> = vec![Box::new(|app: &mut AppBuilder| {
        app.agent_alarm(Arc::new(NoAlarm));
    })];
    let db = support::app_pool(&test).await;
    let err = wrapt_app::build_with(
        cfg,
        ProcessRole::Server,
        wrapt_app::Overrides {
            db: Some(db),
            extra: two,
            ..wrapt_app::Overrides::default()
        },
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("agent alarm"), "{err}");
}
