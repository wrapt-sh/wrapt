//! The HTTP gate, the MCP write gate, the realtime frame and the bootstrap field (plan D2 step 1).

use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use wrapt_identity::{FIXTURE_PEOPLE, SignInMethod, StartSession};

use crate::fx::{Browser, World};
use crate::mv::{ROWS, row_body};
use crate::support::mcp::{self, call, pat};
use crate::support::realtime::{Ws, free_addr, serving};
use crate::support::{APP_ORIGIN, MAYA, authenticate, body_json, header_of};

const HOST: &str = "localhost:5173";
const TOM_EMAIL: &str = "tom@wrapt.example";

fn write(w: &World) -> Request<Body> {
    w.maya.req("POST", ROWS, Some(row_body("A task")))
}

#[tokio::test]
async fn a_write_is_refused_with_503_moving_while_reads_and_sign_in_pass_and_cancel_reopens() {
    let w = World::new().await;
    let id = w.attempt().await;
    assert_eq!(w.send(write(&w)).await.status(), StatusCode::CREATED);

    w.freeze(id).await;
    let res = w.send(write(&w)).await;
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(header_of(&res, "retry-after"), "60");
    assert_eq!(header_of(&res, "content-type"), "application/problem+json");
    let problem = body_json(res).await;
    assert_eq!(problem["code"], "service_unavailable");
    assert_eq!(problem["reason"], "moving");
    assert_eq!(problem["detail"], "Wrapt is moving");

    // A read passes, the bootstrap reports the state, and a password sign-in still works.
    let res = w.send(w.maya.req("GET", ROWS, None)).await;
    assert_eq!(res.status(), StatusCode::OK);
    let res = w.send(w.maya.req("GET", "/api/v1/bootstrap", None)).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(body_json(res).await["move"], json!({"state": "moving"}));
    let again = crate::fx::browser(&w.t, &w.http, MAYA).await;
    assert_eq!(
        w.send(again.req("GET", "/api/v1/me", None)).await.status(),
        StatusCode::OK
    );

    // Cancel undoes it: the write goes through and the bootstrap says normal.
    w.cancel(id).await;
    assert_eq!(w.send(write(&w)).await.status(), StatusCode::CREATED);
    let res = w.send(w.maya.req("GET", "/api/v1/bootstrap", None)).await;
    assert_eq!(body_json(res).await["move"], json!({"state": "normal"}));
}

/// Turns the email link on, the way the admin does.
async fn enable_magic_link(w: &World) {
    let identity = &w.t.app.platform.identity;
    let admin = crate::support::session_cx(&w.t, MAYA, wrapt_core::principal::Role::Admin, 60);
    let id = identity
        .list_auth_providers(&admin)
        .await
        .unwrap()
        .iter()
        .find(|p| p.kind == wrapt_identity::ProviderKind::MagicLink)
        .and_then(|p| p.id)
        .expect("the magic-link entry");
    identity
        .set_auth_provider_enabled(&admin, id, true, None)
        .await
        .unwrap();
}

fn post(uri: &str, body: &Value, cookie: Option<&str>, csrf: Option<&str>) -> Request<Body> {
    let mut req = Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::ORIGIN, APP_ORIGIN)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(cookie) = cookie {
        req = req.header(header::COOKIE, cookie);
    }
    if let Some(csrf) = csrf {
        req = req.header("x-csrf-token", csrf);
    }
    req.body(Body::from(body.to_string())).unwrap()
}

fn binding_cookie(res: &axum::http::Response<Body>) -> String {
    res.headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().to_owned())
        .find(|c| c.starts_with("wrapt_magic=") || c.starts_with("__Host-wrapt_magic="))
        .expect("the binding cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

fn token_in(text: &str) -> String {
    text.split_whitespace()
        .find(|w| w.contains("#token="))
        .expect("a link in the mail")
        .trim_end_matches('.')
        .split_once("#token=")
        .unwrap()
        .1
        .to_owned()
}

#[tokio::test]
async fn the_email_link_sign_in_request_and_confirm_pass_while_moving_and_its_mail_is_sent() {
    let w = World::new().await;
    enable_magic_link(&w).await;
    let id = w.attempt().await;
    w.freeze(id).await;

    let res = w
        .send(post(
            "/auth/magic-link/request",
            &json!({"email": TOM_EMAIL}),
            None,
            None,
        ))
        .await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    let jar = binding_cookie(&res);
    let mails = w.capture.wait(1).await;
    assert_eq!(mails.len(), 1, "the one inline send of the freeze");
    let token = token_in(&mails[0]);
    let res = w
        .send(post(
            "/auth/magic-link/confirm",
            &json!({"token": token}),
            Some(&jar),
            None,
        ))
        .await;
    assert_eq!(res.status(), StatusCode::OK);

    // Sign-up and the invite flow are writes and stay refused.
    let res = w
        .send(post(
            "/auth/signup/request",
            &json!({"email": TOM_EMAIL}),
            None,
            None,
        ))
        .await;
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body_json(res).await["reason"], "moving");
}

/// A session of Maya whose last authentication was an hour ago (the step-up window passed).
pub async fn stale_maya(w: &World) -> Browser {
    let mut start = StartSession::new(MAYA, SignInMethod::Password);
    start.auth_time = Some(wrapt_core::time::Timestamp::from_jiff(
        wrapt_core::time::Clock::now(&*w.t.clock)
            .as_jiff()
            .checked_sub(jiff::SignedDuration::from_secs(3600))
            .unwrap(),
    ));
    let session =
        w.t.app
            .platform
            .identity
            .start_session(start)
            .await
            .unwrap();
    let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
    let csrf = authenticate(&w.t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}

#[tokio::test]
async fn an_admin_whose_step_up_expired_renews_it_by_password_and_by_email_link_and_reaches_the_move_routes()
 {
    let w = World::new().await;
    enable_magic_link(&w).await;
    let id = w.attempt().await;
    w.freeze(id).await;
    let password = &FIXTURE_PEOPLE
        .iter()
        .find(|p| p.id == MAYA)
        .unwrap()
        .password;

    // The move's own routes are reachable (the handler asks for the step-up, the gate does not
    // answer 503) and so is the protocol.
    let stale = stale_maya(&w).await;
    for path in [
        "/api/v1/admin/move:cancel",
        "/api/v1/admin/move/target:connect",
    ] {
        let res = w.send(stale.req("POST", path, Some(json!({})))).await;
        assert_eq!(
            res.status(),
            StatusCode::FORBIDDEN,
            "{path}: the gate let it through"
        );
    }
    let res = w
        .send(stale.req("POST", "/api/move/v1/claim", Some(json!({}))))
        .await;
    // The real protocol route answers (an empty claim is a bad request), not the freeze's 503.
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // The password renews it, then Cancel's route answers 200.
    let res = w
        .send(post(
            "/auth/password/step-up",
            &json!({"password": password}),
            Some(&stale.cookie),
            Some(&stale.csrf),
        ))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    // The step-up starts a fresh session: the cookie it sets is the renewed one.
    let fresh = crate::fx::cookie_of(&res);
    let csrf = authenticate(&w.t, &fresh).await.csrf_token.unwrap();
    let renewed = Browser {
        cookie: fresh,
        csrf,
    };
    let res = w
        .send(renewed.req("POST", "/api/v1/admin/move:cancel", Some(json!({}))))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(w.mode().await, "normal");
    let id = w.attempt().await;
    w.freeze(id).await;

    // The email link renews it as well (its mail is the one send the freeze allows).
    let stale = stale_maya(&w).await;
    let res = w
        .send(post(
            "/auth/magic-link/step-up",
            &json!({}),
            Some(&stale.cookie),
            Some(&stale.csrf),
        ))
        .await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    let jar = binding_cookie(&res);
    let token = token_in(&w.capture.wait(1).await[0]);
    let both = format!("{}; {jar}", stale.cookie);
    let res = w
        .send(post(
            "/auth/magic-link/confirm",
            &json!({"token": token}),
            Some(&both),
            None,
        ))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let fresh = crate::fx::cookie_of(&res);
    let csrf = authenticate(&w.t, &fresh).await.csrf_token.unwrap();
    let renewed = Browser {
        cookie: fresh,
        csrf,
    };
    let res = w
        .send(renewed.req("POST", "/api/v1/admin/move:cancel", Some(json!({}))))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(w.mode().await, "normal");
}

fn upgrade(path: &str, cookie: &str) -> Request<Body> {
    Request::builder()
        .method("GET")
        .uri(path)
        .header(header::COOKIE, cookie)
        .header(header::ORIGIN, APP_ORIGIN)
        .header(header::CONNECTION, "Upgrade")
        .header(header::UPGRADE, "websocket")
        .header("sec-websocket-version", "13")
        .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==") // gitleaks:allow
        .body(Body::empty())
        .unwrap()
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn collaboration_upgrades_are_refused_while_moving() {
    let w = World::new().await;
    let id = w.attempt().await;
    for path in ["/api/v1/collab", "/api/v1/boards/collab"] {
        // Not moving: whatever the answer is (a standby 503 has no reason), it is not the gate's.
        let res = w.send(upgrade(path, &w.maya.cookie)).await;
        let status = res.status();
        let problem = body_json(res).await;
        assert_ne!(problem["reason"], "moving", "{path} {status} {problem}");
    }
    w.freeze(id).await;
    for path in ["/api/v1/collab", "/api/v1/boards/collab"] {
        let res = w.send(upgrade(path, &w.maya.cookie)).await;
        assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE, "{path}");
        assert_eq!(header_of(&res, "retry-after"), "60");
        assert_eq!(body_json(res).await["reason"], "moving", "{path}");
    }
}

#[tokio::test]
async fn an_mcp_write_tool_is_refused_while_moving_and_a_read_tool_passes() {
    let w = World::new().await;
    let id = w.attempt().await;
    let token = pat(&w.t, MAYA).await;
    let created = |token: &str| {
        call(
            HOST,
            Some(token),
            "loops_create",
            json!({"name": "A loop", "definition": {"instructions": "Say hello."},
                   "idempotency_key": uuid::Uuid::now_v7().to_string()}),
        )
    };
    let res = w.send(created(&token)).await;
    mcp::ok_content(&body_json(res).await);

    w.freeze(id).await;
    let res = w.send(created(&token)).await;
    let body = body_json(res).await;
    assert_eq!(body["result"]["isError"], true, "{body}");
    assert_eq!(
        body["result"]["structuredContent"]["code"], "service_unavailable",
        "{body}"
    );
    let res = w
        .send(call(HOST, Some(&token), "wrapt_whoami", json!({})))
        .await;
    mcp::ok_content(&body_json(res).await);

    w.cancel(id).await;
    let res = w.send(created(&token)).await;
    mcp::ok_content(&body_json(res).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_realtime_frame_and_the_banner_report_moving_and_then_normal() {
    let addr = free_addr();
    let w = World::with(&[("WRAPT__SERVER__LISTEN", &addr.to_string())]).await;
    let id = w.attempt().await;
    let freezer = w.freezer();
    let cookie = w.maya.cookie.clone();
    serving(
        &w.t,
        addr,
        false,
        Duration::from_millis(200),
        |_| async move {
            let mut ws = Ws::connect(addr, Some(APP_ORIGIN), Some(&cookie))
                .await
                .unwrap();
            ws.hello(&[]).await;
            freezer.freeze(id).await.unwrap();
            let frame = ws
                .until(Duration::from_secs(10), |f| {
                    f["t"] == "system" && f["kind"] == "move"
                })
                .await;
            assert_eq!(frame["state"], "moving", "{frame}");
            freezer.unfreeze(id).await.unwrap();
            let frame = ws
                .until(Duration::from_secs(10), |f| {
                    f["t"] == "system" && f["kind"] == "move" && f["state"] == "normal"
                })
                .await;
            assert_eq!(frame["state"], "normal");
        },
    )
    .await;
}
