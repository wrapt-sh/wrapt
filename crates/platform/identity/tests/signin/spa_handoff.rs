//! The SPA hand-off (OS6g T1, plan D1 and D2): with a web directory configured the composition
//! root installs a `SpaShell`; the server's pre-session pages redirect to the SPA, `/setup`
//! serves the shell while setup is pending and is 404 once complete. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use http::{Method, Request, StatusCode};
use sqlx::query;
use support::password::{password_config, password_env};
use support::web::{SHELL_BODY, get, send, shell};
use support::{Fixture, fixture, fixture_with, seeds};

async fn make_pending(f: &Fixture) {
    query("UPDATE identity.instance SET setup_completed_at = NULL")
        .execute(f.test.admin())
        .await
        .unwrap();
}

fn with_method(method: Method, uri: &str) -> Request<axum::body::Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .body(axum::body::Body::empty())
        .unwrap()
}

#[tokio::test]
async fn login_redirects_to_the_spa_and_keeps_a_valid_return() {
    let (f, router) = password_env().await;
    f.identity.set_spa_shell(shell());
    let r = send(&router, get("/auth/login?return=%2Fprojects%3Fa%3D1", None)).await;
    assert_eq!(r.status, StatusCode::FOUND, "{r:?}");
    assert_eq!(r.location(), "/login?return=%2Fprojects%3Fa%3D1");
    // No return: the plain path. A foreign return is dropped, never carried over.
    let r = send(&router, get("/auth/login", None)).await;
    assert_eq!(r.status, StatusCode::FOUND, "{r:?}");
    assert_eq!(r.location(), "/login");
    let r = send(
        &router,
        get("/auth/login?return=https%3A%2F%2Fevil.example%2F", None),
    )
    .await;
    assert_eq!(r.status, StatusCode::FOUND, "{r:?}");
    assert!(!r.location().contains("evil"), "{}", r.location());
}

#[tokio::test]
async fn step_up_keeps_the_server_page() {
    let (f, router) = password_env().await;
    f.identity.set_spa_shell(shell());
    let r = send(&router, get("/auth/login?step_up=1&return=%2F", None)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert!(r.body.contains("<form"), "{}", r.body);
}

#[tokio::test]
async fn without_the_shell_login_renders_as_before() {
    let (_f, router) = password_env().await;
    let r = send(&router, get("/auth/login", None)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert!(r.body.contains("/auth/password/sign-in"));
    for path in ["/auth/password/reset", "/auth/invite/accept"] {
        let r = send(&router, get(path, None)).await;
        assert_eq!(r.status, StatusCode::OK, "{path}: {r:?}");
    }
    // Sign-up confirmation is 404 without mail, as before.
    let r = send(&router, get("/auth/signup/confirm", None)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{r:?}");
}

#[tokio::test]
async fn the_server_pages_for_reset_signup_confirm_and_invite_redirect_to_the_spa() {
    let (f, router) = password_env().await;
    f.identity.set_spa_shell(shell());
    for (from, to) in [
        ("/auth/password/reset", "/reset"),
        ("/auth/signup/confirm", "/signup/confirm"),
        ("/auth/invite/accept", "/invite"),
    ] {
        let r = send(&router, get(from, None)).await;
        assert_eq!(r.status, StatusCode::FOUND, "{from}: {r:?}");
        assert_eq!(r.location(), to);
    }
}

#[tokio::test]
async fn setup_serves_the_shell_while_pending_with_or_without_an_admin() {
    let f = fixture().await;
    f.identity.set_spa_shell(shell());
    let router = f.identity.router();
    let r = send(&router, get("/setup", None)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert_eq!(r.body, SHELL_BODY);
    assert!(r.header("content-security-policy").contains("default-src"));

    f.identity.seed_users(&seeds()).await.unwrap();
    make_pending(&f).await;
    let r = send(&router, get("/setup", None)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert_eq!(r.body, SHELL_BODY);
}

#[tokio::test]
async fn setup_is_404_on_every_method_once_complete_even_with_the_shell() {
    let f = fixture().await;
    f.identity.set_spa_shell(shell());
    let router = f.identity.router();
    f.identity.seed_users(&seeds()).await.unwrap();
    for method in [
        Method::GET,
        Method::POST,
        Method::PUT,
        Method::PATCH,
        Method::DELETE,
    ] {
        let r = send(&router, with_method(method.clone(), "/setup")).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{method}: {r:?}");
        assert!(!r.body.contains(SHELL_BODY));
    }
}

#[tokio::test]
async fn setup_without_the_shell_keeps_its_server_page() {
    let f = fixture_with(password_config(), vec![]).await;
    let router = f.identity.router();
    let r = send(&router, get("/setup", None)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("Set up Wrapt"));
}
