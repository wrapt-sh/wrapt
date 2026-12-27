//! The server serves the built web app next to the API (OS3b, ADR-0116). Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../../../services/plugins/impl/tests/support/fake_service.rs"]
mod fake_service;
#[path = "../../../../services/plugins/impl/tests/support/market.rs"]
mod market;
use crate::support;

use std::path::Path;

use axum::http::StatusCode;
use support::{
    MAYA, TestApp, body_json, body_text, build_on, config, get, get_with, grant_platform_roles,
    header_of, pending_user, send, sign_in,
};
use wrapt_app::ProcessRole;
use wrapt_app::http::{HttpOptions, Readiness};
use wrapt_http::HttpApp;
use wrapt_testkit::TestDb;

const INDEX: &str = "<!doctype html><title>Wrapt</title><div id=root></div>";
const HEADERS: &str = r#"{
  "content_security_policy": {
    "default-src": ["'self'"],
    "script-src": ["'self'", "'sha256-AAAA'"],
    "connect-src": ["'self'"],
    "img-src": ["'self'"]
  },
  "headers": {"X-Content-Type-Options": "nosniff", "Referrer-Policy": "strict-origin-when-cross-origin"}
}"#;

fn dist(with_index: bool, with_headers: bool) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("assets")).unwrap();
    std::fs::write(dir.path().join("assets/app.abc123.js"), "console.log(1)").unwrap();
    if with_index {
        std::fs::write(dir.path().join("index.html"), INDEX).unwrap();
    }
    if with_headers {
        std::fs::write(dir.path().join("security-headers.json"), HEADERS).unwrap();
    }
    dir
}

async fn app_serving(dir: Option<&Path>, extra: &[(&str, &str)]) -> TestApp {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let mut settings: Vec<(&str, &str)> = extra.to_vec();
    if let Some(dir) = dir {
        settings.push(("WRAPT__WEB__DIR", dir.to_str().unwrap()));
    }
    let cfg = config(&test, &settings);
    build_on(test, cfg, ProcessRole::Server, vec![]).await
}

fn assembled(t: &TestApp) -> HttpApp {
    let readiness = Readiness::new();
    readiness.set_ready();
    let site = wrapt_app::http::static_site(&t.app).unwrap();
    wrapt_app::http::app(
        &t.app,
        HttpOptions {
            readiness,
            site,
            ..HttpOptions::default()
        },
    )
    .unwrap()
}

#[tokio::test]
async fn the_app_serves_the_spa_next_to_the_api() {
    let dir = dist(true, true);
    let t = app_serving(Some(dir.path()), &[]).await;
    let app = assembled(&t);

    let res = send(&app, get("/"), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    let csp = header_of(&res, "content-security-policy").to_owned();
    assert!(csp.contains("script-src 'self' 'sha256-AAAA'"), "{csp}");
    assert_eq!(header_of(&res, "cache-control"), "no-cache");
    assert_eq!(body_text(res).await, INDEX);

    let res = send(&app, get("/projects/x/tasks"), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    let res = send(&app, get("/assets/app.abc123.js"), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert!(header_of(&res, "cache-control").contains("immutable"));

    for path in ["/api/health", "/api/v1/openapi.json"] {
        let res = send(&app, get(path), None).await;
        assert_eq!(res.status(), StatusCode::OK, "{path}");
    }
    // The sign-in route is the server's page, not the SPA's index.
    let res = send(&app, get("/auth/login"), None).await;
    assert_ne!(body_text(res).await, INDEX);
}

#[tokio::test]
async fn an_unknown_api_path_is_still_a_problem_404() {
    let dir = dist(true, true);
    let t = app_serving(Some(dir.path()), &[]).await;
    let app = assembled(&t);
    let res = send(&app, get("/api/v1/nope"), None).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    assert_eq!(header_of(&res, "content-type"), "application/problem+json");
    assert_eq!(body_json(res).await["code"], "not_found");
}

#[tokio::test]
async fn a_person_who_has_not_finished_onboarding_still_loads_the_spa() {
    let dir = dist(true, true);
    let t = app_serving(Some(dir.path()), &[]).await;
    support::load_fixture_people(&t).await;
    let app = assembled(&t);
    let cookie = sign_in(&app, MAYA).await;
    pending_user(&t, MAYA).await;
    let res = send(&app, get_with("/", &cookie), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(body_text(res).await, INDEX);
    // The gate still guards the API.
    let res = send(&app, get_with("/api/v1/admin/users", &cookie), None).await;
    assert_ne!(res.status(), StatusCode::OK);
}

#[tokio::test]
async fn without_a_web_dir_the_root_is_the_standard_404() {
    let t = app_serving(None, &[]).await;
    assert!(wrapt_app::http::static_site(&t.app).unwrap().is_none());
    let app = assembled(&t);
    let res = send(&app, get("/"), None).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    assert_eq!(header_of(&res, "content-type"), "application/problem+json");
}

#[tokio::test]
async fn a_dir_without_its_required_files_is_refused() {
    for (index, headers, missing) in [
        (false, true, "index.html"),
        (true, false, "security-headers.json"),
    ] {
        let dir = dist(index, headers);
        let t = app_serving(Some(dir.path()), &[]).await;
        let error = wrapt_app::http::static_site(&t.app).unwrap_err();
        assert!(error.contains(missing), "{error}");
    }
}

#[tokio::test]
async fn csp_extra_origins_reach_the_served_header() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("index.html"), INDEX).unwrap();
    std::fs::write(dir.path().join("security-headers.json"), HEADERS).unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    // A config directory whose development file lists the extra origin.
    let default = std::fs::read_to_string(support::repo_config().join("default.toml")).unwrap();
    let development =
        std::fs::read_to_string(support::repo_config().join("development.toml")).unwrap();
    std::fs::write(config_dir.path().join("default.toml"), default).unwrap();
    std::fs::write(
        config_dir.path().join("development.toml"),
        format!(
            "{development}\n[web]\ndir = {:?}\n[web.csp_extra]\nconnect-src = [\"https://files.example\"]\n",
            dir.path().to_str().unwrap()
        ),
    )
    .unwrap();
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let env =
        std::collections::HashMap::from([("WRAPT__DB__URL".to_owned(), test.url_with_password())]);
    let cfg = wrapt_app::config::AppConfig::load(
        &wrapt_config::Loader::new()
            .dir(config_dir.path())
            .environment(env),
    )
    .unwrap();
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    let app = assembled(&t);
    let res = send(&app, get("/"), None).await;
    let csp = header_of(&res, "content-security-policy").to_owned();
    assert!(
        csp.contains("connect-src 'self' https://files.example"),
        "{csp}"
    );

    // An invalid entry refuses start-up.
    let bad = tempfile::tempdir().unwrap();
    std::fs::write(bad.path().join("index.html"), INDEX).unwrap();
    std::fs::write(bad.path().join("security-headers.json"), HEADERS).unwrap();
    let mut site_config = t.app.platform.web.clone();
    site_config.dir = Some(bad.path().to_path_buf());
    site_config
        .csp_extra
        .insert("connect-src".to_owned(), vec!["*".to_owned()]);
    assert!(wrapt_app::http::static_site_from(&site_config).is_err());
}

/// The site's policy, for an app configured with `extra` settings.
async fn csp_with(extra: &[(&str, &str)]) -> String {
    let dir = dist(true, true);
    let t = app_serving(Some(dir.path()), extra).await;
    let app = assembled(&t);
    let res = send(&app, get("/"), None).await;
    header_of(&res, "content-security-policy").to_owned()
}

fn directive<'a>(csp: &'a str, name: &str) -> &'a str {
    csp.split(';')
        .map(str::trim)
        .find(|d| d.starts_with(&format!("{name} ")))
        .unwrap_or_else(|| panic!("{name} in {csp}"))
}

#[tokio::test]
async fn the_local_blob_origin_is_admitted_to_the_csp() {
    let files = tempfile::tempdir().unwrap();
    let local = [
        ("WRAPT__FILES__BACKEND", "local"),
        ("WRAPT__FILES__LOCAL__DIR", files.path().to_str().unwrap()),
        ("WRAPT__FILES__LOCAL__BLOB_ORIGIN", "http://localhost:8090"),
    ];
    let csp = csp_with(&local).await;
    for name in ["connect-src", "img-src", "media-src"] {
        let d = directive(&csp, name);
        assert!(d.contains("http://localhost:8090"), "{name}: {csp}");
        assert_eq!(d.matches("http://localhost:8090").count(), 1, "{csp}");
    }
    // Other directives are untouched.
    assert!(
        !directive(&csp, "script-src").contains("localhost:8090"),
        "{csp}"
    );

    // Without the local backend the policy is the file's own.
    let csp = csp_with(&[]).await;
    assert!(!csp.contains("8090"), "{csp}");
}

/// LC1: the browser opens a local thread's console on the gateway beside the managed local
/// runner, another origin than the app's: the policy admits it to `connect-src` only.
#[tokio::test]
async fn the_managed_console_gateway_origin_is_admitted_to_connect_src() {
    let csp = csp_with(&[
        ("WRAPT__RUNNERS__MANAGED__CONSOLE_LISTEN", "127.0.0.1:7305"),
        ("WRAPT__RUNNERS__MANAGED__TUNNEL_LISTEN", "127.0.0.1:7306"),
    ])
    .await;
    assert!(
        directive(&csp, "connect-src").contains("ws://127.0.0.1:7305"),
        "{csp}"
    );
    assert!(!directive(&csp, "img-src").contains("7305"), "{csp}");
    assert!(
        !csp.contains("7306"),
        "the tunnel listener is never the browser's: {csp}"
    );
    let csp = csp_with(&[]).await;
    assert!(!csp.contains("7305"), "{csp}");
}

fn s3_settings<'a>(endpoint: &'a str, public: Option<&'a str>) -> Vec<(&'a str, &'a str)> {
    let mut v = vec![
        ("WRAPT__FILES__S3__ENDPOINT", endpoint),
        ("WRAPT__FILES__S3__REGION", "garage"),
        ("WRAPT__FILES__S3__ACCESS_KEY_ID", "GK0exampleid"),
        ("WRAPT__FILES__S3__SECRET_ACCESS_KEY", "fictional-secret"),
        ("WRAPT__FILES__CREATE_BUCKETS", "false"),
    ];
    if let Some(public) = public {
        v.push(("WRAPT__FILES__S3__PUBLIC_ENDPOINT", public));
    }
    v
}

#[tokio::test]
async fn the_s3_public_origin_is_admitted_to_the_csp() {
    let origin = "http://files.example:3900";
    // The public endpoint wins over the endpoint; only its origin (no path) is admitted.
    let csp = csp_with(&s3_settings(
        "http://garage.example:3900",
        Some("http://files.example:3900/base"),
    ))
    .await;
    for name in ["connect-src", "img-src", "media-src"] {
        let d = directive(&csp, name);
        assert_eq!(d.matches(origin).count(), 1, "{name}: {csp}");
        assert!(!d.contains("garage.example"), "{name}: {csp}");
    }
    assert!(
        !directive(&csp, "script-src").contains("files.example"),
        "{csp}"
    );

    // Without a public endpoint the endpoint's origin is used.
    let csp = csp_with(&s3_settings(origin, None)).await;
    assert!(directive(&csp, "connect-src").contains(origin), "{csp}");

    // The app's own origin is not repeated; no S3 settings add nothing.
    let secure = "https://files.example";
    let mut same = s3_settings(secure, None);
    same.push(("WRAPT__HTTP__APP_ORIGIN", secure));
    same.push(("WRAPT__IDENTITY__PUBLIC_ORIGIN", secure));
    let csp = csp_with(&same).await;
    assert!(!csp.contains("files.example"), "{csp}");
    assert!(!csp_with(&[]).await.contains("files.example"));
}

#[tokio::test]
async fn a_blob_origin_already_in_csp_extra_is_not_duplicated() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("index.html"), INDEX).unwrap();
    std::fs::write(dir.path().join("security-headers.json"), HEADERS).unwrap();
    let files = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let default = std::fs::read_to_string(support::repo_config().join("default.toml")).unwrap();
    let development =
        std::fs::read_to_string(support::repo_config().join("development.toml")).unwrap();
    std::fs::write(config_dir.path().join("default.toml"), default).unwrap();
    std::fs::write(
        config_dir.path().join("development.toml"),
        format!(
            "{development}\n[web]\ndir = {:?}\n[web.csp_extra]\nconnect-src = [\"http://localhost:8090\", \"https://other.example\"]\n",
            dir.path().to_str().unwrap()
        ),
    )
    .unwrap();
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let mut env =
        std::collections::HashMap::from([("WRAPT__DB__URL".to_owned(), test.url_with_password())]);
    env.insert("WRAPT__FILES__BACKEND".to_owned(), "local".to_owned());
    env.insert(
        "WRAPT__FILES__LOCAL__DIR".to_owned(),
        files.path().to_str().unwrap().to_owned(),
    );
    env.insert(
        "WRAPT__FILES__LOCAL__BLOB_ORIGIN".to_owned(),
        "http://localhost:8090".to_owned(),
    );
    let cfg = wrapt_app::config::AppConfig::load(
        &wrapt_config::Loader::new()
            .dir(config_dir.path())
            .environment(env),
    )
    .unwrap();
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    let app = assembled(&t);
    let res = send(&app, get("/"), None).await;
    let csp = header_of(&res, "content-security-policy").to_owned();
    let connect = directive(&csp, "connect-src");
    assert_eq!(connect.matches("http://localhost:8090").count(), 1, "{csp}");
    assert!(connect.contains("https://other.example"), "{csp}");
    assert_eq!(
        directive(&csp, "img-src")
            .matches("http://localhost:8090")
            .count(),
        1,
        "{csp}"
    );
}

/// PL8-2 D2: an installed, enabled service plugin with a panel adds its origin to `frame-src`
/// in the served header (the real install flow against a fake service on loopback); disabling it
/// removes the origin. The site is built with the app's own wiring (`static_site`).
#[tokio::test]
async fn an_enabled_panel_plugin_adds_its_origin_to_frame_src_and_disabling_removes_it() {
    use axum::body::Body;
    use axum::http::{Request, header};
    use serde_json::{Value, json};

    let dir = dist(true, true);
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let cfg = config(
        &test,
        &[
            ("WRAPT__WEB__DIR", dir.path().to_str().unwrap()),
            (
                "WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY",
                "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=",
            ),
        ],
    );
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    support::load_fixture_people(&t).await;
    support::sync_jobs(&t).await;
    let cx = wrapt_core::Ctx::system("test", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &cx)
        .await
        .unwrap();
    let app = assembled(&t);
    let cookie = sign_in(&app, MAYA).await;
    let csrf = support::authenticate(&t, &cookie).await.csrf_token.unwrap();
    let call = |method: &'static str, path: String, body: Value, key: String| {
        let (cookie, csrf, app) = (cookie.clone(), csrf.clone(), app.clone());
        async move {
            let bytes = serde_json::to_vec(&body).unwrap();
            let req = Request::builder()
                .method(method)
                .uri(path)
                .header(header::COOKIE, cookie)
                .header(header::ORIGIN, support::APP_ORIGIN)
                .header("x-csrf-token", csrf)
                .header("idempotency-key", key)
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::CONTENT_LENGTH, bytes.len())
                .body(Body::from(bytes))
                .unwrap();
            let res = send(&app, req, None).await;
            let status = res.status().as_u16();
            (status, body_json(res).await)
        }
    };
    let frame_src = || async {
        let res = send(&app, get("/"), None).await;
        let csp = header_of(&res, "content-security-policy").to_owned();
        assert!(!csp.contains('*'), "{csp}");
        csp.split("; ")
            .find(|d| d.starts_with("frame-src"))
            .unwrap_or_default()
            .to_owned()
    };
    assert_eq!(frame_src().await, "frame-src 'self'");

    for (key, value) in [
        ("plugins.allow_local_sources", json!(true)),
        (
            "plugins.store_dir",
            json!(dir.path().join("store").to_string_lossy()),
        ),
    ] {
        let (status, body) = call(
            "PATCH",
            format!("/api/v1/admin/settings/{key}"),
            json!({"value": value}),
            key.to_owned(),
        )
        .await;
        assert!(status < 300, "{status} {body}");
    }
    let svc = fake_service::FakeService::start().await;
    let fx = market::Fixture::new();
    let release = fx.release(
        market::Release::service("acme-panels", "1.0.0", &svc.endpoint())
            .service_block(json!({
                "endpoint": svc.endpoint(),
                "health": "/healthz",
                "mcp": "/mcp",
                "webhooks": "/webhooks",
                "panels": [{"id": "board", "title": "Board", "path": "/board"}],
            }))
            .compat(">=0.1, <2")
            .permissions(json!({"scopes": [], "data_classes": []})),
    );
    let opts = market::IndexOpts::signed("example-market", &fx.key);
    fx.publish(&opts, vec![fx.entry(&[&release])]);
    let (status, body) = call(
        "POST",
        "/api/v1/marketplaces".into(),
        json!({
            "url": fx.market_url(),
            "approved_fingerprints": [fx.key.fingerprint],
            "accept_unsigned": false,
        }),
        "add-market".into(),
    )
    .await;
    assert!(status < 300, "{status} {body}");
    let (status, plan) = call(
        "POST",
        "/api/v1/plugins:plan".into(),
        json!({"marketplace": "example-market", "id": "acme-panels"}),
        "plan-1".into(),
    )
    .await;
    assert_eq!(status, 200, "{plan}");
    let (status, out) = call(
        "POST",
        "/api/v1/plugins:install".into(),
        json!({"marketplace": "example-market", "id": "acme-panels", "approve": plan["plan_digest"]}),
        "install-1".into(),
    )
    .await;
    assert_eq!(status, 200, "{out}");

    // The installed plugin is enabled; the header lists exactly its origin (within the cache ttl).
    let expected = format!("frame-src 'self' {}", svc.endpoint());
    wait_for(&frame_src, &expected).await;

    let (status, body) = call(
        "POST",
        "/api/v1/plugins/acme-panels:disable".into(),
        json!({}),
        "disable-1".into(),
    )
    .await;
    assert!(status < 300, "{status} {body}");
    wait_for(&frame_src, "frame-src 'self'").await;
}

/// Polls `read` until it returns `want` (the header's cache lives a few seconds); bounded.
async fn wait_for<F, Fut>(read: &F, want: &str)
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = String>,
{
    let mut last = String::new();
    for _ in 0..30 {
        last = read().await;
        if last == want {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    assert_eq!(last, want);
}
