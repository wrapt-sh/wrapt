//! Loops through the composed HTTP app (AG7 G3): the module's routes are mounted under
//! `/api/v1`, their responses match the generated server document, and a loop created through
//! the API is found by `GET /api/v1/search` once the events drain. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::spec::Spec;
use support::{
    APP_ORIGIN, MAYA, TOM, TestApp, authenticate, body_json, build_on, config,
    grant_platform_roles, http_app, load_fixture_people, send,
};
use wrapt_app::ProcessRole;
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_testkit::TestDb;

struct Browser {
    cookie: String,
    csrf: String,
}

struct World {
    t: TestApp,
    app: wrapt_http::HttpApp,
    spec: Spec,
    maya: Browser,
    tom: Browser,
}

async fn browser(t: &TestApp, user: wrapt_core::id::UserId) -> Browser {
    let mut start = wrapt_identity::StartSession::new(user, wrapt_identity::SignInMethod::Dev);
    start.auth_time = Some(t.clock.now());
    let session = t.app.platform.identity.start_session(start).await.unwrap();
    let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}

async fn world() -> World {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let cfg = config(&test, &[]);
    let t = build_on(test, cfg, ProcessRole::Worker, vec![]).await;
    let cx = Ctx::system("loops.composed.tests", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(&t.app.platform.db, &cx)
        .await
        .unwrap();
    t.app
        .jobs
        .sync(&t.app.platform.db, &cx, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    load_fixture_people(&t).await;
    let app = http_app(&t);
    let maya = browser(&t, MAYA).await;
    let tom = browser(&t, TOM).await;
    let spec = Spec::new(&wrapt_app::http::document(&t.app).unwrap());
    World {
        t,
        app,
        spec,
        maya,
        tom,
    }
}

impl World {
    async fn call(
        &self,
        who: &Browser,
        method: &str,
        template: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::COOKIE, &who.cookie);
        if method != "GET" {
            b = b
                .header(header::ORIGIN, APP_ORIGIN)
                .header("x-csrf-token", &who.csrf)
                .header("idempotency-key", uuid::Uuid::now_v7().to_string());
        }
        let request = match body {
            Some(value) => b
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&value).unwrap())),
            None => b.body(Body::empty()),
        }
        .unwrap();
        let response = send(&self.app, request, None).await;
        let status = response.status().as_u16();
        let kind = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let body = body_json(response).await;
        if !body.is_null() {
            self.spec.check(method, template, status, &kind, &body);
        }
        (status, body)
    }

    async fn drain(&self) {
        let report =
            wrapt_testkit::events::drain(&self.t.app.platform.events, &self.t.app.platform.db)
                .await
                .unwrap();
        assert!(
            report.blocked.is_empty() && report.parked.values().all(|n| *n == 0),
            "{report:?}"
        );
    }
}

#[tokio::test]
async fn a_loop_created_through_the_api_is_searchable_and_listed() {
    let w = world().await;
    let (status, made) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/loops",
            "/api/v1/loops",
            Some(json!({
                "name": "Fictional zephyr digest",
                "definition": {"instructions": "Collect the quarterly zephyr numbers."}
            })),
        )
        .await;
    assert_eq!(status, 201, "{made}");
    assert_eq!(made["loop"]["key"], "L-1");
    w.drain().await;

    let (status, found) = w
        .call(
            &w.tom,
            "GET",
            "/api/v1/search",
            "/api/v1/search?q=zephyr&kinds=loop",
            None,
        )
        .await;
    assert_eq!(status, 200, "{found}");
    let refs: Vec<&str> = found["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| g["items"].as_array().unwrap())
        .map(|h| h["ref"].as_str().unwrap())
        .collect();
    assert_eq!(refs, ["L-1"]);

    let (status, list) = w
        .call(
            &w.tom,
            "GET",
            "/api/v1/loops",
            "/api/v1/loops?q=zephyr",
            None,
        )
        .await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(list["items"][0]["key"], "L-1");
    assert_eq!(list["items"][0]["trigger_summary"], "Manual");

    // A member cannot change another's loop; the admin can rename it.
    let (status, denied) = w
        .call(
            &w.tom,
            "PATCH",
            "/api/v1/loops/{key}",
            "/api/v1/loops/L-1",
            Some(json!({"name": "Mine"})),
        )
        .await;
    assert_eq!(status, 403, "{denied}");
    assert_eq!(denied["reason"], "not_owner");
    let (status, _) = w
        .call(
            &w.maya,
            "GET",
            "/api/v1/loop-templates",
            "/api/v1/loop-templates",
            None,
        )
        .await;
    assert_eq!(status, 200);
}
