//! The internal sandbox API of Threads over HTTP (plan AG6a D4, G6): only a listed control-plane
//! service account passes, the routes exist on the sandbox listener only, and the two routes with
//! an action after the parameter (`:writeBack`, `:ack`) are reachable. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../threads_internal/archive.rs"]
mod archive;
#[path = "../threads_internal/tunnel.rs"]
mod tunnel;
use crate::support;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::{
    TestApp, body_json, build_on, config, grant_platform_roles, http_app, load_fixture_people, send,
};
use wrapt_core::Ctx;
use wrapt_core::principal::Scope;
use wrapt_egress_api::internal::{Channel, EgressRecord, RecordBatch, Verdict};
use wrapt_identity::CreateServiceAccount;
use wrapt_testkit::TestDb;

const SANDBOX_LISTEN: &str = "127.0.0.1:18083";

async fn app(accounts: &str) -> TestApp {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let mut settings = vec![("WRAPT__SERVER__SANDBOX_LISTEN", SANDBOX_LISTEN)];
    if !accounts.is_empty() {
        settings.push(("WRAPT__THREADS__CONTROL_PLANE_ACCOUNTS", accounts));
    }
    let cfg = config(&test, &settings);
    let t = build_on(test, cfg, wrapt_app::ProcessRole::Server, vec![]).await;
    load_fixture_people(&t).await;
    t
}

async fn account(t: &TestApp, name: &str) -> String {
    t.app
        .platform
        .identity
        .service_accounts()
        .create(
            &Ctx::system("test", t.clock.clone()),
            CreateServiceAccount {
                name: name.to_owned(),
                scopes: vec!["sandbox:admin".parse::<Scope>().unwrap()],
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
        .token
}

async fn enable(t: &TestApp) {
    gate(t, true).await;
}

async fn gate(t: &TestApp, on: bool) {
    sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ('threads.enabled', $1, 1, $2, now()) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value")
        .bind(json!({"all": on, "groups": [], "users": [], "percentage": 0}))
        .bind(json!({"type": "user", "user_id": wrapt_identity::SYSTEM_USER_ID}))
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app.platform.settings.load().await.unwrap();
}

fn req(method: &str, path: &str, token: Option<&str>, body: Option<Value>) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(path);
    if let Some(t) = token {
        b = b.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    if method == "POST" {
        b = b.header("Idempotency-Key", uuid::Uuid::now_v7().to_string());
    }
    match body {
        Some(v) => b
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    }
}

#[tokio::test]
async fn only_a_listed_control_plane_account_passes() {
    let t = app("control-plane").await;
    enable(&t).await;
    let cp = account(&t, "control-plane").await;
    let egress = account(&t, "egress-tier").await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let public = http_app(&t);

    let ok = send(
        &sandbox,
        req("GET", "/api/internal/sandbox/commands", Some(&cp), None),
        None,
    )
    .await;
    assert_eq!(ok.status(), 204, "nothing differs");
    // The egress tier's own account is not a control plane (least privilege).
    let res = send(
        &sandbox,
        req("GET", "/api/internal/sandbox/commands", Some(&egress), None),
        None,
    )
    .await;
    assert_eq!(res.status(), 403);
    assert_eq!(body_json(res).await["code"], "forbidden");
    // The single-sandbox route has the same guard; an unknown sandbox is a 404 problem.
    let res = send(
        &sandbox,
        req("GET", "/api/internal/sandbox/th-99", Some(&egress), None),
        None,
    )
    .await;
    assert_eq!(res.status(), 403);
    let res = send(
        &sandbox,
        req("GET", "/api/internal/sandbox/th-99", Some(&cp), None),
        None,
    )
    .await;
    assert_eq!(res.status(), 404);
    assert_eq!(body_json(res).await["code"], "not_found");
    let res = send(
        &sandbox,
        req("GET", "/api/internal/sandbox/commands", None, None),
        None,
    )
    .await;
    assert_eq!(res.status(), 401);
    // Not served on the main listener.
    let res = send(
        &public,
        req("GET", "/api/internal/sandbox/commands", Some(&cp), None),
        None,
    )
    .await;
    assert_eq!(res.status(), 404);
    // Not in the public document.
    let doc = support::body_text(
        send(
            &public,
            req("GET", "/api/v1/openapi.json", None, None),
            None,
        )
        .await,
    )
    .await;
    assert!(!doc.contains("/sandbox/commands"));
}

#[tokio::test]
async fn an_empty_account_list_refuses_everyone_and_a_disabled_module_answers_503() {
    let t = app("").await;
    enable(&t).await;
    let cp = account(&t, "control-plane").await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let res = send(
        &sandbox,
        req("GET", "/api/internal/sandbox/commands", Some(&cp), None),
        None,
    )
    .await;
    assert_eq!(res.status(), 403);

    let t = app("control-plane").await;
    gate(&t, false).await;
    let cp = account(&t, "control-plane").await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let res = send(
        &sandbox,
        req("GET", "/api/internal/sandbox/commands", Some(&cp), None),
        None,
    )
    .await;
    assert_eq!(res.status(), 503, "the kill switch silences the API");
}

#[tokio::test]
async fn the_action_routes_and_the_error_documents_are_reachable() {
    let t = app("control-plane").await;
    enable(&t).await;
    let cp = account(&t, "control-plane").await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();

    // `:ack` and `:writeBack` reach their handlers (a problem document, not a router 404).
    let ack = json!({"generation": 1, "outcome": "ok"});
    let res = send(
        &sandbox,
        req(
            "POST",
            "/api/internal/sandbox/th-1/driver-commands/5:ack",
            Some(&cp),
            Some(ack),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 404);
    let body = body_json(res).await;
    assert_eq!(body["code"], "not_found");
    let wb = json!({"sandbox": "th-1", "generation": 1, "fence": 1, "content": "x"});
    let path = format!(
        "/api/internal/sandbox/credentials/{}:writeBack",
        uuid::Uuid::now_v7()
    );
    let res = send(
        &sandbox,
        req("POST", &path, Some(&cp), Some(wb.clone())),
        None,
    )
    .await;
    assert_eq!(res.status(), 404);
    assert_eq!(body_json(res).await["code"], "not_found");
    // A segment without the action is not a route of the API.
    let path = format!("/api/internal/sandbox/credentials/{}", uuid::Uuid::now_v7());
    let res = send(&sandbox, req("POST", &path, Some(&cp), Some(wb)), None).await;
    assert_eq!(res.status(), 404);

    // Stable error documents for the rest.
    let report = json!({"generation": 1, "transition": "claim", "attempt": 1, "state": "claiming"});
    let res = send(
        &sandbox,
        req(
            "POST",
            "/api/internal/sandbox/th-1/state",
            Some(&cp),
            Some(report),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 404);
    assert_eq!(
        res_content_type(&sandbox, &cp).await,
        "application/problem+json"
    );
    let res = send(
        &sandbox,
        req("GET", "/api/internal/sandbox/th-1/binding", Some(&cp), None),
        None,
    )
    .await;
    assert_eq!(res.status(), 404);
}

async fn res_content_type(sandbox: &wrapt_http::HttpApp, token: &str) -> String {
    let res = send(
        sandbox,
        req(
            "GET",
            "/api/internal/sandbox/th-1/binding",
            Some(token),
            None,
        ),
        None,
    )
    .await;
    res.headers()
        .get(header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn the_credentials_route_is_guarded_fenced_and_never_cached() {
    let t = app("control-plane").await;
    enable(&t).await;
    let cp = account(&t, "control-plane").await;
    let egress = account(&t, "egress-tier").await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let path = "/api/internal/sandbox/th-1/credentials?generation=1";

    // Only a listed control-plane account; the egress tier's account is not one.
    let res = send(&sandbox, req("GET", path, Some(&egress), None), None).await;
    assert_eq!(res.status(), 403);
    let res = send(&sandbox, req("GET", path, None, None), None).await;
    assert_eq!(res.status(), 401);
    // The control plane reaches the handler: an unknown sandbox is a 404 problem document.
    let res = send(&sandbox, req("GET", path, Some(&cp), None), None).await;
    assert_eq!(res.status(), 404);
    assert_eq!(body_json(res).await["code"], "not_found");
    // The generation is required.
    let res = send(
        &sandbox,
        req(
            "GET",
            "/api/internal/sandbox/th-1/credentials",
            Some(&cp),
            None,
        ),
        None,
    )
    .await;
    assert!(res.status().is_client_error());
    // Not served on the main listener, not in the public document.
    let public = http_app(&t);
    let res = send(&public, req("GET", path, Some(&cp), None), None).await;
    assert_eq!(res.status(), 404);
    let doc = support::body_text(
        send(
            &public,
            req("GET", "/api/v1/openapi.json", None, None),
            None,
        )
        .await,
    )
    .await;
    assert!(!doc.contains("/credentials?generation") && !doc.contains("/sandbox/{id}/credentials"));
}

#[tokio::test]
async fn a_control_plane_reads_a_referenced_runner_secret_and_nobody_else_does() {
    const VALUE: &str = "ghp_fictionalMARKERvalue0123456789";
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let key = support::integrations::master_key();
    let cfg = config(
        &test,
        &[
            ("WRAPT__SERVER__SANDBOX_LISTEN", SANDBOX_LISTEN),
            ("WRAPT__THREADS__CONTROL_PLANE_ACCOUNTS", "control-plane"),
            ("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", key.as_str()),
        ],
    );
    let t = build_on(test, cfg, wrapt_app::ProcessRole::Server, vec![]).await;
    load_fixture_people(&t).await;
    enable(&t).await;
    sqlx::query(
        "INSERT INTO threads.runner_profile (name, kind, secret_refs, enabled)
         VALUES ('mac-mini', 'host', '{\"repo_token\": \"store:repo_token\"}', true),
                ('bare', 'host', '{}', true)",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    let admin = wrapt_testkit::ctx_for(
        wrapt_core::principal::Principal::new(
            support::MAYA,
            wrapt_core::principal::Role::Admin,
            wrapt_core::principal::PrincipalKind::Session,
        ),
        t.clock.clone(),
    );
    let store = t.app.platform.runner_secrets();
    for profile in ["mac-mini", "bare"] {
        for name in ["repo_token", "unreferenced"] {
            store
                .set(&admin, profile, name, VALUE.to_owned().into())
                .await
                .unwrap();
        }
    }
    let cp = account(&t, "control-plane").await;
    let egress = account(&t, "egress-tier").await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let get = |path: &str, token: Option<&str>| req("GET", path, token, None);

    let res = send(
        &sandbox,
        get(
            "/api/internal/sandbox/runners/mac-mini/secrets/repo_token?owner=o1",
            Some(&cp),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers().get("cache-control").unwrap(), "no-store");
    assert_eq!(body_json(res).await, json!({"value": VALUE}));
    // The call leases nothing.
    let leases: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.runner_lease")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(leases, 0);

    // Not a control plane, or no token: refused before any lookup.
    for token in [Some(egress.as_str()), None] {
        let res = send(
            &sandbox,
            get(
                "/api/internal/sandbox/runners/mac-mini/secrets/repo_token",
                token,
            ),
            None,
        )
        .await;
        assert_eq!(res.status(), if token.is_some() { 403 } else { 401 });
        assert!(!body_text_of(res).await.contains(VALUE));
    }
    // Set but not referenced, an unreferenced profile, an unknown profile: 404 without a value.
    for path in [
        "/api/internal/sandbox/runners/mac-mini/secrets/unreferenced",
        "/api/internal/sandbox/runners/bare/secrets/repo_token",
        "/api/internal/sandbox/runners/nobody/secrets/repo_token",
    ] {
        let res = send(&sandbox, get(path, Some(&cp)), None).await;
        assert_eq!(res.status(), 404, "{path}");
        assert!(!body_text_of(res).await.contains(VALUE));
    }
    // Not served on the main listener.
    let res = send(
        &http_app(&t),
        get(
            "/api/internal/sandbox/runners/mac-mini/secrets/repo_token",
            Some(&cp),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 404);
}

async fn body_text_of(res: axum::http::Response<axum::body::Body>) -> String {
    support::body_text(res).await
}

/// M3: two listed control-plane accounts open the same secret; the audit rows name each account
/// (a service account's principal is the system user for all of them, so the name has to be
/// carried), and no row holds the value.
#[tokio::test]
async fn the_secret_open_audit_names_the_control_plane_account_that_asked() {
    const VALUE: &str = "ghp_fictionalMARKERvalueM3a0123456789";
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let key = support::integrations::master_key();
    let cfg = config(
        &test,
        &[
            ("WRAPT__SERVER__SANDBOX_LISTEN", SANDBOX_LISTEN),
            (
                "WRAPT__THREADS__CONTROL_PLANE_ACCOUNTS",
                "control-plane,control-plane-b",
            ),
            ("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", key.as_str()),
        ],
    );
    let t = build_on(test, cfg, wrapt_app::ProcessRole::Server, vec![]).await;
    load_fixture_people(&t).await;
    enable(&t).await;
    sqlx::query(
        "INSERT INTO threads.runner_profile (name, kind, secret_refs, enabled)
         VALUES ('mac-mini', 'host', '{\"repo_token\": \"store:repo_token\"}', true)",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    let admin = wrapt_testkit::ctx_for(
        wrapt_core::principal::Principal::new(
            support::MAYA,
            wrapt_core::principal::Role::Admin,
            wrapt_core::principal::PrincipalKind::Session,
        ),
        t.clock.clone(),
    );
    t.app
        .platform
        .runner_secrets()
        .set(&admin, "mac-mini", "repo_token", VALUE.to_owned().into())
        .await
        .unwrap();
    let a = account(&t, "control-plane").await;
    let b = account(&t, "control-plane-b").await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    // Both accounts are bound to the profile (OV4a).
    for name in ["control-plane", "control-plane-b"] {
        sqlx::query(
            "INSERT INTO threads.runner_binding (profile, account, bound_at)
             VALUES ('mac-mini', $1, now())",
        )
        .bind(name)
        .execute(t.test.admin())
        .await
        .unwrap();
    }
    for token in [&a, &b] {
        let res = send(
            &sandbox,
            req(
                "GET",
                "/api/internal/sandbox/runners/mac-mini/secrets/repo_token?owner=o1",
                Some(token),
                None,
            ),
            None,
        )
        .await;
        assert_eq!(res.status(), 200);
    }
    let rows: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(e) FROM audit.entry e WHERE action = 'integrations.runner_secret_open' \
         ORDER BY occurred_at, id",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    let text: Vec<String> = rows.iter().map(Value::to_string).collect();
    assert!(text.iter().all(|r| !r.contains(VALUE)));
    for (row, name) in text.iter().zip(["control-plane", "control-plane-b"]) {
        assert!(row.contains(&format!("\"{name}\"")), "{name} in {row}");
    }
    assert_ne!(
        rows[0]["actor"], rows[1]["actor"],
        "the actor of the two rows differs"
    );
    // Every service account's principal is the system user, so `caller` is that user for both;
    // the account name is what tells them apart.
    assert_eq!(rows[0]["details"]["account"], "control-plane");
    assert_eq!(rows[1]["details"]["account"], "control-plane-b");
}

/// OV2: the managed local runner's account passes by **id**, only while `threads.local_runner` is
/// on; a same-named account of someone else never passes, and neither does the account once the
/// setting is off.
#[tokio::test]
async fn the_managed_runners_account_passes_by_id_while_the_setting_is_on() {
    let t = app("").await;
    enable(&t).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let create = |name: &'static str| {
        let t = &t;
        async move {
            t.app
                .platform
                .identity
                .service_accounts()
                .create(
                    &Ctx::system("test", t.clock.clone()),
                    CreateServiceAccount {
                        name: name.to_owned(),
                        scopes: vec!["sandbox:admin".parse::<Scope>().unwrap()],
                        expires_in_days: None,
                    },
                )
                .await
                .unwrap()
        }
    };
    let runner = create("local-runner").await;
    let other = create("other-plane").await;
    let status = |token: String| {
        let sandbox = &sandbox;
        async move {
            send(
                sandbox,
                req("GET", "/api/internal/sandbox/commands", Some(&token), None),
                None,
            )
            .await
            .status()
        }
    };
    // Setting off (the default): the account is not on the list, so it is refused.
    assert_eq!(status(runner.token.clone()).await, 403);

    let record = |enabled: bool, id: uuid::Uuid| {
        let t = &t;
        async move {
            sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ('threads.local_runner', $1, 1, $2, now()) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
                .bind(json!({
                    "enabled": enabled,
                    "profile": "managed-local",
                    "service_account_id": id,
                    "acknowledged_by": wrapt_identity::SYSTEM_USER_ID,
                    "acknowledged_at": "2026-11-30T10:00:00Z",
                }))
                .bind(json!({"type": "user", "user_id": wrapt_identity::SYSTEM_USER_ID}))
                .execute(t.test.admin())
                .await
                .unwrap();
            t.app.platform.settings.load().await.unwrap();
        }
    };
    record(true, runner.id).await;
    assert_eq!(status(runner.token.clone()).await, 204);
    // Another account is refused whatever its name; so is a second token of the same name that
    // is not the recorded account.
    assert_eq!(status(other.token.clone()).await, 403);
    // Off again: refused.
    record(false, runner.id).await;
    assert_eq!(status(runner.token.clone()).await, 403);
}

/// OV2: the managed profile's announce is stamped in the status key when the managed
/// account makes it, and only then; another listed control-plane account announcing the same
/// profile name leaves no stamp, and neither does a profile update.
#[tokio::test]
async fn the_announce_stamp_is_recorded_for_the_managed_account_only() {
    use wrapt_threads::runner::local::LOCAL_RUNNER_STATUS;
    let t = app("control-plane").await;
    enable(&t).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let cp = account(&t, "control-plane").await;
    let runner = t
        .app
        .platform
        .identity
        .service_accounts()
        .create(
            &Ctx::system("test", t.clock.clone()),
            CreateServiceAccount {
                name: "local-runner".to_owned(),
                scopes: vec!["sandbox:admin".parse::<Scope>().unwrap()],
                expires_in_days: None,
            },
        )
        .await
        .unwrap();
    sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ('threads.local_runner', $1, 1, $2, now()) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
        .bind(json!({
            "enabled": true,
            "profile": "managed-local",
            "service_account_id": runner.id,
            "acknowledged_by": wrapt_identity::SYSTEM_USER_ID,
            "acknowledged_at": "2026-11-30T10:00:00Z",
        }))
        .bind(json!({"type": "user", "user_id": wrapt_identity::SYSTEM_USER_ID}))
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app.platform.settings.load().await.unwrap();
    let announce = |token: String| {
        let sandbox = &sandbox;
        async move {
            send(
                sandbox,
                req(
                    "POST",
                    "/api/internal/sandbox/runners/managed-local:announce",
                    Some(&token),
                    Some(json!({
                        "kind": "host",
                        "capabilities": {"docker_in_thread": "none", "isolation": "process"},
                        "backend_identity": "host:laptop.example",
                    })),
                ),
                None,
            )
            .await
            .status()
        }
    };
    let stamp = || {
        t.app
            .platform
            .settings
            .get(&LOCAL_RUNNER_STATUS)
            .announced_at
    };
    // The managed profile is bound to the managed account (OV4a): a listed control plane is
    // refused and writes no stamp.
    sqlx::query(
        "INSERT INTO threads.runner_binding (profile, account, bound_at)
         VALUES ('managed-local', 'local-runner', now())",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    assert_eq!(announce(cp).await, 403);
    assert_eq!(
        stamp(),
        None,
        "a listed control plane is not the managed account"
    );
    assert_eq!(announce(runner.token).await, 200);
    assert!(
        stamp().is_some(),
        "the managed account's announce is stamped"
    );
}

/// OV4i (D5): the Lima runner's account passes by **id**, while the phase is `enabled` or
/// `stopping` (the drain still needs it) and not in `setup` or `off`; a same-named account of
/// someone else never passes, and the account stops passing at once when the setting records
/// another id.
#[tokio::test]
async fn the_lima_runners_account_passes_by_id_while_enabled_or_stopping_only() {
    let t = app("").await;
    enable(&t).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let create = |name: &'static str| {
        let t = &t;
        async move {
            t.app
                .platform
                .identity
                .service_accounts()
                .create(
                    &Ctx::system("test", t.clock.clone()),
                    CreateServiceAccount {
                        name: name.to_owned(),
                        scopes: vec!["sandbox:admin".parse::<Scope>().unwrap()],
                        expires_in_days: None,
                    },
                )
                .await
                .unwrap()
        }
    };
    // Not the name the Lima setup gives its account (`lima-runner`): that one acts only for its
    // own bound profile, which this test does not poll.
    let runner = create("lima-plane").await;
    // Another account is another id whatever its name: refused unless the setting records it.
    let twin = create("lima-plane-twin").await;
    // Each account polls a profile of its own: a poll claims the profile it names for the first
    // account that asks (binding), so one profile would turn the second account away for that
    // reason, not for the trust term under test.
    let status = |token: String, profile: &'static str| {
        let sandbox = &sandbox;
        async move {
            send(
                sandbox,
                req(
                    "GET",
                    &format!("/api/internal/sandbox/commands?runner={profile}"),
                    Some(&token),
                    None,
                ),
                None,
            )
            .await
            .status()
        }
    };
    let record = |phase: &'static str, id: uuid::Uuid| {
        let t = &t;
        async move {
            sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ('threads.lima_runner', $1, 1, $2, now()) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
                .bind(json!({
                    "phase": phase,
                    "service_account_id": id,
                    "acknowledged_by": wrapt_identity::SYSTEM_USER_ID,
                    "acknowledged_at": "2026-12-02T10:00:00Z",
                }))
                .bind(json!({"type": "user", "user_id": wrapt_identity::SYSTEM_USER_ID}))
                .execute(t.test.admin())
                .await
                .unwrap();
            t.app.platform.settings.load().await.unwrap();
        }
    };
    // Nothing recorded yet, and the phases `off` and `setup`: refused.
    assert_eq!(status(runner.token.clone(), "profile-a").await, 403);
    for phase in ["off", "setup"] {
        record(phase, runner.id).await;
        assert_eq!(
            status(runner.token.clone(), "profile-a").await,
            403,
            "phase {phase}"
        );
    }
    // On, and through the drain: accepted.
    for phase in ["enabled", "stopping"] {
        record(phase, runner.id).await;
        assert_eq!(
            status(runner.token.clone(), "profile-a").await,
            204,
            "phase {phase}"
        );
        // Another account is refused, by id.
        assert_eq!(
            status(twin.token.clone(), "profile-b").await,
            403,
            "twin in {phase}"
        );
    }
    // The setting records another id: the former account stops passing at once.
    record("enabled", twin.id).await;
    assert_eq!(status(runner.token.clone(), "profile-a").await, 403);
    assert_eq!(status(twin.token.clone(), "profile-b").await, 204);
    // Back to off: refused again.
    record("off", twin.id).await;
    assert_eq!(status(twin.token.clone(), "profile-b").await, 403);
}

/// OV4b: a machine with a pairing token has no bearer token, so the claim and status routes sit
/// outside the service-account guard. They answer with their own problem codes (not the platform's
/// `unauthenticated` and not the guard's `forbidden`), on the sandbox listener only.
#[tokio::test]
async fn the_runner_pairing_routes_need_no_bearer_token_and_exist_on_the_sandbox_listener_only() {
    // No control-plane account is listed at all: the guard would refuse every route it covers.
    let t = app("").await;
    enable(&t).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let public = http_app(&t);

    let status =
        json!({"pairing_id": uuid::Uuid::now_v7().to_string(), "t": 0, "signature": "AAAA"});
    let res = send(
        &sandbox,
        req(
            "POST",
            "/api/internal/runner-pairing/v1/status",
            None,
            Some(status.clone()),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 404);
    assert_eq!(body_json(res).await["code"], "unknown_pairing");
    let res = send(
        &sandbox,
        req(
            "POST",
            "/api/internal/runner-pairing/v1/claim",
            None,
            Some(json!({})),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 422);
    assert_eq!(body_json(res).await["code"], "validation_failed");
    // Not served on the main listener, and not in the public document.
    let res = send(
        &public,
        req(
            "POST",
            "/api/internal/runner-pairing/v1/status",
            None,
            Some(status.clone()),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 404);
    let doc = support::body_text(
        send(
            &public,
            req("GET", "/api/v1/openapi.json", None, None),
            None,
        )
        .await,
    )
    .await;
    assert!(!doc.contains("runner-pairing/v1"));
    // The guarded routes beside them still refuse a caller with no token.
    let res = send(
        &sandbox,
        req("GET", "/api/internal/sandbox/commands", None, None),
        None,
    )
    .await;
    assert_eq!(res.status(), 401);

    // The kill switch silences the pairing routes too.
    let t = app("").await;
    gate(&t, false).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let res = send(
        &sandbox,
        req(
            "POST",
            "/api/internal/runner-pairing/v1/status",
            None,
            Some(status),
        ),
        None,
    )
    .await;
    let st = res.status();
    let txt = support::body_text(res).await;
    assert_eq!(st, 503, "{txt}");
}

/// OV4b: a confirmed paired runner's real token passes the platform's authentication, and the
/// guard then wants the machine's proof over the full request path. The same token without it
/// (a leaked token) is refused with `401 runner_proof_invalid`.
#[tokio::test]
async fn a_confirmed_paired_account_needs_the_machines_proof_on_the_real_guard() {
    // The paired account is not in the control-plane list.
    let t = app("control-plane").await;
    enable(&t).await;
    let created = t
        .app
        .platform
        .identity
        .service_accounts()
        .create(
            &Ctx::system("test", t.clock.clone()),
            CreateServiceAccount {
                name: format!("runner-{}", uuid::Uuid::now_v7().simple()),
                scopes: vec!["sandbox:admin".parse::<Scope>().unwrap()],
                expires_in_days: None,
            },
        )
        .await
        .unwrap();
    let key = wrapt_runner_pairing::MachineKey::generate().unwrap();
    sqlx::query(
        "INSERT INTO threads.runner_pairing
            (id, profile, adopting, method, state, public_key, fingerprint, hostname, kind,
             backend_identity, account_id, account_name, created_at, confirmed_at)
         VALUES ($1, 'build-1', false, 'code', 'confirmed', $2, $3, 'build-1.example', 'docker',
                 'docker:fictional', $4, $5, now(), now())",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(key.public_line())
    .bind(key.fingerprint())
    .bind(created.id)
    .bind(&created.name)
    .execute(t.test.admin())
    .await
    .unwrap();
    // A paired account serves only the profiles it is bound to (pairing binds it).
    sqlx::query("INSERT INTO threads.runner_binding (profile, account, bound_at) VALUES ('build-1', $1, now())")
        .bind(&created.name)
        .execute(t.test.admin())
        .await
        .unwrap();
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();

    // The path the machine requests, whole: the proof signs it as sent.
    let path = "/api/internal/sandbox/commands?runner=build-1";
    let now = wrapt_core::time::Clock::now(&*t.clock)
        .as_jiff()
        .as_second();
    let proof = wrapt_runner_pairing::sign_proof(&key, "GET", path, now);
    let mut with_proof = req("GET", path, Some(&created.token), None);
    with_proof
        .headers_mut()
        .insert("wrapt-runner-proof", proof.parse().unwrap());
    let res = send(&sandbox, with_proof, None).await;
    let status = res.status();
    let text = support::body_text(res).await;
    assert!(
        status == 200 || status == 204,
        "a valid proof reaches the route: {status} {text}"
    );

    // The same token without the proof, or with a proof for another path, is a 401.
    let res = send(&sandbox, req("GET", path, Some(&created.token), None), None).await;
    assert_eq!(res.status(), 401);
    assert_eq!(body_json(res).await["code"], "runner_proof_invalid");
    let elsewhere =
        wrapt_runner_pairing::sign_proof(&key, "GET", "/sandbox/commands?runner=build-1", now);
    let mut stripped = req("GET", path, Some(&created.token), None);
    stripped
        .headers_mut()
        .insert("wrapt-runner-proof", elsewhere.parse().unwrap());
    let res = send(&sandbox, stripped, None).await;
    assert_eq!(res.status(), 401);
    // Another machine's key is a key change.
    let other = wrapt_runner_pairing::MachineKey::generate().unwrap();
    let mut theirs = req("GET", path, Some(&created.token), None);
    theirs.headers_mut().insert(
        "wrapt-runner-proof",
        wrapt_runner_pairing::sign_proof(&other, "GET", path, now)
            .parse()
            .unwrap(),
    );
    let res = send(&sandbox, theirs, None).await;
    assert_eq!(res.status(), 403);
    assert_eq!(body_json(res).await["code"], "runner_key_changed");
}

// --- runner accounts are not the egress tier (plan runner-egress-scope) --------------------------

const EGRESS_DIRECTORY: &str = "/api/internal/sandbox/egress";
const EGRESS_RECORDS: &str = "/api/internal/sandbox/egress/records";

/// A sandbox id with a live agent grant, and one that never had any.
const LIVE_SANDBOX: &str = "sb-fictional-live";
const UNKNOWN_SANDBOX: &str = "sb-fictional-never";

/// A batch that names a sandbox of somebody else.
fn other_sandbox_batch() -> Value {
    serde_json::to_value(RecordBatch {
        records: vec![EgressRecord {
            id: uuid::Uuid::now_v7().to_string(),
            grant_id: None,
            sandbox: "sb-fictional-other".to_owned(),
            subject: "TH-1".to_owned(),
            channel: Channel::Connect,
            host: "api.example".to_owned(),
            port: 443,
            decision: Verdict::Deny,
            reason: Some("not_allowed".to_owned()),
            bytes_up: 1,
            bytes_down: 2,
            duration_ms: 3,
            at: "2026-10-25T10:00:00Z".parse().unwrap(),
        }],
    })
    .unwrap()
}

/// What an egress request carries: the machine's proof over the full path, or none.
fn egress_request(
    method: &str,
    path: &str,
    token: &str,
    proof: Option<&wrapt_runner_pairing::MachineKey>,
    now: i64,
) -> Request<Body> {
    let body = (method == "POST").then(other_sandbox_batch);
    let mut request = req(method, path, Some(token), body);
    if let Some(key) = proof {
        request.headers_mut().insert(
            "wrapt-runner-proof",
            wrapt_runner_pairing::sign_proof(key, method, path, now)
                .parse()
                .unwrap(),
        );
    }
    request
}

fn now_of(t: &TestApp) -> i64 {
    wrapt_core::time::Clock::now(&*t.clock)
        .as_jiff()
        .as_second()
}

async fn egress_audit_rows(t: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM audit.entry WHERE action LIKE 'egress.%'")
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

/// The problem without what names the request.
fn without_request_metadata(mut problem: Value) -> Value {
    let object = problem.as_object_mut().unwrap();
    object.remove("instance");
    object.remove("request_id");
    problem
}

/// Every egress route answers `403` for `token` (with `proof` on each request when given): the
/// directory; the session route for a sandbox with a live grant and for an unknown one, both the
/// same problem; and a record batch naming another sandbox, which writes nothing.
async fn assert_refused_on_the_egress_routes(
    t: &TestApp,
    token: &str,
    proof: Option<&wrapt_runner_pairing::MachineKey>,
) {
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let before = egress_audit_rows(t).await;
    let now = now_of(t);
    let status_of = |res: &axum::http::Response<Body>| res.status().as_u16();

    let res = send(
        &sandbox,
        egress_request("GET", EGRESS_DIRECTORY, token, proof, now),
        None,
    )
    .await;
    assert_eq!(status_of(&res), 403, "the directory");
    assert_eq!(body_json(res).await["code"], "forbidden");

    let mut problems = Vec::new();
    for id in [LIVE_SANDBOX, UNKNOWN_SANDBOX] {
        let path = format!("/api/internal/sandbox/{id}/session");
        let res = send(
            &sandbox,
            egress_request("GET", &path, token, proof, now),
            None,
        )
        .await;
        assert_eq!(status_of(&res), 403, "the session of {id}");
        let problem = body_json(res).await;
        assert!(problem.get("token").is_none(), "{problem}");
        problems.push(without_request_metadata(problem));
    }
    assert_eq!(
        problems[0], problems[1],
        "a refused caller learns nothing about which sandboxes exist"
    );

    let res = send(
        &sandbox,
        egress_request("POST", EGRESS_RECORDS, token, proof, now),
        None,
    )
    .await;
    assert_eq!(status_of(&res), 403, "the records");
    assert_eq!(
        egress_audit_rows(t).await,
        before,
        "a refused caller writes no audit row"
    );
}

/// A service account with the one scope every runner's account holds.
async fn runner_account(t: &TestApp, name: &str) -> wrapt_identity::CreatedServiceAccount {
    t.app
        .platform
        .identity
        .service_accounts()
        .create(
            &Ctx::system("test", t.clock.clone()),
            CreateServiceAccount {
                name: name.to_owned(),
                scopes: vec!["sandbox:admin".parse::<Scope>().unwrap()],
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
}

/// A paired account bound to `build-1` with a pairing in `state`.
async fn paired(
    t: &TestApp,
    state: &str,
) -> (
    wrapt_identity::CreatedServiceAccount,
    wrapt_runner_pairing::MachineKey,
) {
    let created = runner_account(t, &format!("runner-{}", uuid::Uuid::now_v7().simple())).await;
    let key = wrapt_runner_pairing::MachineKey::generate().unwrap();
    sqlx::query(
        "INSERT INTO threads.runner_pairing
            (id, profile, adopting, method, state, public_key, fingerprint, hostname, kind,
             backend_identity, account_id, account_name, created_at, confirmed_at)
         VALUES ($1, 'build-1', false, 'code', $6, $2, $3, 'build-1.example', 'docker',
                 'docker:fictional', $4, $5, now(), CASE WHEN $6 = 'confirmed' THEN now() END)",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(key.public_line())
    .bind(key.fingerprint())
    .bind(created.id)
    .bind(&created.name)
    .bind(state)
    .execute(t.test.admin())
    .await
    .unwrap();
    if state == "confirmed" {
        sqlx::query("INSERT INTO threads.runner_binding (profile, account, bound_at) VALUES ('build-1', $1, now())")
            .bind(&created.name)
            .execute(t.test.admin())
            .await
            .unwrap();
    }
    (created, key)
}

async fn put_setting(t: &TestApp, key: &str, value: Value) {
    sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ($1, $2, 1, $3, now()) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
        .bind(key)
        .bind(value)
        .bind(json!({"type": "user", "user_id": wrapt_identity::SYSTEM_USER_ID}))
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app.platform.settings.load().await.unwrap();
}

#[tokio::test]
async fn a_paired_runners_account_is_refused_on_the_egress_routes() {
    let t = app("control-plane").await;
    enable(&t).await;
    let (account, key) = paired(&t, "confirmed").await;
    // A live grant: before the fix the session route minted its agent token for this account.
    let _ = support::mcp::agent(&t, support::TOM, LIVE_SANDBOX).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();

    // The token is a live runner account: its own threads route passes with the machine's proof.
    let path = "/api/internal/sandbox/commands?runner=build-1";
    let res = send(
        &sandbox,
        egress_request("GET", path, &account.token, Some(&key), now_of(&t)),
        None,
    )
    .await;
    assert!(
        [200, 204].contains(&res.status().as_u16()),
        "{}",
        res.status()
    );

    assert_refused_on_the_egress_routes(&t, &account.token, Some(&key)).await;
}

#[tokio::test]
async fn an_unconfirmed_pairing_or_a_missing_or_invalid_proof_is_refused_on_the_egress_routes() {
    let t = app("control-plane").await;
    enable(&t).await;
    let _ = support::mcp::agent(&t, support::TOM, LIVE_SANDBOX).await;
    let (pending, pending_key) = paired(&t, "pending").await;
    let (confirmed, _key) = paired(&t, "confirmed").await;
    let other = wrapt_runner_pairing::MachineKey::generate().unwrap();

    // A pending pairing's account, with and without its machine's proof.
    assert_refused_on_the_egress_routes(&t, &pending.token, Some(&pending_key)).await;
    assert_refused_on_the_egress_routes(&t, &pending.token, None).await;
    // A confirmed pairing's token without a proof, and with another machine's proof.
    assert_refused_on_the_egress_routes(&t, &confirmed.token, None).await;
    assert_refused_on_the_egress_routes(&t, &confirmed.token, Some(&other)).await;
}

#[tokio::test]
async fn the_managed_local_runners_account_is_refused_on_the_egress_routes() {
    let t = app("").await;
    enable(&t).await;
    let runner = runner_account(&t, "local-runner").await;
    put_setting(
        &t,
        "threads.local_runner",
        json!({
            "enabled": true,
            "profile": "managed-local",
            "service_account_id": runner.id,
            "acknowledged_by": wrapt_identity::SYSTEM_USER_ID,
            "acknowledged_at": "2026-11-30T10:00:00Z",
        }),
    )
    .await;
    let _ = support::mcp::agent(&t, support::TOM, LIVE_SANDBOX).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let res = send(
        &sandbox,
        req(
            "GET",
            "/api/internal/sandbox/commands",
            Some(&runner.token),
            None,
        ),
        None,
    )
    .await;
    assert_eq!(
        res.status(),
        204,
        "the account passes by id on its threads route"
    );
    assert_refused_on_the_egress_routes(&t, &runner.token, None).await;
}

#[tokio::test]
async fn the_lima_runners_account_is_refused_on_the_egress_routes() {
    let t = app("").await;
    enable(&t).await;
    let runner = runner_account(&t, "lima-plane").await;
    put_setting(
        &t,
        "threads.lima_runner",
        json!({
            "phase": "enabled",
            "service_account_id": runner.id,
            "acknowledged_by": wrapt_identity::SYSTEM_USER_ID,
            "acknowledged_at": "2026-12-02T10:00:00Z",
        }),
    )
    .await;
    let _ = support::mcp::agent(&t, support::TOM, LIVE_SANDBOX).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let res = send(
        &sandbox,
        req(
            "GET",
            "/api/internal/sandbox/commands?runner=profile-a",
            Some(&runner.token),
            None,
        ),
        None,
    )
    .await;
    assert_eq!(
        res.status(),
        204,
        "the account passes by id on its threads route"
    );
    assert_refused_on_the_egress_routes(&t, &runner.token, None).await;
}

#[tokio::test]
async fn a_listed_control_plane_account_is_refused_on_the_egress_routes() {
    let t = app("control-plane").await;
    enable(&t).await;
    let cp = account(&t, "control-plane").await;
    let _ = support::mcp::agent(&t, support::TOM, LIVE_SANDBOX).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let res = send(
        &sandbox,
        req("GET", "/api/internal/sandbox/commands", Some(&cp), None),
        None,
    )
    .await;
    assert_eq!(res.status(), 204, "the account passes on its threads route");
    assert_refused_on_the_egress_routes(&t, &cp, None).await;
}

// --- OV4c T10: the link between Wrapt and a paired runner, on the real app ------------------------
pub(crate) mod link {
    use std::net::SocketAddr;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;
    use tokio::task::JoinHandle;
    use tokio_util::sync::CancellationToken;
    use uuid::Uuid;
    use wrapt_core::Ctx;
    use wrapt_core::principal::Scope;
    use wrapt_identity::CreateServiceAccount;
    use wrapt_runner_link::{
        AcceptedState, LinkError, LinkKey, PeerKey, Preface, Refusal, RunnerLink, StreamKind,
        UpdateSide, runner_start, server_config_pinned, tls_accept,
    };
    use wrapt_runner_pairing::MachineKey;
    use wrapt_threads::runner::link::{LinkHubHandle, LinkOptions, LinkTiming};

    use super::support::{self, TestApp, body_json, build_on, config, load_fixture_people, send};
    use super::{SANDBOX_LISTEN, enable, grant_platform_roles, req};

    /// Polls `f` until it answers `Some`, at most ~40 s.
    pub(crate) async fn until<T, F, Fut>(what: &str, mut f: F) -> T
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Option<T>>,
    {
        for _ in 0..800 {
            if let Some(v) = f().await {
                return v;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("timed out waiting for {what}");
    }

    async fn echo() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut tcp, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    while let Ok(n) = tcp.read(&mut buf).await {
                        if n == 0 || tcp.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        addr
    }

    type Dialed = Result<(RunnerLink, u16, AcceptedState), LinkError>;

    /// A machine that Wrapt dials: a TLS listener pinned on Wrapt's key.
    pub(crate) struct MachineEnd {
        pub(crate) addr: SocketAddr,
        links: tokio::sync::Mutex<mpsc::UnboundedReceiver<Dialed>>,
        accepts: Arc<AtomicUsize>,
        task: Mutex<Option<JoinHandle<()>>>,
    }

    impl MachineEnd {
        pub(crate) async fn start(
            bind: &str,
            key: &LinkKey,
            wrapt: PeerKey,
            pairing: Uuid,
            versions: &[u16],
        ) -> Self {
            let listener = {
                let mut bound = None;
                for _ in 0..100 {
                    if let Ok(l) = TcpListener::bind(bind).await {
                        bound = Some(l);
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                bound.expect("the machine end binds")
            };
            let addr = listener.local_addr().unwrap();
            let accepts = Arc::new(AtomicUsize::new(0));
            let (tx, rx) = mpsc::unbounded_channel();
            let config = server_config_pinned(key, wrapt).unwrap();
            let (count, versions) = (accepts.clone(), versions.to_vec());
            let task = tokio::spawn(async move {
                loop {
                    let Ok((tcp, _)) = listener.accept().await else {
                        return;
                    };
                    count.fetch_add(1, Ordering::SeqCst);
                    let (config, tx) = (config.clone(), tx.clone());
                    let preface = Preface {
                        versions: versions.clone(),
                        agent: "wrapt-sandbox-test".to_owned(),
                        pairing: pairing.to_string(),
                    };
                    tokio::spawn(async move {
                        let Ok((tls, _)) = tls_accept(tcp, config).await else {
                            return;
                        };
                        let _ = tx.send(runner_start(tls, &preface).await);
                    });
                }
            });
            Self {
                addr,
                links: tokio::sync::Mutex::new(rx),
                accepts,
                task: Mutex::new(Some(task)),
            }
        }

        async fn next(&self) -> Dialed {
            let mut rx = self.links.lock().await;
            tokio::time::timeout(Duration::from_secs(40), rx.recv())
                .await
                .expect("Wrapt dialed the machine")
                .expect("the machine end is alive")
        }

        pub(crate) async fn next_link(&self) -> RunnerLink {
            self.next().await.expect("an accepted link").0
        }

        /// Drops the machine end: its listener closes and the accepted links go away with it.
        pub(crate) async fn stop(&self) {
            let task = self.task.lock().unwrap().take();
            if let Some(task) = task {
                task.abort();
                let _ = task.await;
            }
        }
    }

    /// The real app with its sandbox listener served on a loopback port and the link hub started.
    struct Live {
        t: TestApp,
        sandbox: SocketAddr,
        hub: Option<LinkHubHandle>,
        server: CancellationToken,
        server_task: JoinHandle<Result<(), String>>,
    }

    pub(crate) fn fast() -> LinkOptions {
        LinkOptions {
            timing: LinkTiming {
                refresh: Duration::from_millis(100),
                lock_retry: Duration::from_millis(100),
                lock_check: Duration::from_millis(100),
                backoff_millis: Some((10, 100)),
            },
            ..LinkOptions::default()
        }
    }

    async fn live(seat_key: bool, console: Option<SocketAddr>) -> Live {
        Box::pin(live_with(seat_key, console, false)).await.0
    }

    /// As [`live`]; with `listed`, a service account named `egress-tier` also exists and is
    /// listed as the egress tier and as the console gateway (its token is the second result).
    async fn live_with(
        seat_key: bool,
        console: Option<SocketAddr>,
        listed: bool,
    ) -> (Live, String) {
        Box::pin(live_full(seat_key, console, listed, false)).await
    }

    /// As [`live_with`]; with `roomy`, `wrapt-http`'s own rate limits are raised far above any
    /// test's volume, so only the database limits of the pairing routes can answer `429`.
    async fn live_full(
        seat_key: bool,
        console: Option<SocketAddr>,
        listed: bool,
        roomy: bool,
    ) -> (Live, String) {
        use base64::Engine as _;
        let test = wrapt_testkit::TestDb::new().await.unwrap();
        grant_platform_roles(&test).await;
        let key =
            base64::engine::general_purpose::STANDARD.encode(b"fictional-link-seat-key-32-bytes");
        let console = console.map(|c| c.to_string());
        let mut settings = vec![
            ("WRAPT__SERVER__SANDBOX_LISTEN", SANDBOX_LISTEN),
            ("WRAPT__THREADS__CONTROL_PLANE_ACCOUNTS", "control-plane"),
        ];
        if seat_key {
            settings.push(("WRAPT__THREADS__SEAT_KEY", &key));
        }
        if let Some(c) = &console {
            settings.push(("WRAPT__THREADS__LINK__CONSOLE_ADDR", c));
        }
        let mut tier = String::new();
        let mut cfg = config(&test, &settings);
        let mut test = test;
        let raise = |cfg: &mut wrapt_app::config::AppConfig| {
            if roomy {
                let wide = wrapt_http::ratelimit::RateQuota::new(100_000, 1, 100_000);
                let limits = &mut cfg.http.rate_limits;
                limits.session = wide;
                limits.token = wide;
                limits.agent = wide;
                limits.agent_write = wide;
                limits.expensive = wide;
                limits.anonymous_auth = wide;
            }
        };
        raise(&mut cfg);
        if listed {
            // The account exists first, so the app can list it; the app is built again on the
            // same database.
            let first = build_on(test, cfg, wrapt_app::ProcessRole::Server, vec![]).await;
            let created = first
                .app
                .platform
                .identity
                .service_accounts()
                .create(
                    &Ctx::system("test", first.clock.clone()),
                    CreateServiceAccount {
                        name: "egress-tier".to_owned(),
                        scopes: vec!["sandbox:admin".parse::<Scope>().unwrap()],
                        expires_in_days: None,
                    },
                )
                .await
                .unwrap();
            tier = created.token;
            test = first.test;
            cfg = config(&test, &settings);
            raise(&mut cfg);
            cfg.sandbox.egress_accounts = vec![created.id];
            cfg.console.gateway_accounts = vec![created.id];
        }
        let t = build_on(test, cfg, wrapt_app::ProcessRole::Server, vec![]).await;
        load_fixture_people(&t).await;
        enable(&t).await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let sandbox = listener.local_addr().unwrap();
        let app = wrapt_app::http::sandbox_app_for(&t.app, sandbox).unwrap();
        let server = CancellationToken::new();
        let server_task = tokio::spawn(wrapt_app::http::serve(listener, app, server.clone()));
        let hub = wrapt_app::modules::threads::start_link_hub(&t.app, sandbox, fast()).await;
        let live = Live {
            t,
            sandbox,
            hub,
            server,
            server_task,
        };
        (live, tier)
    }

    impl Live {
        /// Stops the hub (releasing its database session) and the listener.
        async fn stop(mut self) {
            if let Some(hub) = self.hub.take() {
                hub.stop().await;
            }
            self.server.cancel();
            let _ = self.server_task.await;
        }

        async fn wrapt_peer(&self) -> PeerKey {
            let line: String =
                sqlx::query_scalar("SELECT public_key FROM threads.runner_link_key WHERE id = 1")
                    .fetch_one(self.t.test.admin())
                    .await
                    .unwrap();
            PeerKey::from_openssh(&line).unwrap()
        }

        /// A confirmed `wrapt_dials` pairing for `key`, with its account token.
        async fn pairing(&self, key: &MachineKey) -> (Uuid, String) {
            self.pairing_directed(key, "wrapt_dials").await
        }

        /// A confirmed pairing for `key` whose link goes the `direction` way.
        async fn pairing_directed(&self, key: &MachineKey, direction: &str) -> (Uuid, String) {
            let created = self
                .t
                .app
                .platform
                .identity
                .service_accounts()
                .create(
                    &Ctx::system("test", self.t.clock.clone()),
                    CreateServiceAccount {
                        name: format!("runner-{}", Uuid::now_v7().simple()),
                        scopes: vec!["sandbox:admin".parse::<Scope>().unwrap()],
                        expires_in_days: None,
                    },
                )
                .await
                .unwrap();
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO threads.runner_pairing
                    (id, profile, adopting, method, state, public_key, fingerprint, hostname, kind,
                     backend_identity, account_id, account_name, created_at, confirmed_at,
                     link_direction, link_state, link_changed_at)
                 VALUES ($1, 'build-1', false, 'code', 'confirmed', $2, $3, 'build-1.example',
                         'docker', 'docker:fictional', $4, $5, now(), now(), $6,
                         'waiting', now())",
            )
            .bind(id)
            .bind(if direction == "runner_dials" {
                // The acceptor looks the key up by the handshake's own text.
                link_key_of(key).public_key().to_openssh()
            } else {
                key.public_line()
            })
            .bind(key.fingerprint())
            .bind(created.id)
            .bind(&created.name)
            .bind(direction)
            .execute(self.t.test.admin())
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO threads.runner_binding (profile, account, bound_at)
                 VALUES ('build-1', $1, now())",
            )
            .bind(&created.name)
            .execute(self.t.test.admin())
            .await
            .unwrap();
            (id, created.token)
        }

        /// Points the pairing at the machine end and tells the hub.
        async fn point_at(&self, id: Uuid, end: SocketAddr) {
            sqlx::query("UPDATE threads.runner_pairing SET link_address = $2 WHERE id = $1")
                .bind(id)
                .bind(end.to_string())
                .execute(self.t.test.admin())
                .await
                .unwrap();
            self.hub.as_ref().expect("the hub runs").hub().wake();
        }

        async fn link_state(&self, id: Uuid) -> (Option<String>, Option<String>) {
            sqlx::query_as(
                "SELECT link_state, link_detail FROM threads.runner_pairing WHERE id = $1",
            )
            .bind(id)
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
        }

        async fn await_state(&self, id: Uuid, want: &str) -> Option<String> {
            until(&format!("link_state {want}"), || async {
                let (state, detail) = self.link_state(id).await;
                (state.as_deref() == Some(want)).then_some(detail)
            })
            .await
        }
    }

    pub(crate) fn link_key_of(key: &MachineKey) -> LinkKey {
        LinkKey::from_pkcs8_der(&key.to_pkcs8_der()).unwrap()
    }

    /// One HTTP/1.1 request over a stream with `connection: close`; the status.
    pub(crate) async fn http_over(
        link: &RunnerLink,
        kind: StreamKind,
        request: &str,
    ) -> (u16, String) {
        let mut stream = link.open(kind).await.expect("the stream opens");
        stream.write_all(request.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();
        let mut out = Vec::new();
        tokio::time::timeout(Duration::from_secs(20), async {
            let mut buf = [0u8; 4096];
            loop {
                let n = stream.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                out.extend_from_slice(&buf[..n]);
            }
        })
        .await
        .expect("the answer arrives");
        let text = String::from_utf8_lossy(&out).to_string();
        let status = text
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        (status, text)
    }

    async fn echoes(link: &RunnerLink, kind: StreamKind) -> bool {
        let Ok(mut stream) = link.open(kind).await else {
            return false;
        };
        if stream.write_all(b"ping-link").await.is_err() || stream.flush().await.is_err() {
            return false;
        }
        let mut back = [0u8; 9];
        matches!(
            tokio::time::timeout(Duration::from_secs(10), stream.read_exact(&mut back)).await,
            Ok(Ok(_))
        ) && &back == b"ping-link"
    }

    /// Whether a paired poll with a valid proof passes the real guard over `link`.
    async fn polls(live: &Live, link: &RunnerLink, token: &str, key: &MachineKey) -> bool {
        let (status, _) = http_over(link, StreamKind::Control, &poll(live, token, key, true)).await;
        status == 200 || status == 204
    }

    /// A paired poll as the machine sends it, with the proof over the full path.
    fn poll(live: &Live, token: &str, key: &MachineKey, proof: bool) -> String {
        let path = "/api/internal/sandbox/commands?runner=build-1";
        let now = wrapt_core::time::Clock::now(&*live.t.clock)
            .as_jiff()
            .as_second();
        let mut head = format!(
            "GET {path} HTTP/1.1\r\nhost: {}\r\nauthorization: Bearer {token}\r\nconnection: close\r\n",
            live.sandbox
        );
        if proof {
            let signed = wrapt_runner_pairing::sign_proof(key, "GET", path, now);
            head.push_str(&format!("wrapt-runner-proof: {signed}\r\n"));
        }
        head.push_str("\r\n");
        head
    }

    #[tokio::test]
    async fn wrapt_dials_a_machine_end_and_routes_control_core_and_console() {
        let gateway = echo().await;
        let live = live(true, Some(gateway)).await;
        let key = MachineKey::generate().unwrap();
        let (id, token) = live.pairing(&key).await;
        let wrapt = live.wrapt_peer().await;
        let end = MachineEnd::start("127.0.0.1:0", &link_key_of(&key), wrapt, id, &[1]).await;
        live.point_at(id, end.addr).await;

        let link = end.next_link().await;
        live.await_state(id, "connected").await;

        // /control: a paired poll with a valid proof passes the real guard; without it, 401.
        let (status, text) =
            http_over(&link, StreamKind::Control, &poll(&live, &token, &key, true)).await;
        assert!(status == 200 || status == 204, "{status} {text}");
        let (status, _) = http_over(
            &link,
            StreamKind::Control,
            &poll(&live, &token, &key, false),
        )
        .await;
        assert_eq!(status, 401);

        // /thread-core: an MCP request reaches the sandbox listener's /mcp route; the route
        // answers 401 without a token.
        let mcp = format!(
            "POST /mcp HTTP/1.1\r\nhost: {}\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{{}}",
            live.sandbox
        );
        let (status, text) = http_over(&link, StreamKind::ThreadCore, &mcp).await;
        assert_eq!(status, 401, "{text}");

        // /console: bytes reach the echo standing in for the gateway.
        assert!(echoes(&link, StreamKind::Console).await);
        end.stop().await;
        live.stop().await;
    }

    /// A raw request as a machine sends it over a stream: bearer token, the proof over the full
    /// path, and a JSON body for a `POST`.
    fn raw(
        live: &Live,
        method: &str,
        path: &str,
        token: &str,
        key: &MachineKey,
        body: Option<&str>,
    ) -> String {
        let now = wrapt_core::time::Clock::now(&*live.t.clock)
            .as_jiff()
            .as_second();
        let proof = wrapt_runner_pairing::sign_proof(key, method, path, now);
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nhost: {}\r\nauthorization: Bearer {token}\r\nwrapt-runner-proof: {proof}\r\nconnection: close\r\n",
            live.sandbox
        );
        match body {
            Some(body) => {
                head.push_str(&format!(
                    "idempotency-key: {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                    Uuid::now_v7(),
                    body.len()
                ));
            }
            None => head.push_str("\r\n"),
        }
        head
    }

    /// T5: the egress routes are refused for a paired runner over its link, exactly as directly.
    #[tokio::test]
    async fn a_paired_runner_over_its_link_is_refused_on_the_egress_routes() {
        let live = live(true, None).await;
        let key = MachineKey::generate().unwrap();
        let (id, token) = live.pairing(&key).await;
        // A live grant: before the fix the session route minted its agent token for this account.
        let _ = support::mcp::agent(&live.t, support::TOM, "sb-fictional-live").await;
        let wrapt = live.wrapt_peer().await;
        let end = MachineEnd::start("127.0.0.1:0", &link_key_of(&key), wrapt, id, &[1]).await;
        live.point_at(id, end.addr).await;
        let link = end.next_link().await;
        live.await_state(id, "connected").await;

        // The paired poll passes over the stream.
        assert!(polls(&live, &link, &token, &key).await);
        let batch = serde_json::to_string(&super::other_sandbox_batch()).unwrap();
        for (method, path, body) in [
            ("GET", "/api/internal/sandbox/egress", None),
            (
                "GET",
                "/api/internal/sandbox/sb-fictional-live/session",
                None,
            ),
            (
                "GET",
                "/api/internal/sandbox/sb-fictional-never/session",
                None,
            ),
            (
                "POST",
                "/api/internal/sandbox/egress/records",
                Some(batch.as_str()),
            ),
        ] {
            let request = raw(&live, method, path, &token, &key, body);
            let (status, text) = http_over(&link, StreamKind::Control, &request).await;
            // The path is not on the link's allow-list (RS2): the standard 404 before routing.
            assert_eq!(status, 404, "{method} {path}: {text}");
            assert!(!text.contains("hrn_agt_"), "{text}");
        }
        end.stop().await;
        live.stop().await;
    }

    /// D1: over its link, a paired runner reads another
    /// runner's sandbox and an unknown one and gets the same `404` problem.
    #[tokio::test]
    async fn a_paired_runner_over_its_link_sees_another_runners_sandbox_as_unknown() {
        let live = live(true, None).await;
        let key = MachineKey::generate().unwrap();
        let (id, token) = live.pairing(&key).await;
        // A sandbox on another runner's profile (the thread is not needed for this check).
        let mut tx = live.t.test.admin().begin().await.unwrap();
        sqlx::query("SET LOCAL session_replication_role = replica")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO threads.sandbox (id, thread_id, desired_state, runner)
             VALUES ('th-4101', gen_random_uuid(), 'running', 'other-runner')",
        )
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let wrapt = live.wrapt_peer().await;
        let end = MachineEnd::start("127.0.0.1:0", &link_key_of(&key), wrapt, id, &[1]).await;
        live.point_at(id, end.addr).await;
        let link = end.next_link().await;
        live.await_state(id, "connected").await;

        let mut answers = Vec::new();
        for sandbox in ["th-4101", "th-999999"] {
            let path = format!("/api/internal/sandbox/{sandbox}");
            let request = raw(&live, "GET", &path, &token, &key, None);
            let (status, text) = http_over(&link, StreamKind::Control, &request).await;
            assert_eq!(status, 404, "{sandbox}: {text}");
            let body = text.split("\r\n\r\n").nth(1).unwrap_or_default();
            let mut problem: serde_json::Value =
                serde_json::from_str(body.trim()).unwrap_or_else(|e| panic!("{e}: {text}"));
            assert_eq!(problem["code"], "not_found", "{problem}");
            assert!(problem.get("profile").is_none(), "{problem}");
            // `instance` and `request_id` name the request, not the answer.
            let object = problem.as_object_mut().unwrap();
            object.remove("instance");
            object.remove("request_id");
            answers.push(problem);
        }
        assert_eq!(answers[0], answers[1]);
        end.stop().await;
        live.stop().await;
    }

    // --- RS2: the path allow-list of the link ----------------------------------------------------

    /// One reply as a test reads it.
    struct Reply {
        status: u16,
        body: String,
    }

    /// The reply in `text` (a raw HTTP/1.1 answer), with a chunked body decoded.
    fn reply_of(text: &str) -> Reply {
        let status = text
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or((text, ""));
        let body = if head
            .to_ascii_lowercase()
            .contains("transfer-encoding: chunked")
        {
            let mut out = String::new();
            let mut rest = body;
            while let Some((size, tail)) = rest.split_once("\r\n") {
                let n = usize::from_str_radix(size.trim(), 16).unwrap_or(0);
                if n == 0 || tail.len() < n {
                    break;
                }
                out.push_str(&tail[..n]);
                rest = tail[n..].trim_start_matches("\r\n");
            }
            out
        } else {
            body.to_owned()
        };
        Reply { status, body }
    }

    /// The same raw request sent straight to the sandbox listener, as the machine's own process
    /// on the same host would.
    async fn direct(live: &Live, request: &str) -> Reply {
        let mut tcp = tokio::net::TcpStream::connect(live.sandbox).await.unwrap();
        tcp.write_all(request.as_bytes()).await.unwrap();
        let mut out = Vec::new();
        tokio::time::timeout(Duration::from_secs(30), tcp.read_to_end(&mut out))
            .await
            .expect("the listener answers")
            .unwrap();
        reply_of(&String::from_utf8_lossy(&out))
    }

    async fn over(link: &RunnerLink, kind: StreamKind, request: &str) -> Reply {
        reply_of(&http_over(link, kind, request).await.1)
    }

    /// A problem's stable fields; `instance` and `request_id`, when present, only have
    /// to be well formed.
    /// A body that is not a problem is `Null`.
    fn stable(reply: &Reply) -> serde_json::Value {
        let Ok(serde_json::Value::Object(problem)) = serde_json::from_str(reply.body.trim()) else {
            return serde_json::Value::Null;
        };
        if problem.get("type").is_none() || problem.get("status").is_none() {
            return serde_json::Value::Null;
        }
        for name in ["instance", "request_id"] {
            if let Some(v) = problem.get(name) {
                assert!(v.as_str().is_some_and(|s| !s.is_empty()), "{problem:?}");
            }
        }
        let mut keep = serde_json::Map::new();
        for key in ["status", "type", "title", "code", "detail"] {
            if let Some(v) = problem.get(key) {
                keep.insert(key.to_owned(), v.clone());
            }
        }
        serde_json::Value::Object(keep)
    }

    /// A request without the machine's proof.
    fn bare(
        live: &Live,
        method: &str,
        path: &str,
        token: &str,
        extra: &[(&str, &str)],
        body: Option<&str>,
    ) -> String {
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nhost: {}\r\nauthorization: Bearer {token}\r\nconnection: close\r\n",
            live.sandbox
        );
        for (name, value) in extra {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        match body {
            Some(body) => head.push_str(&format!(
                "idempotency-key: {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                Uuid::now_v7(),
                body.len()
            )),
            None => head.push_str("\r\n"),
        }
        head
    }

    /// A paired runner's live link to the real app.
    struct Paired {
        id: Uuid,
        key: MachineKey,
        token: String,
        end: MachineEnd,
        link: RunnerLink,
    }

    async fn paired(live: &Live) -> Paired {
        let key = MachineKey::generate().unwrap();
        let (id, token) = live.pairing(&key).await;
        let wrapt = live.wrapt_peer().await;
        let end = MachineEnd::start("127.0.0.1:0", &link_key_of(&key), wrapt, id, &[1]).await;
        live.point_at(id, end.addr).await;
        let link = end.next_link().await;
        live.await_state(id, "connected").await;
        Paired {
            id,
            key,
            token,
            end,
            link,
        }
    }

    /// What an unknown path answers over a link: the standard problem the allow-list gives.
    async fn off_path(live: &Live, p: &Paired) -> serde_json::Value {
        let request = raw(
            live,
            "GET",
            "/api/internal/no-such-route",
            &p.token,
            &p.key,
            None,
        );
        let reply = over(&p.link, StreamKind::Control, &request).await;
        assert_eq!(reply.status, 404, "{}", reply.body);
        let problem = stable(&reply);
        assert_eq!(problem["code"], "not_found", "{problem}");
        problem
    }

    /// Every `Control` route of the allow-list, as one request each (a fictional sandbox, profile
    /// and file, so nothing real changes).
    fn control_requests() -> Vec<(&'static str, String, Option<&'static str>)> {
        let sandbox = "/api/internal/sandbox/th-999999";
        let file = Uuid::now_v7();
        vec![
            (
                "POST",
                "/api/internal/runner-pairing/v1/status".to_owned(),
                Some("{}"),
            ),
            ("GET", "/api/internal/console/ssh-ca".to_owned(), None),
            (
                "GET",
                "/api/internal/sandbox/commands?runner=build-1".to_owned(),
                None,
            ),
            (
                "GET",
                "/api/internal/sandbox/runners/other-profile".to_owned(),
                None,
            ),
            (
                "GET",
                "/api/internal/sandbox/runners/other-profile/secrets/token".to_owned(),
                None,
            ),
            (
                "POST",
                "/api/internal/sandbox/runners/other-profile:announce".to_owned(),
                Some("{}"),
            ),
            (
                "POST",
                "/api/internal/sandbox/v1/tunnel-identities".to_owned(),
                Some("{}"),
            ),
            ("GET", sandbox.to_owned(), None),
            ("POST", format!("{sandbox}/state"), Some("{}")),
            ("POST", format!("{sandbox}/steps"), Some("{}")),
            ("GET", format!("{sandbox}/binding"), None),
            ("POST", format!("{sandbox}/repo-config"), Some("{}")),
            ("GET", format!("{sandbox}/seat"), None),
            ("GET", format!("{sandbox}/credentials"), None),
            ("GET", format!("{sandbox}/skills/fictional/1.0.0"), None),
            (
                "GET",
                format!("{sandbox}/harness-skills/fictional/1.0.0/review"),
                None,
            ),
            ("GET", format!("{sandbox}/driver-commands"), None),
            (
                "POST",
                format!("{sandbox}/driver-commands/1:ack"),
                Some("{}"),
            ),
            ("POST", format!("{sandbox}/events"), Some("{}")),
            ("POST", format!("{sandbox}/limits"), Some("{}")),
            ("GET", format!("{sandbox}/session-archive"), None),
            ("POST", format!("{sandbox}/session-archive"), Some("{}")),
            (
                "POST",
                format!("/api/internal/sandbox/credentials/{file}:writeBack"),
                Some("{}"),
            ),
        ]
    }

    /// RS2 D4: each route on the `Control` list answers over the link as it does off it, and the
    /// answer is the route's own (never the allow-list's 404).
    /// A status call as a machine sends it over its link: anonymous, with a body that parses but
    /// names no pairing (the limits run before the lookup).
    fn status_call(live: &Live) -> String {
        let body = format!(
            r#"{{"pairing_id":"{}","t":1,"signature":"AAAA"}}"#,
            Uuid::now_v7()
        );
        format!(
            "POST /api/internal/runner-pairing/v1/status HTTP/1.1\r\nhost: {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            live.sandbox,
            body.len()
        )
    }

    /// R5 (D7): status calls over a link are limited per pairing, not on the loopback address
    /// every link shares. `wrapt-http`'s own limits are raised so that only the pairing route's
    /// database limit can answer `429`.
    #[tokio::test]
    async fn status_calls_over_one_link_do_not_spend_another_links_limit() {
        let (live, _) = Box::pin(live_full(true, None, false, true)).await;
        let a = paired(&live).await;
        let b = paired(&live).await;

        let mut limited = false;
        for _ in 0..400 {
            let (status, text) = http_over(&a.link, StreamKind::Control, &status_call(&live)).await;
            if status == 429 {
                let lower = text.to_ascii_lowercase();
                assert!(
                    lower.contains("too many attempts") && !lower.contains("time in retry-after"),
                    "wrapt-http answered the 429, not the pairing route: {text}"
                );
                assert!(lower.contains("\"code\":\"rate_limited\""), "{text}");
                limited = true;
                break;
            }
            assert_eq!(status, 404, "{text}");
        }
        assert!(limited, "the pairing route's per-source limit answered");

        let (status, text) = http_over(&b.link, StreamKind::Control, &status_call(&live)).await;
        assert_eq!(status, 404, "link B has its own status limit: {text}");

        a.end.stop().await;
        b.end.stop().await;
        live.stop().await;
    }

    #[tokio::test]
    async fn the_allowed_control_paths_answer_over_the_link_as_they_do_directly() {
        let live = live(true, None).await;
        let p = paired(&live).await;
        let off = off_path(&live, &p).await;
        let requests = control_requests();
        // The list has 23 entries; `GET /sandbox/commands` is asked once with its query.
        assert_eq!(requests.len(), 23);
        for (method, path, body) in &requests {
            let request = raw(&live, method, path, &p.token, &p.key, *body);
            let over_link = over(&p.link, StreamKind::Control, &request).await;
            let off_link = direct(&live, &raw(&live, method, path, &p.token, &p.key, *body)).await;
            assert_eq!(
                over_link.status, off_link.status,
                "{method} {path}: {}",
                over_link.body
            );
            assert_eq!(stable(&over_link), stable(&off_link), "{method} {path}");
            if over_link.status == 404 {
                // The route's own 404 (for example "no such sandbox"), not the allow-list's.
                assert_ne!(
                    stable(&over_link)["detail"],
                    off["detail"],
                    "{method} {path}: {}",
                    over_link.body
                );
            }
        }
        p.end.stop().await;
        live.stop().await;
    }

    // --- RS3 D1: a paired account's requests stay on its own pairing's link ---------------------

    /// What an unknown sandbox answers a paired runner over its own link.
    async fn unknown_sandbox(live: &Live, p: &Paired) -> serde_json::Value {
        let request = raw(
            live,
            "GET",
            "/api/internal/sandbox/th-999999",
            &p.token,
            &p.key,
            None,
        );
        let reply = over(&p.link, StreamKind::Control, &request).await;
        assert_eq!(reply.status, 404, "{}", reply.body);
        let problem = stable(&reply);
        assert_eq!(problem["code"], "not_found", "{problem}");
        problem
    }

    /// `request` with its idempotency key replaced by `key`.
    fn with_key(request: &str, key: &str) -> String {
        request
            .split("\r\n")
            .map(|line| {
                if line.starts_with("idempotency-key:") {
                    format!("idempotency-key: {key}")
                } else {
                    line.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("\r\n")
    }

    /// T1: A's token and key over **B's** link: every route of the `Control` list (the status call
    /// has its own test) answers the unknown sandbox's `404`, `ssh-ca` included; over A's own link
    /// the routes answer as they do directly.
    #[tokio::test]
    async fn a_paired_accounts_requests_over_another_pairings_link_are_unknown() {
        let live = live(true, None).await;
        let a = paired(&live).await;
        let b = paired(&live).await;
        let unknown = unknown_sandbox(&live, &b).await;
        let mut checked = 0;
        for (method, path, body) in control_requests() {
            if path.ends_with("/runner-pairing/v1/status") {
                continue;
            }
            let request = raw(&live, method, &path, &a.token, &a.key, body);
            let foreign = over(&b.link, StreamKind::Control, &request).await;
            assert_eq!(foreign.status, 404, "{method} {path}: {}", foreign.body);
            assert_eq!(stable(&foreign), unknown, "{method} {path}");
            let own = over(&a.link, StreamKind::Control, &request).await;
            let direct = direct(&live, &raw(&live, method, &path, &a.token, &a.key, body)).await;
            assert_eq!(own.status, direct.status, "{method} {path}: {}", own.body);
            assert_eq!(stable(&own), stable(&direct), "{method} {path}");
            checked += 1;
        }
        assert_eq!(checked, 22);

        a.end.stop().await;
        b.end.stop().await;
        live.stop().await;
    }

    /// S2: over another link a pairing's state and its proof's validity are not learned.
    #[tokio::test]
    async fn another_pairings_link_hides_a_pairings_state_and_proof() {
        let live = live(true, None).await;
        let a = paired(&live).await;
        let b = paired(&live).await;
        let unknown = unknown_sandbox(&live, &b).await;
        let path = "/api/internal/sandbox/th-999999";
        let wrong = MachineKey::generate().unwrap();
        let foreign = |p: &Paired, key: &MachineKey| raw(&live, "GET", path, &p.token, key, None);

        // Another key's proof: refused over its own link, unknown over B's.
        let own = over(&a.link, StreamKind::Control, &foreign(&a, &wrong)).await;
        assert_eq!(own.status, 403, "{}", own.body);
        assert_eq!(stable(&own)["code"], "runner_key_changed", "{}", own.body);
        let other = over(&b.link, StreamKind::Control, &foreign(&a, &wrong)).await;
        assert_eq!(stable(&other), unknown);
        let none = bare(&live, "GET", path, &a.token, &[], None);
        let other = over(&b.link, StreamKind::Control, &none).await;
        assert_eq!(stable(&other), unknown, "no proof");

        for state in ["pending", "replaced"] {
            sqlx::query("UPDATE threads.runner_pairing SET state = $2 WHERE id = $1")
                .bind(a.id)
                .bind(state)
                .execute(live.t.test.admin())
                .await
                .unwrap();
            let other = over(&b.link, StreamKind::Control, &foreign(&a, &a.key)).await;
            assert_eq!(other.status, 404, "{state}: {}", other.body);
            assert_eq!(stable(&other), unknown, "{state}");
        }
        a.end.stop().await;
        b.end.stop().await;
        live.stop().await;
    }

    /// S4: a status call signed by A's key for A's pairing, over B's link, answers what an
    /// unknown pairing id answers and issues no token.
    #[tokio::test]
    async fn a_status_call_for_another_pairing_over_a_link_is_an_unknown_pairing() {
        let live = live(true, None).await;
        let a = paired(&live).await;
        let b = paired(&live).await;
        let now = wrapt_core::time::Clock::now(&*live.t.clock)
            .as_jiff()
            .as_second();
        let signed = |p: &Paired| {
            let body = serde_json::to_string(&wrapt_runner_pairing::sign_status(
                &p.key,
                &p.id.to_string(),
                now,
            ))
            .unwrap();
            format!(
                "POST /api/internal/runner-pairing/v1/status HTTP/1.1\r\nhost: {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                live.sandbox,
                body.len()
            )
        };
        let account: Uuid =
            sqlx::query_scalar("SELECT account_id FROM threads.runner_pairing WHERE id = $1")
                .bind(a.id)
                .fetch_one(live.t.test.admin())
                .await
                .unwrap();
        let tokens = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM identity.service_account_token
                 WHERE account_id = $1 AND revoked_at IS NULL",
            )
            .bind(account)
            .fetch_one(live.t.test.admin())
            .await
            .unwrap()
        };
        let before = tokens().await;

        let unknown = over(&b.link, StreamKind::Control, &status_call(&live)).await;
        assert_eq!(unknown.status, 404, "{}", unknown.body);
        let foreign = over(&b.link, StreamKind::Control, &signed(&a)).await;
        assert_eq!(foreign.status, 404, "{}", foreign.body);
        assert_eq!(stable(&foreign), stable(&unknown));
        assert!(!foreign.body.contains("token"), "{}", foreign.body);
        assert_eq!(tokens().await, before, "no token was issued");
        assert!(
            polls(&live, &a.link, &a.token, &a.key).await,
            "A's token works"
        );

        // The same call over A's own link is a valid one (the test is not vacuous).
        let own = over(&a.link, StreamKind::Control, &signed(&a)).await;
        assert_eq!(own.status, 200, "{}", own.body);
        a.end.stop().await;
        b.end.stop().await;
        live.stop().await;
    }

    /// `ThreadCore` is untouched: a paired account's answer there over another link is its
    /// answer over its own.
    #[tokio::test]
    async fn thread_core_answers_a_paired_account_alike_over_any_link() {
        let live = live(true, None).await;
        let a = paired(&live).await;
        let b = paired(&live).await;
        let agent = support::mcp::agent(&live.t, support::TOM, "th-4301").await;
        let mcp = tools_list(&live, &a.token, &agent.sandbox);
        let file = bare(
            &live,
            "GET",
            &format!("/api/internal/sandbox/th-4301/files/{}", Uuid::now_v7()),
            &a.token,
            &[("x-wrapt-sandbox", &agent.sandbox)],
            None,
        );
        for request in [&mcp, &file] {
            let own = over(&a.link, StreamKind::ThreadCore, request).await;
            let foreign = over(&b.link, StreamKind::ThreadCore, request).await;
            assert_eq!(own.status, 403, "{}", own.body);
            assert_eq!(foreign.status, own.status, "{}", foreign.body);
            assert_eq!(stable(&foreign), stable(&own));
        }
        a.end.stop().await;
        b.end.stop().await;
        live.stop().await;
    }

    /// Plan review M1: the link check runs before the idempotency claim. A `POST` A completed with
    /// key K is not replayed over B's link; a request refused over B's link leaves its key unused.
    #[tokio::test]
    async fn a_completed_post_is_not_replayed_over_another_pairings_link() {
        let live = live(true, None).await;
        let a = paired(&live).await;
        let b = paired(&live).await;
        let unknown = unknown_sandbox(&live, &b).await;
        let path = "/api/internal/sandbox/runners/build-1:announce";
        let body = r#"{"kind":"docker","capabilities":{"docker_in_thread":"unprivileged"},"backend_identity":"docker:fictional"}"#;
        let request =
            |key: &str| with_key(&raw(&live, "POST", path, &a.token, &a.key, Some(body)), key);
        // A stored outcome answers a repeated key with the replay or `409 completed_status`.
        let replayed = |text: &str| {
            text.to_ascii_lowercase().contains("idempotent-replayed")
                || text.contains("completed_status")
        };

        let k = Uuid::now_v7().to_string();
        let (first, text) = http_over(&a.link, StreamKind::Control, &request(&k)).await;
        assert!(first < 500 && !replayed(&text), "{first} {text}");
        // Over A's own link the key answers from the store (the layer stored it).
        let (_, text) = http_over(&a.link, StreamKind::Control, &request(&k)).await;
        assert!(replayed(&text), "{text}");
        // Over B's link: the unknown answer, nothing from the store.
        let foreign = over(&b.link, StreamKind::Control, &request(&k)).await;
        assert_eq!(foreign.status, 404, "{}", foreign.body);
        assert_eq!(stable(&foreign), unknown);
        let (_, text) = http_over(&b.link, StreamKind::Control, &request(&k)).await;
        assert!(
            !replayed(&text) && !text.contains("completed_status"),
            "{text}"
        );

        // A fresh key refused over B's link is not used up for A's own link.
        let k2 = Uuid::now_v7().to_string();
        let foreign = over(&b.link, StreamKind::Control, &request(&k2)).await;
        assert_eq!(foreign.status, 404, "{}", foreign.body);
        let (status, text) = http_over(&a.link, StreamKind::Control, &request(&k2)).await;
        assert!(!replayed(&text) && status != 409, "{status} {text}");
        assert_eq!(status, first, "handled as the first request was: {text}");
        a.end.stop().await;
        b.end.stop().await;
        live.stop().await;
    }

    /// Of RS3, Major 1: a failed pairing lookup does not let the idempotency layer
    /// carry on. With A's `POST` completed and the pairing table unreadable, the same token, body
    /// and key over B's link is refused with a `503`, not replayed.
    #[tokio::test]
    async fn a_failed_pairing_lookup_refuses_instead_of_replaying_over_another_link() {
        let live = live(true, None).await;
        let a = paired(&live).await;
        let b = paired(&live).await;
        let path = "/api/internal/sandbox/runners/build-1:announce";
        let body = r#"{"kind":"docker","capabilities":{"docker_in_thread":"unprivileged"},"backend_identity":"docker:fictional"}"#;
        let k = Uuid::now_v7().to_string();
        let request = with_key(&raw(&live, "POST", path, &a.token, &a.key, Some(body)), &k);
        let (first, text) = http_over(&a.link, StreamKind::Control, &request).await;
        assert!(first < 500, "{first} {text}");

        sqlx::query("ALTER TABLE threads.runner_pairing RENAME TO runner_pairing_unreadable")
            .execute(live.t.test.admin())
            .await
            .unwrap();
        let (status, text) = http_over(&b.link, StreamKind::Control, &request).await;
        let lower = text.to_ascii_lowercase();
        assert!(
            !lower.contains("idempotent-replayed") && !text.contains("completed_status"),
            "replayed over another link: {text}"
        );
        assert_eq!(status, 503, "{text}");
        sqlx::query("ALTER TABLE threads.runner_pairing_unreadable RENAME TO runner_pairing")
            .execute(live.t.test.admin())
            .await
            .unwrap();
        a.end.stop().await;
        b.end.stop().await;
        live.stop().await;
    }

    /// `request` with its `Wrapt-Runner-Proof` replaced by one signed `skew` seconds from now.
    fn with_proof_skewed(live: &Live, request: &str, p: &Paired, skew: i64) -> String {
        let mut lines = request.split("\r\n");
        let target = lines.next().unwrap().to_owned();
        let (method, path) = {
            let mut words = target.split(' ');
            (
                words.next().unwrap().to_owned(),
                words.next().unwrap().to_owned(),
            )
        };
        let now = wrapt_core::time::Clock::now(&*live.t.clock)
            .as_jiff()
            .as_second();
        let proof = wrapt_runner_pairing::sign_proof(&p.key, &method, &path, now + skew);
        std::iter::once(target)
            .chain(lines.map(|line| {
                if line.starts_with("wrapt-runner-proof:") {
                    format!("wrapt-runner-proof: {proof}")
                } else {
                    line.to_owned()
                }
            }))
            .collect::<Vec<_>>()
            .join("\r\n")
    }

    /// RS3 D3, plan review M1 (T3e): a request refused for the machine's clock leaves its
    /// `Idempotency-Key` unused, so the same request with the right time runs; it is not answered
    /// from the stored `401`.
    #[tokio::test]
    async fn a_request_refused_for_the_clock_runs_with_the_same_key_when_the_clock_is_right() {
        let live = live(true, None).await;
        let a = paired(&live).await;
        let path = "/api/internal/sandbox/runners/build-1:announce";
        let body = r#"{"kind":"docker","capabilities":{"docker_in_thread":"unprivileged"},"backend_identity":"docker:fictional"}"#;
        let key = Uuid::now_v7().to_string();
        let signed = with_key(
            &raw(&live, "POST", path, &a.token, &a.key, Some(body)),
            &key,
        );

        // A proof signed correctly, but 400 s ahead.
        let ahead = with_proof_skewed(&live, &signed, &a, 400);
        let refused = direct(&live, &ahead).await;
        assert_eq!(refused.status, 401, "{}", refused.body);
        let problem = stable(&refused);
        assert_eq!(problem["code"], "runner_proof_invalid", "{problem}");
        assert!(
            problem["detail"]
                .as_str()
                .is_some_and(|d| d.contains("ahead")),
            "{problem}"
        );

        // The same token, body and key with the right time: handled, not the stored 401.
        let handled = direct(&live, &signed).await;
        assert!(
            (200..300).contains(&handled.status),
            "{} {}",
            handled.status,
            handled.body
        );
        a.end.stop().await;
        live.stop().await;
    }

    /// The `tools/list` request of an agent, as threadd's forwarder sends it.
    fn tools_list(live: &Live, token: &str, sandbox: &str) -> String {
        let body = support::mcp::envelope_body(1, "tools/list", serde_json::json!({}));
        let mut extra: Vec<(String, String)> = support::mcp::envelope_headers("tools/list", None);
        extra.push(("x-workplace-sandbox".to_owned(), sandbox.to_owned()));
        let extra: Vec<(&str, &str)> = extra
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let mut request = bare(live, "POST", "/mcp", token, &extra, Some(&body));
        // The MCP route takes no idempotency key.
        request = request
            .lines()
            .filter(|l| {
                !l.starts_with("idempotency-key:")
                    && !l.starts_with("content-type: application/json\r")
            })
            .collect::<Vec<_>>()
            .join("\r\n");
        request
    }

    /// RS2 D4: a thread's calls over `ThreadCore` are served as they are directly: MCP, the `405`
    /// of the other methods, and an attachment route's own answers.
    #[tokio::test]
    async fn thread_core_serves_mcp_and_the_attachment_route_as_the_listener_does() {
        let live = live(true, None).await;
        let p = paired(&live).await;
        let off = off_path(&live, &p).await;
        let agent = support::mcp::agent(&live.t, support::TOM, "th-4201").await;

        let request = tools_list(&live, &agent.token, &agent.sandbox);
        let over_link = over(&p.link, StreamKind::ThreadCore, &request).await;
        let off_link = direct(&live, &request).await;
        assert_eq!(off_link.status, 200, "{}", off_link.body);
        assert_eq!(over_link.status, 200, "{}", over_link.body);
        let names = |r: &Reply| {
            support::mcp::tool_names(&serde_json::from_str::<serde_json::Value>(&r.body).unwrap())
        };
        assert_eq!(names(&over_link), names(&off_link));

        // A guest calls the address its machine gives it, which is none of the listener's own. The
        // listener goes on refusing it (the DNS rebinding check).
        for address in [
            "10.209.255.1:8081",
            "wrapt-tunnel.threads.svc.cluster.local:8081",
        ] {
            let named = request.replace(&live.sandbox.to_string(), address);
            assert_ne!(named, request);
            let over_link = over(&p.link, StreamKind::ThreadCore, &named).await;
            assert_eq!(over_link.status, 200, "{address}: {}", over_link.body);
            assert_eq!(names(&over_link), names(&off_link), "{address}");
            let off_link = direct(&live, &named).await;
            assert_eq!(off_link.status, 403, "{address}: {}", off_link.body);
        }

        // `GET /mcp` keeps the 405 a Streamable-HTTP client sees off the link.
        let get = bare(&live, "GET", "/mcp", &agent.token, &[], None);
        let over_link = over(&p.link, StreamKind::ThreadCore, &get).await;
        let off_link = direct(&live, &get).await;
        assert_eq!(off_link.status, 405, "{}", off_link.body);
        assert_eq!(over_link.status, 405, "{}", over_link.body);

        // The attachment route answers with its own problem: the file does not exist. (A real
        // download needs a seat, a thread and an upload; `attachments_e2e` streams the bytes
        // on the listener, and this route's own answer here shows the stream reaches it.)
        let path = format!("/api/internal/sandbox/th-4201/files/{}", Uuid::now_v7());
        let file = bare(
            &live,
            "GET",
            &path,
            &agent.token,
            &[("x-wrapt-sandbox", &agent.sandbox)],
            None,
        );
        let over_link = over(&p.link, StreamKind::ThreadCore, &file).await;
        let off_link = direct(&live, &file).await;
        assert_eq!(over_link.status, off_link.status, "{}", over_link.body);
        assert_eq!(stable(&over_link), stable(&off_link));
        if over_link.status == 404 {
            assert_ne!(
                stable(&over_link)["detail"],
                off["detail"],
                "{}",
                over_link.body
            );
        }

        // Nothing of the controller's is served to a thread.
        let (status, _) = http_over(
            &p.link,
            StreamKind::ThreadCore,
            &poll(&live, &p.token, &p.key, true),
        )
        .await;
        assert_eq!(status, 404);
        p.end.stop().await;
        live.stop().await;
    }

    /// RS2 D4: the other routes of the listener are `404` over the link and still work directly
    /// for their own callers.
    #[tokio::test]
    async fn routes_that_are_not_on_the_list_are_not_found_over_the_link() {
        let (live, tier) = Box::pin(live_with(true, None, true)).await;
        let p = paired(&live).await;
        let unknown = off_path(&live, &p).await;

        // The egress directory, for the egress tier's own listed account.
        let egress = bare(
            &live,
            "GET",
            "/api/internal/sandbox/egress",
            &tier,
            &[],
            None,
        );
        let directly = direct(&live, &egress).await;
        assert_eq!(directly.status, 200, "{}", directly.body);
        let over_link = over(&p.link, StreamKind::Control, &egress).await;
        assert_eq!(over_link.status, 404, "{}", over_link.body);
        assert_eq!(stable(&over_link), unknown);

        // The tickets routes, for the gateway's listed account.
        let jwks = bare(&live, "GET", "/api/internal/tickets/jwks", &tier, &[], None);
        let directly = direct(&live, &jwks).await;
        assert_eq!(directly.status, 200, "{}", directly.body);
        let over_link = over(&p.link, StreamKind::Control, &jwks).await;
        assert_eq!(over_link.status, 404, "{}", over_link.body);
        assert_eq!(stable(&over_link), unknown);

        // A nested link is never switched (`close` ends the answer's stream).
        let nested = bare(
            &live,
            "GET",
            "/api/internal/runner-link/v1",
            &p.token,
            &[("upgrade", "wrapt-link")],
            None,
        )
        .replace("connection: close", "connection: upgrade, close");
        let (status, text) = http_over(&p.link, StreamKind::Control, &nested).await;
        assert_eq!(status, 404, "{text}");
        assert!(!text.contains("101 "), "{text}");

        // The claim is for a machine with no link yet.
        let claim = bare(
            &live,
            "POST",
            "/api/internal/runner-pairing/v1/claim",
            &p.token,
            &[],
            Some("{}"),
        );
        let over_link = over(&p.link, StreamKind::Control, &claim).await;
        assert_eq!(over_link.status, 404, "{}", over_link.body);
        assert_eq!(stable(&over_link), unknown);
        // `HEAD` of an allowed path and a trailing slash are not on the list either.
        for request in [
            poll(&live, &p.token, &p.key, true).replacen("GET", "HEAD", 1),
            poll(&live, &p.token, &p.key, true).replacen("/commands?", "/commands/?", 1),
        ] {
            let (status, text) = http_over(&p.link, StreamKind::Control, &request).await;
            assert_eq!(status, 404, "{text}");
        }

        // The paired poll is `Control`'s: 404 on `ThreadCore`, answered on `Control`.
        let poll = poll(&live, &p.token, &p.key, true);
        let (status, _) = http_over(&p.link, StreamKind::ThreadCore, &poll).await;
        assert_eq!(status, 404);
        let (status, _) = http_over(&p.link, StreamKind::Control, &poll).await;
        assert!(status == 200 || status == 204, "{status}");
        p.end.stop().await;
        live.stop().await;
    }

    /// A long poll over the link is held open by the route, not cut short by the stream.
    #[tokio::test]
    async fn a_long_poll_over_the_link_waits_for_the_route() {
        let live = live(true, None).await;
        let p = paired(&live).await;
        let path = "/api/internal/sandbox/commands?runner=build-1&wait=2s";
        let request = raw(&live, "GET", path, &p.token, &p.key, None);
        let started = std::time::Instant::now();
        let reply = over(&p.link, StreamKind::Control, &request).await;
        let waited = started.elapsed();
        assert_eq!(reply.status, 204, "{}", reply.body);
        // Nothing to deliver: the route held the request for its wait (a behaviour check, not a
        // timing gate: there is no upper bound).
        assert!(waited >= Duration::from_secs(1), "{waited:?}");
        p.end.stop().await;
        live.stop().await;
    }

    /// RS2 D3: a stream is HTTP/1.1 only; an HTTP/2 prior-knowledge preface gets no HTTP/2
    /// answer and the stream closes.
    #[tokio::test]
    async fn an_http2_preface_on_a_link_stream_gets_no_http2_answer() {
        let live = live(true, None).await;
        let p = paired(&live).await;
        for kind in [StreamKind::Control, StreamKind::ThreadCore] {
            let mut stream = p.link.open(kind).await.expect("the stream opens");
            let mut bytes = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
            // An empty SETTINGS frame: length 0, type 4, flags 0, stream 0.
            bytes.extend_from_slice(&[0, 0, 0, 4, 0, 0, 0, 0, 0]);
            stream.write_all(&bytes).await.unwrap();
            stream.flush().await.unwrap();
            let mut out = Vec::new();
            tokio::time::timeout(Duration::from_secs(20), async {
                let mut buf = [0u8; 1024];
                loop {
                    match stream.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => out.extend_from_slice(&buf[..n]),
                    }
                }
            })
            .await
            .expect("the stream reaches its end");
            assert!(
                out.is_empty() || out.starts_with(b"HTTP/1.1 "),
                "{:?}",
                String::from_utf8_lossy(&out)
            );
        }
        p.end.stop().await;
        live.stop().await;
    }

    /// RS2 D3: a link the runner opened through the upgrade route has the same allow-list.
    #[tokio::test]
    async fn an_accepted_link_serves_the_same_allow_list() {
        use wrapt_runner_link::{
            HANDSHAKE_TIMEOUT, Preface, client_config, runner_start, tls_connect, upgrade_dial,
        };
        let live = live(true, None).await;
        let key = MachineKey::generate().unwrap();
        let (id, token) = live.pairing_directed(&key, "runner_dials").await;
        let wrapt = live.wrapt_peer().await;
        let upgraded = upgrade_dial(&format!("http://{}", live.sandbox))
            .await
            .expect("the upgrade route answers 101");
        let tls = tls_connect(
            upgraded,
            client_config(&link_key_of(&key), wrapt).unwrap(),
            HANDSHAKE_TIMEOUT,
        )
        .await
        .expect("the TLS handshake");
        let (link, _, _) = runner_start(
            tls,
            &Preface {
                versions: vec![1],
                agent: "wrapt-sandbox-test".to_owned(),
                pairing: id.to_string(),
            },
        )
        .await
        .expect("the preface is accepted");

        let (status, text) =
            http_over(&link, StreamKind::Control, &poll(&live, &token, &key, true)).await;
        assert!(status == 200 || status == 204, "{status} {text}");
        let request = raw(
            &live,
            "GET",
            "/api/internal/sandbox/egress",
            &token,
            &key,
            None,
        );
        let reply = over(&link, StreamKind::Control, &request).await;
        assert_eq!(reply.status, 404, "{}", reply.body);
        assert_eq!(stable(&reply)["code"], "not_found");
        live.stop().await;
    }

    #[tokio::test]
    async fn a_machine_end_with_another_key_is_key_refused() {
        let live = live(true, None).await;
        let key = MachineKey::generate().unwrap();
        let (id, _) = live.pairing(&key).await;
        let wrapt = live.wrapt_peer().await;
        let wrong =
            MachineEnd::start("127.0.0.1:0", &LinkKey::from_seed([9; 32]), wrapt, id, &[1]).await;
        live.point_at(id, wrong.addr).await;
        live.await_state(id, "key_refused").await;
        wrong.stop().await;
        live.stop().await;
    }

    #[tokio::test]
    async fn a_machine_end_below_wrapts_versions_is_told_to_update_the_runner() {
        let live = live(true, None).await;
        let key = MachineKey::generate().unwrap();
        let (id, _) = live.pairing(&key).await;
        let wrapt = live.wrapt_peer().await;
        let end = MachineEnd::start("127.0.0.1:0", &link_key_of(&key), wrapt, id, &[0]).await;
        live.point_at(id, end.addr).await;
        let refused = end.next().await.map(|_| ()).unwrap_err();
        assert!(
            matches!(
                refused,
                LinkError::Refused(Refusal::VersionUnsupported {
                    update: UpdateSide::Runner,
                    ..
                })
            ),
            "{refused:?}"
        );
        let detail = live.await_state(id, "version_refused").await;
        assert_eq!(detail.as_deref(), Some("runner"));
        end.stop().await;
        live.stop().await;
    }

    #[tokio::test]
    async fn the_hub_reconnects_when_the_machine_end_starts_again_on_its_address() {
        let live = live(true, None).await;
        let key = MachineKey::generate().unwrap();
        let (id, token) = live.pairing(&key).await;
        let wrapt = live.wrapt_peer().await;
        let end =
            MachineEnd::start("127.0.0.1:0", &link_key_of(&key), wrapt.clone(), id, &[1]).await;
        let address = end.addr;
        live.point_at(id, address).await;
        let link = end.next_link().await;
        assert!(polls(&live, &link, &token, &key).await);
        live.await_state(id, "connected").await;

        // Drop the machine end and start it again on the same address.
        end.stop().await;
        drop(link);
        let again =
            MachineEnd::start(&address.to_string(), &link_key_of(&key), wrapt, id, &[1]).await;
        let link = again.next_link().await;
        assert!(polls(&live, &link, &token, &key).await);
        assert!(again.accepts.load(Ordering::SeqCst) >= 1);
        again.stop().await;
        live.stop().await;
    }

    #[tokio::test]
    async fn without_a_seat_key_the_hub_does_not_start_and_the_upgrade_route_answers_503() {
        let live = live(false, None).await;
        assert!(live.hub.is_none(), "no link key, no hub");
        // The route exists on the sandbox listener (it is not a 404) and refuses.
        let sandbox = wrapt_app::http::sandbox_app(&live.t.app).unwrap();
        let res = send(
            &sandbox,
            req("GET", "/api/internal/runner-link/v1", None, None),
            None,
        )
        .await;
        assert_eq!(res.status(), 503);
        assert_eq!(body_json(res).await["code"], "service_unavailable");
        // Another route of the module is unchanged.
        let res = send(
            &sandbox,
            req("GET", "/api/internal/sandbox/commands", None, None),
            None,
        )
        .await;
        assert_eq!(res.status(), 401);
        let _ = support::body_text;
        live.stop().await;
    }
}

/// LC1: the managed console's service account passes the gateway's ticket and console routes
/// while the local runner is on, and only then; it is not a control plane (the sandbox routes
/// refuse it), and the runner's own account is not a gateway.
#[tokio::test]
async fn the_managed_console_account_is_a_gateway_only_while_the_local_runner_is_on() {
    let t = app("").await;
    enable(&t).await;
    let runner = runner_account(&t, "local-runner").await;
    let console = runner_account(&t, "local-console").await;
    let setting = |enabled: bool| {
        json!({
            "enabled": enabled,
            "profile": "managed-local",
            "service_account_id": runner.id,
            "console_account_id": console.id,
            "acknowledged_by": wrapt_identity::SYSTEM_USER_ID,
            "acknowledged_at": "2026-11-30T10:00:00Z",
        })
    };
    put_setting(&t, "threads.local_runner", setting(true)).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let status = |method: &'static str, path: &'static str, token: String, body| {
        let sandbox = sandbox.clone();
        async move {
            send(&sandbox, req(method, path, Some(&token), body), None)
                .await
                .status()
                .as_u16()
        }
    };
    let checks = || Some(json!({"checks": []}));
    assert_eq!(
        status(
            "GET",
            "/api/internal/tickets/jwks",
            console.token.clone(),
            None
        )
        .await,
        200
    );
    assert_eq!(
        status(
            "POST",
            "/api/internal/console/access",
            console.token.clone(),
            checks()
        )
        .await,
        200
    );
    assert_eq!(
        status(
            "GET",
            "/api/internal/sandbox/commands",
            console.token.clone(),
            None
        )
        .await,
        403,
        "the console's account is not a control plane"
    );
    assert_eq!(
        status(
            "GET",
            "/api/internal/tickets/jwks",
            runner.token.clone(),
            None
        )
        .await,
        403,
        "the runner's account is not a gateway"
    );
    put_setting(&t, "threads.local_runner", setting(false)).await;
    assert_eq!(
        status(
            "GET",
            "/api/internal/tickets/jwks",
            console.token.clone(),
            None
        )
        .await,
        403
    );
    assert_eq!(
        status(
            "POST",
            "/api/internal/console/access",
            console.token.clone(),
            checks()
        )
        .await,
        403
    );
}
