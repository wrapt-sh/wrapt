//! `POST /api/v1/admin/agents:freeze` and `:unfreeze` (AG6a G2, ADR-0009's admin routes): admin
//! with a recent sign-in only, over identity's `freeze` and `unfreeze`. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use support::spec::Spec;
use support::{
    MAYA, TOM, TestApp, app_with, authenticate, body_json, header_of, http_app, send, sign_in,
};
use wrapt_http::HttpApp;

struct Browser {
    cookie: String,
    csrf: String,
}

async fn browser(t: &TestApp, app: &HttpApp, user: wrapt_core::id::UserId) -> Browser {
    let cookie = sign_in(app, user).await;
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}

fn post(path: &str, who: &Browser, body: &Value) -> Request<Body> {
    let bytes = serde_json::to_vec(body).unwrap();
    Request::builder()
        .method("POST")
        .uri(path)
        .header(header::COOKIE, &who.cookie)
        .header(header::ORIGIN, support::APP_ORIGIN)
        .header("x-csrf-token", &who.csrf)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONTENT_LENGTH, bytes.len())
        .body(Body::from(bytes))
        .unwrap()
}

async fn ok(app: &HttpApp, req: Request<Body>) -> Value {
    let res = send(app, req, None).await;
    assert_eq!(res.status(), StatusCode::OK, "{:?}", res.headers());
    body_json(res).await
}

async fn problem(app: &HttpApp, req: Request<Body>, status: StatusCode, code: &str) {
    let res = send(app, req, None).await;
    assert_eq!(res.status(), status);
    assert!(header_of(&res, "content-type").starts_with("application/problem+json"));
    assert_eq!(body_json(res).await["code"], code);
}

const FREEZE: &str = "/api/v1/admin/agents:freeze";
const UNFREEZE: &str = "/api/v1/admin/agents:unfreeze";

#[tokio::test]
async fn an_admin_freezes_and_unfreezes_with_the_epoch_behaviour_of_identity() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    let doc = Spec::new(&wrapt_app::http::document(&t.app).unwrap());

    let body = json!({"reason": "incident_42"});
    let frozen = ok(&app, post(FREEZE, &maya, &body)).await;
    doc.check("POST", FREEZE, 200, "application/json", &frozen);
    assert_eq!(frozen, json!({"epoch": 2, "frozen": true}));
    // Freezing while frozen changes nothing.
    assert_eq!(
        ok(&app, post(FREEZE, &maya, &body)).await,
        json!({"epoch": 2, "frozen": true})
    );
    // Unfreezing keeps the epoch; again changes nothing.
    let body = json!({"reason": "all clear"});
    let lifted = ok(&app, post(UNFREEZE, &maya, &body)).await;
    doc.check("POST", UNFREEZE, 200, "application/json", &lifted);
    assert_eq!(lifted, json!({"epoch": 2, "frozen": false}));
    assert_eq!(
        ok(&app, post(UNFREEZE, &maya, &body)).await,
        json!({"epoch": 2, "frozen": false})
    );
    // The identity function agrees (a second freeze bumps again).
    assert_eq!(
        ok(&app, post(FREEZE, &maya, &json!({"reason": "again"}))).await,
        json!({"epoch": 3, "frozen": true})
    );
}

#[tokio::test]
async fn a_member_cannot_freeze_or_unfreeze() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let tom = browser(&t, &app, TOM).await;
    for path in [FREEZE, UNFREEZE] {
        problem(
            &app,
            post(path, &tom, &json!({"reason": "x"})),
            StatusCode::FORBIDDEN,
            "forbidden",
        )
        .await;
    }
}

#[tokio::test]
async fn an_admin_without_a_recent_sign_in_needs_the_step_up() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    t.clock.advance(jiff::SignedDuration::from_secs(16 * 60));
    for path in [FREEZE, UNFREEZE] {
        problem(
            &app,
            post(path, &maya, &json!({"reason": "x"})),
            StatusCode::FORBIDDEN,
            "step_up_required",
        )
        .await;
    }
}

#[tokio::test]
async fn the_reason_is_required_and_unknown_members_are_refused() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    for body in [json!({"reason": ""}), json!({"reason": "   "})] {
        problem(
            &app,
            post(FREEZE, &maya, &body),
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_failed",
        )
        .await;
    }
    let res = send(&app, post(FREEZE, &maya, &json!({})), None).await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST, "a missing reason");
    problem(
        &app,
        post(FREEZE, &maya, &json!({"reason": "x", "epoch": 9})),
        StatusCode::BAD_REQUEST,
        "unknown_field",
    )
    .await;
}
