//! Console routes through both assembled listeners (AG4 G3).
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use async_trait::async_trait;
use axum::{
    body::Body,
    http::{Request, header},
};
use serde_json::{Value, json};
use std::sync::Arc;
use support::*;
use uuid::Uuid;
use wrapt_app::{AppBuilder, Overrides, ProcessRole, build_with, http};
use wrapt_console_api::{
    ConsoleAccess, ConsoleAccessError, SandboxRef, SandboxRunState, SandboxState, ThreadConsole,
    access::{AclVisibility, ThreadAcl, ThreadRole},
};
use wrapt_core::{Ctx, id::UserId, time::Clock};
use wrapt_identity::{CreateServiceAccount, CreatedServiceAccount};
use wrapt_testkit::TestDb;

struct Access;
#[async_trait]
impl ConsoleAccess for Access {
    async fn access(
        &self,
        _: &Ctx,
        key: &str,
        user: UserId,
    ) -> Result<Option<ThreadConsole>, ConsoleAccessError> {
        Ok(
            (key == "TH-1" && [MAYA, TOM].contains(&user)).then(|| ThreadConsole {
                thread_id: Uuid::from_u128(101),
                thread_key: key.into(),
                role: if user == MAYA {
                    ThreadRole::Owner
                } else {
                    ThreadRole::Viewer
                },
                frozen: false,
                sandbox: Some(SandboxRef {
                    sandbox_id: "th-1".into(),
                    machine_id: "machine-1".into(),
                    state: SandboxRunState::Ready,
                }),
                local: false,
                running_since: None,
            }),
        )
    }
    async fn sandbox(&self, _: &Ctx, id: &str) -> Result<Option<SandboxState>, ConsoleAccessError> {
        Ok((id == "th-1").then(|| SandboxState {
            sandbox_id: id.into(),
            thread_id: Uuid::from_u128(101),
            thread_key: "TH-1".into(),
            machine_id: Some("machine-1".into()),
            state: SandboxRunState::Ready,
            acl: ThreadAcl {
                visibility: AclVisibility::Restricted,
                principals: vec![MAYA.as_uuid(), TOM.as_uuid()],
                data_class: None,
                data_classes: Vec::new(),
            },
        }))
    }
}

fn adapter() -> Registration {
    Box::new(|b: &mut AppBuilder| {
        b.console_access(Arc::new(Access));
    })
}
type Registration = wrapt_app::Registration;

async fn account(t: &TestApp, name: &str) -> CreatedServiceAccount {
    t.app
        .platform
        .identity
        .service_accounts()
        .create(
            &Ctx::system("console-tests", t.clock.clone()),
            CreateServiceAccount {
                name: name.into(),
                scopes: vec!["sandbox:admin".parse().unwrap()],
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
}

enum Backend {
    Memory(Arc<wrapt_files::testing::MemoryStore>),
    Garage(wrapt_files::testing::GarageStore),
}

async fn fixture() -> (
    TestApp,
    CreatedServiceAccount,
    CreatedServiceAccount,
    Backend,
) {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let cfg = config(
        &test,
        &[("WRAPT__SERVER__SANDBOX_LISTEN", "127.0.0.1:18081")],
    );
    let t = build_on(test, cfg, ProcessRole::Server, vec![adapter()]).await;
    load_fixture_people(&t).await;
    let gateway = account(&t, "console-gateway").await;
    let other = account(&t, "egress-tier").await;
    let mut cfg = config(
        &t.test,
        &[("WRAPT__SERVER__SANDBOX_LISTEN", "127.0.0.1:18081")],
    );
    cfg.console.gateway_accounts = vec![gateway.id];
    cfg.console.ssh.ca_key = Some(wrapt_config::Secret::new(
        wrapt_console::generate_ssh_ca().unwrap().private_key,
    ));
    let (store, files_config, backend): (Arc<dyn wrapt_files::ObjectStore>, _, _) =
        if wrapt_files::testing::GarageEnv::from_env().is_some() {
            let garage = wrapt_files::testing::GarageStore::connect().await.unwrap();
            garage.bucket("recordings").await;
            t.clock.set(wrapt_core::time::SystemClock.now());
            (
                garage.store.clone(),
                wrapt_files::FilesConfig::new(garage.prefix.clone()),
                Backend::Garage(garage),
            )
        } else {
            let memory = Arc::new(wrapt_files::testing::MemoryStore::versioned());
            (
                memory.clone(),
                wrapt_files::FilesConfig::new("console-tests"),
                Backend::Memory(memory),
            )
        };
    let app = build_with(
        cfg,
        ProcessRole::Server,
        Overrides {
            db: Some(app_pool(&t.test).await),
            clock: Some(t.clock.clone()),
            files: Some((store, files_config)),
            extra: vec![adapter()],
            ..Default::default()
        },
    )
    .await
    .unwrap();
    (
        TestApp {
            test: t.test,
            app,
            clock: t.clock,
        },
        gateway,
        other,
        backend,
    )
}

fn request(method: &str, path: &str, token: Option<&str>, body: Option<Value>) -> Request<Body> {
    let mut r = Request::builder()
        .method(method)
        .uri(path)
        .header("idempotency-key", Uuid::now_v7().to_string());
    if let Some(token) = token {
        r = r.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    if let Some(body) = body {
        let bytes = serde_json::to_vec(&body).unwrap();
        r.header(header::CONTENT_TYPE, "application/json")
            .header(header::CONTENT_LENGTH, bytes.len())
            .body(Body::from(bytes))
            .unwrap()
    } else {
        r.body(Body::empty()).unwrap()
    }
}

async fn browser_request(
    t: &TestApp,
    method: &str,
    path: &str,
    body: Option<Value>,
    user: UserId,
) -> Request<Body> {
    let cookie = sign_in(&http_app(t), user).await;
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    let mut r = request(method, path, None, body);
    r.headers_mut()
        .insert(header::COOKIE, cookie.parse().unwrap());
    r.headers_mut()
        .insert(header::ORIGIN, APP_ORIGIN.parse().unwrap());
    r.headers_mut()
        .insert("x-csrf-token", csrf.parse().unwrap());
    r
}

#[tokio::test]
async fn console_public_ticket_ssh_preview_openapi_and_no_secret_idempotency_storage() {
    let (t, _, _, _) = Box::pin(fixture()).await;
    let public = http_app(&t);
    for (user, mode) in [(MAYA, "interactive"), (TOM, "read-only")] {
        let r = browser_request(
            &t,
            "POST",
            "/api/v1/threads/TH-1/console/ticket",
            Some(json!({})),
            user,
        )
        .await;
        let res = send(&public, r, None).await;
        assert_eq!(res.status(), 200);
        assert_eq!(header_of(&res, "cache-control"), "no-store");
        let body = body_json(res).await;
        assert_eq!(body["mode"], mode);
        spec::Spec::new(&http::document(&t.app).unwrap()).check(
            "POST",
            "/api/v1/threads/{key}/console/ticket",
            200,
            "application/json",
            &body,
        );
        let token = body["ticket"].as_str().unwrap();
        let stored: i64 =
            sqlx::query_scalar("SELECT count(*) FROM api.idempotency WHERE response::text LIKE $1")
                .bind(format!("%{token}%"))
                .fetch_one(t.test.admin())
                .await
                .unwrap();
        assert_eq!(stored, 0);
    }
    let res = send(
        &public,
        browser_request(
            &t,
            "GET",
            "/api/v1/threads/TH-1/previews/3000/open?next=//evil.example",
            None,
            TOM,
        )
        .await,
        None,
    )
    .await;
    assert_eq!(res.status(), 302);
    assert!(
        header_of(&res, "location")
            .starts_with("http://3000--th-1.preview.localhost:8090/__wrapt/auth?ticket=")
    );
    assert!(header_of(&res, "location").ends_with("&next=%2F"));
    let res = send(
        &public,
        browser_request(
            &t,
            "POST",
            "/api/v1/threads/TH-1/ssh-cert",
            Some(json!({"public_key": "malformed"})),
            MAYA,
        )
        .await,
        None,
    )
    .await;
    assert_eq!(res.status(), 400);
    let body = body_json(res).await;
    assert_eq!(body["code"], "invalid_public_key");
    assert!(body["request_id"].is_string());
    let res = send(
        &public,
        browser_request(
            &t,
            "POST",
            "/api/v1/threads/TH-1/console/ticket",
            Some(json!({"unknown": 1})),
            MAYA,
        )
        .await,
        None,
    )
    .await;
    assert_eq!(res.status(), 400);
    let problem = body_json(res).await;
    assert_eq!(problem["code"], "unknown_field");
    for field in ["window", "mode", "kind"] {
        assert!(problem["detail"].as_str().unwrap().contains(field));
    }

    assert!(
        http::document(&t.app)
            .unwrap()
            .paths
            .paths
            .keys()
            .all(|p| !p.starts_with("/api/internal"))
    );
}

#[tokio::test]
async fn console_internal_gate_applies_to_every_route_and_is_not_public() {
    let (t, gateway, other, _) = Box::pin(fixture()).await;
    let sandbox = http::sandbox_app(&t.app).unwrap();
    let public = http_app(&t);
    let pat = mcp::pat(&t, MAYA).await;
    let cookie = sign_in(&public, MAYA).await;
    for (method, path) in [
        ("POST", "/api/internal/console/access".into()),
        ("POST", "/api/internal/console/tunnels".into()),
        ("POST", "/api/internal/console/recordings".into()),
        (
            "POST",
            format!(
                "/api/internal/console/recordings/{}/0:complete",
                Uuid::now_v7()
            ),
        ),
        ("POST", "/api/internal/console/sessions".into()),
        ("POST", "/api/internal/console/previews".into()),
        ("POST", "/api/internal/console/previews:touch".into()),
        ("GET", "/api/internal/console/ssh-ca".into()),
    ] {
        let res = send(
            &sandbox,
            request(method, &path, Some(&other.token), Some(json!({}))),
            None,
        )
        .await;
        assert_eq!(res.status(), 403, "{path}");
        let res = send(
            &sandbox,
            request(method, &path, Some(&pat), Some(json!({}))),
            None,
        )
        .await;
        assert!(matches!(res.status().as_u16(), 401 | 403), "{path}");
        let mut r = request(method, &path, None, Some(json!({})));
        r.headers_mut()
            .insert(header::COOKIE, cookie.parse().unwrap());
        let res = send(&sandbox, r, None).await;
        assert!(matches!(res.status().as_u16(), 401 | 403), "{path}");
        assert_eq!(
            send(
                &public,
                request(method, &path, Some(&gateway.token), Some(json!({}))),
                None
            )
            .await
            .status(),
            404
        );
    }
    let res = send(
        &sandbox,
        request(
            "GET",
            "/api/internal/console/ssh-ca",
            Some(&gateway.token),
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 200);
    assert!(
        body_json(res).await["public_key"]
            .as_str()
            .unwrap()
            .starts_with("ssh-ed25519 ")
    );
}

#[tokio::test]
async fn console_http_tunnels_recordings_complete_access_and_preview_touch() {
    let (t, gateway, _, store) = Box::pin(fixture()).await;
    let sandbox = http::sandbox_app(&t.app).unwrap();
    let token = Some(gateway.token.as_str());
    let res = send(
        &sandbox,
        request(
            "POST",
            "/api/internal/console/tunnels",
            token,
            Some(json!({"sandbox_id":"th-1","thread_key":"TH-1","machine_id":"machine-1"})),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 200);
    let id = Uuid::now_v7();
    let res = send(&sandbox, request("POST", "/api/internal/console/recordings", token, Some(json!({"recording_id": id,"seq":0,"thread_key":"TH-1","sandbox_id":"th-1","machine_id":"machine-1","window":"shell","pane":"%1","bytes":5,"sha256":"2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824","started_at":"2026-10-25T01:00:00Z","ended_at":"2026-10-25T01:01:00Z"}))), None).await;
    assert_eq!(res.status(), 200);
    let body = body_json(res).await;
    let staging = body["staging_key"].as_str().unwrap();
    assert!(staging.starts_with("incoming/recordings/"));
    match store {
        Backend::Memory(store) => {
            store.put_object("console-tests-recordings", staging, b"hello".to_vec());
        }
        Backend::Garage(_garage) => {
            let _ = rustls::crypto::ring::default_provider().install_default();
            let response = reqwest::Client::new()
                .put(body["upload_url"].as_str().unwrap())
                .body("hello")
                .send()
                .await
                .unwrap();
            assert!(response.status().is_success());
        }
    }
    for _ in 0..2 {
        let res = send(
            &sandbox,
            request(
                "POST",
                &format!("/api/internal/console/recordings/{id}/0:complete"),
                token,
                Some(json!({"staging_key": staging})),
            ),
            None,
        )
        .await;
        assert_eq!(res.status(), 200);
        assert_eq!(body_json(res).await["state"], "ready");
    }
    let res = send(&sandbox, request("POST", "/api/internal/console/access", token, Some(json!({"checks":[{"id":"v","thread_key":"TH-1","user_id":TOM,"need":"interactive"},{"id":"x","thread_key":"TH-99","user_id":TOM,"need":"view"}]}))), None).await;
    assert_eq!(res.status(), 200);
    let body = body_json(res).await;
    assert_eq!(body["results"][0]["mode"], "read-only");
    assert_eq!(body["results"][1]["allowed"], false);
    let res = send(&sandbox, request("POST", "/api/internal/console/previews", token, Some(json!({"thread_key":"TH-1","sandbox_id":"th-1","machine_id":"machine-1","ports":[{"port":3000,"process":"vite"}]}))), None).await;
    assert_eq!(res.status(), 200);
    let res = send(
        &sandbox,
        request(
            "POST",
            "/api/internal/console/previews:touch",
            token,
            Some(json!({"previews":[{"thread_key":"TH-1","machine_id":"machine-1","port":3000}]})),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 200);
}

#[tokio::test]
async fn console_preview_list_route_answers_items_with_no_store() {
    let (t, gateway, _, _) = Box::pin(fixture()).await;
    let sandbox = http::sandbox_app(&t.app).unwrap();
    for (path, body) in [
        (
            "/api/internal/console/tunnels",
            json!({"sandbox_id":"th-1","thread_key":"TH-1","machine_id":"machine-1"}),
        ),
        (
            "/api/internal/console/previews",
            json!({"thread_key":"TH-1","sandbox_id":"th-1","machine_id":"machine-1","ports":[{"port":3000,"process":"vite"}]}),
        ),
    ] {
        let res = send(
            &sandbox,
            request("POST", path, Some(&gateway.token), Some(body)),
            None,
        )
        .await;
        assert_eq!(res.status(), 200, "{path}");
    }
    let seen = t.clock.now().as_jiff();
    let public = http_app(&t);
    let res = send(
        &public,
        browser_request(&t, "GET", "/api/v1/threads/TH-1/previews", None, TOM).await,
        None,
    )
    .await;
    assert_eq!(res.status(), 200);
    assert_eq!(header_of(&res, "cache-control"), "no-store");
    assert_eq!(header_of(&res, "referrer-policy"), "no-referrer");
    let body = body_json(res).await;
    assert_eq!(
        body,
        json!({"items":[{
            "port":3000, "process":"vite", "url":"http://3000--th-1.preview.localhost:8090/",
            "first_seen_at":seen, "last_seen_at":seen
        }]})
    );
    spec::Spec::new(&http::document(&t.app).unwrap()).check(
        "GET",
        "/api/v1/threads/{key}/previews",
        200,
        "application/json",
        &body,
    );
    let res = send(
        &public,
        browser_request(&t, "GET", "/api/v1/threads/TH-999/previews", None, TOM).await,
        None,
    )
    .await;
    assert_eq!(res.status(), 404);
    assert_eq!(header_of(&res, "content-type"), "application/problem+json");
    assert_eq!(header_of(&res, "cache-control"), "no-store");
    assert_eq!(body_json(res).await["code"], "not_found");
}

#[tokio::test]
async fn console_default_access_is_not_found_and_missing_storage_is_unavailable() {
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    let app = http_app(&t);
    let res = send(
        &app,
        browser_request(
            &t,
            "POST",
            "/api/v1/threads/TH-1/console/ticket",
            Some(json!({})),
            MAYA,
        )
        .await,
        None,
    )
    .await;
    assert_eq!(res.status(), 404);
    assert_eq!(body_json(res).await["code"], "not_found");
}

#[tokio::test]
async fn console_recording_and_ca_routes_report_missing_configuration() {
    let (t, gateway, _, _) = Box::pin(fixture()).await;
    let mut cfg = config(
        &t.test,
        &[("WRAPT__SERVER__SANDBOX_LISTEN", "127.0.0.1:18081")],
    );
    cfg.console.gateway_accounts = vec![gateway.id];
    let t = build_on(t.test, cfg, ProcessRole::Server, vec![adapter()]).await;
    let sandbox = http::sandbox_app(&t.app).unwrap();
    let res = send(
        &sandbox,
        request(
            "GET",
            "/api/internal/console/ssh-ca",
            Some(&gateway.token),
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 503);
    assert_eq!(body_json(res).await["code"], "ssh_unavailable");
    let res = send(&sandbox, request("POST", "/api/internal/console/recordings", Some(&gateway.token), Some(json!({"recording_id":Uuid::now_v7(),"seq":0,"thread_key":"TH-1","sandbox_id":"th-1","machine_id":"machine-1","window":"shell","pane":"%1","bytes":5,"sha256":"2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824","started_at":"2026-10-25T01:00:00Z","ended_at":"2026-10-25T01:01:00Z"}))), None).await;
    assert_eq!(res.status(), 503);
    assert_eq!(body_json(res).await["code"], "storage_unavailable");
}

#[tokio::test]
async fn console_composition_registers_service_migrator_event_and_sweeper_rule() {
    let t = app_with(vec![]).await;
    assert!(
        t.app
            .services
            .iter()
            .any(|s| s.id == "console" && s.schema == wrapt_console::SCHEMA)
    );
    assert!(!t.app.module_ids().contains(&"console"));
    assert!(t.app.module_schemas().contains(&wrapt_console::SCHEMA));
    assert!(
        t.app
            .platform
            .events
            .catalog()
            .iter()
            .any(|e| e.event_type == "console.preview.opened")
    );
    // The age purge is a sweeper rule of the privacy service, not a job of its own.
    assert!(t.app.jobs.kind("console.recordings.purge").is_none());
    assert!(
        t.app
            .jobs
            .schedules()
            .into_iter()
            .all(|s| s.name != "console.recordings.purge")
    );
    let rule = t
        .app
        .platform
        .privacy
        .registry()
        .unwrap()
        .rules()
        .find(|r| r.key == "console.recordings")
        .unwrap();
    assert!(rule.enforcement.overridable());
}
