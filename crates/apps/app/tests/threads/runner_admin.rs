//! The runner profile admin API (OS4b G4, ADR-0117 section 5): `/api/v1/admin/runners`. Admin only
//! and never reachable by an agent token; step-up for setting the default and for enabling a
//! shared profile; `If-Match` and `Idempotency-Key`; secrets only as reference names; every change
//! audited and announced. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use support::{MAYA, TOM, TestApp, app_with, authenticate, body_json, http_app, send, sign_in};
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

fn call(
    method: &str,
    path: &str,
    who: &Browser,
    body: Option<&Value>,
    headers: &[(&str, &str)],
) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header(header::COOKIE, &who.cookie);
    if method != "GET" {
        b = b
            .header(header::ORIGIN, support::APP_ORIGIN)
            .header("x-csrf-token", &who.csrf);
    }
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    match body {
        Some(body) => {
            let bytes = serde_json::to_vec(body).unwrap();
            b.header(header::CONTENT_TYPE, "application/json")
                .header(header::CONTENT_LENGTH, bytes.len())
                .body(Body::from(bytes))
                .unwrap()
        }
        None => b.body(Body::empty()).unwrap(),
    }
}

/// Sends and returns status, etag and body.
async fn run(app: &HttpApp, req: Request<Body>) -> (StatusCode, Option<String>, Value) {
    let res = send(app, req, None).await;
    let status = res.status();
    let etag = res
        .headers()
        .get(header::ETAG)
        .map(|v| v.to_str().unwrap().to_owned());
    let text = support::body_text(res).await;
    let body = serde_json::from_str(&text).unwrap_or(Value::String(text));
    (status, etag, body)
}

async fn expect(app: &HttpApp, req: Request<Body>, status: StatusCode, code: &str) -> Value {
    let (got, _, body) = run(app, req).await;
    assert_eq!(got, status, "{body}");
    assert_eq!(body["code"], code, "{body}");
    body
}

const BASE: &str = "/api/v1/admin/runners";
const SET_DEFAULT: &str = "/api/v1/admin/runners:setDefault";
const SET_PROJECT_DEFAULT: &str = "/api/v1/admin/runners:setProjectDefault";

fn docker() -> Value {
    json!({
        "name": "lima",
        "kind": "docker",
        "config": {"zone": "home", "max_running": 4},
        "secret_refs": {"host": "env:LIMA_DOCKER_HOST"},
    })
}

fn k8s() -> Value {
    json!({
        "name": "prod-k8s",
        "kind": "k8s",
        "config": {"image_stable": "registry.example/wrapt-thread:1.0", "namespace": "threads"},
        "secret_refs": {"kubeconfig": "file:prod.kubeconfig"},
    })
}

async fn create(app: &HttpApp, who: &Browser, body: &Value, key: &str) -> (Value, String) {
    let (status, etag, out) = run(
        app,
        call("POST", BASE, who, Some(body), &[("Idempotency-Key", key)]),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{out}");
    (out, etag.expect("ETag"))
}

async fn audit_rows(t: &TestApp, action: &str) -> Vec<Value> {
    sqlx::query_scalar("SELECT details FROM audit.entry WHERE action = $1 ORDER BY occurred_at")
        .bind(action)
        .fetch_all(t.test.admin())
        .await
        .unwrap()
}

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Logs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Logs {
    type Writer = Logs;
    fn make_writer(&'a self) -> Logs {
        self.clone()
    }
}

struct Agent;

impl wrapt_core::auth::Authenticator for Agent {
    fn authenticate<'a>(
        &'a self,
        _: &'a wrapt_core::auth::Credentials,
    ) -> wrapt_core::auth::AuthFuture<'a> {
        Box::pin(async {
            Ok(wrapt_core::auth::Authenticated {
                principal: Arc::new(wrapt_core::principal::Principal::new(
                    MAYA,
                    wrapt_core::principal::Role::Admin,
                    wrapt_core::principal::PrincipalKind::Agent,
                )),
                credential_id: uuid::Uuid::from_u128(999),
                access_fingerprint: "runner-admin-test".into(),
                csrf_token: None,
            })
        })
    }
}

fn every_route() -> Vec<(&'static str, String, Option<Value>)> {
    vec![
        ("GET", BASE.to_owned(), None),
        ("POST", BASE.to_owned(), Some(docker())),
        ("GET", format!("{BASE}/lima"), None),
        (
            "PATCH",
            format!("{BASE}/lima"),
            Some(json!({"config": {"zone": "x"}})),
        ),
        ("POST", format!("{BASE}/lima:disable"), Some(json!({}))),
        (
            "POST",
            format!("{BASE}/lima:enable"),
            Some(json!({"acknowledge": true})),
        ),
        (
            "PATCH",
            format!("{BASE}/lima/secrets/repo_token"),
            Some(json!({"value": "x"})),
        ),
        ("DELETE", format!("{BASE}/lima/secrets/repo_token"), None),
        ("GET", format!("{BASE}/lima/secrets"), None),
        ("POST", SET_DEFAULT.to_owned(), Some(json!({"name": null}))),
        (
            "POST",
            SET_PROJECT_DEFAULT.to_owned(),
            Some(json!({"project": "default", "name": null})),
        ),
    ]
}

#[tokio::test]
async fn members_and_agent_tokens_are_refused_on_every_route() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let tom = browser(&t, &app, TOM).await;
    for (i, (method, path, body)) in every_route().into_iter().enumerate() {
        let body = body.map(|b| (b, ()));
        let key = format!("member-{i}");
        let req = call(
            method,
            &path,
            &tom,
            body.as_ref().map(|(b, ())| b),
            &[("Idempotency-Key", &key)],
        );
        expect(&app, req, StatusCode::FORBIDDEN, "forbidden").await;
    }

    let parts = wrapt_app::http::api_router(&t.app, &wrapt_app::http::Readiness::new())
        .split()
        .unwrap();
    let agent_app = wrapt_http::layers::apply(
        parts.router,
        &parts.routes,
        Arc::new(wrapt_http::HttpContext::new(
            t.app.platform.http.clone(),
            Arc::new(Agent),
            t.clock.clone(),
        )),
    );
    for (i, (method, path, body)) in every_route().into_iter().enumerate() {
        let key = format!("agent-{i}");
        let mut b = Request::builder()
            .method(method)
            .uri(&path)
            .header(header::AUTHORIZATION, "Bearer fictional-agent-token")
            .header("Idempotency-Key", key)
            .header("If-Match", "\"1\"");
        let req = if let Some(body) = body {
            b = b.header(header::CONTENT_TYPE, "application/json");
            b.body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap()
        } else {
            b.body(Body::empty()).unwrap()
        };
        let res = send(&agent_app, req, None).await;
        let status = res.status();
        let value = body_json(res).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {value}");
        assert_eq!(value["code"], "forbidden", "{method} {path}");
    }
    // Nothing was created or changed on the way.
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.runner_profile")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(rows, 0);
}

#[tokio::test]
async fn the_default_and_a_shared_enable_need_a_recent_sign_in() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    let (made, _) = create(&app, &maya, &docker(), "k1").await;
    assert_eq!(made["cross_thread"], "shared");
    t.clock.advance(jiff::SignedDuration::from_secs(16 * 60));
    expect(
        &app,
        call(
            "POST",
            &format!("{BASE}/lima:enable"),
            &maya,
            Some(&json!({"acknowledge": true})),
            &[],
        ),
        StatusCode::FORBIDDEN,
        "step_up_required",
    )
    .await;
    expect(
        &app,
        call(
            "POST",
            SET_DEFAULT,
            &maya,
            Some(&json!({"name": "lima"})),
            &[],
        ),
        StatusCode::FORBIDDEN,
        "step_up_required",
    )
    .await;
    // Ordinary changes and an isolated profile need none.
    let (status, _, _) = run(
        &app,
        call(
            "POST",
            &format!("{BASE}/lima:disable"),
            &maya,
            Some(&json!({})),
            &[],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn an_admin_runs_the_whole_profile_lifecycle() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;

    // Create: a shared profile on an instance with several people starts disabled.
    let (made, etag) = create(&app, &maya, &docker(), "life-1").await;
    assert_eq!(etag, "\"1\"");
    assert_eq!(made["name"], "lima");
    assert_eq!(made["kind"], "docker");
    assert_eq!(made["enabled"], false);
    assert_eq!(made["implicit"], false);
    assert_eq!(made["is_default"], false);
    assert_eq!(made["cross_thread"], "shared");
    assert_eq!(made["acknowledged"], false);
    assert_eq!(made["project_override_count"], 0);
    assert_eq!(made["egress_badge"], "open");
    assert_eq!(made["allowed_for"]["mode"], "everyone");
    assert_eq!(made["secret_refs"], json!({"host": "env:LIMA_DOCKER_HOST"}));
    assert_eq!(made["config"]["zone"], "home");
    assert_eq!(made["version"], 1);

    // The same name again is a conflict; a replay of the same key is the ADR-0004 409.
    let again = call(
        "POST",
        BASE,
        &maya,
        Some(&docker()),
        &[("Idempotency-Key", "life-2")],
    );
    expect(&app, again, StatusCode::CONFLICT, "conflict").await;

    // A second, isolated profile; the list is by name.
    let (k, _) = create(&app, &maya, &k8s(), "life-3").await;
    assert_eq!(k["cross_thread"], "isolated");
    let (status, _, list) = run(&app, call("GET", BASE, &maya, None, &[])).await;
    assert_eq!(status, StatusCode::OK);
    let names: Vec<_> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(names, ["lima", "prod-k8s"]);
    assert!(list["instance_default"].is_null());

    // Enabling a shared profile with several people needs the acknowledgement.
    let enable = format!("{BASE}/lima:enable");
    let refused = expect(
        &app,
        call("POST", &enable, &maya, Some(&json!({})), &[]),
        StatusCode::CONFLICT,
        "conflict",
    )
    .await;
    assert_eq!(refused["reason"], "acknowledgement_required", "{refused}");
    let (status, etag, on) = run(
        &app,
        call(
            "POST",
            &enable,
            &maya,
            Some(&json!({"acknowledge": true})),
            &[("Idempotency-Key", "life-4")],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{on}");
    assert_eq!(on["enabled"], true);
    assert_eq!(on["acknowledged"], true);
    assert!(on["acknowledged_at"].is_string());
    assert_eq!(on["acknowledgement_missing"], false);
    assert_eq!(etag.unwrap(), format!("\"{}\"", on["version"]));
    assert_eq!(audit_rows(&t, "threads.runner_enabled").await.len(), 1);

    // GET carries the version; PATCH honours If-Match and bumps it.
    let (status, etag, one) =
        run(&app, call("GET", &format!("{BASE}/lima"), &maya, None, &[])).await;
    assert_eq!(status, StatusCode::OK);
    let current = etag.unwrap();
    let patch = json!({"config": {"zone": "office", "max_running": null}});
    let (status, etag, patched) = run(
        &app,
        call(
            "PATCH",
            &format!("{BASE}/lima"),
            &maya,
            Some(&patch),
            &[("If-Match", &current), ("Idempotency-Key", "life-5")],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(patched["config"], json!({"zone": "office"}));
    assert_eq!(
        patched["version"].as_i64().unwrap(),
        one["version"].as_i64().unwrap() + 1
    );
    assert_ne!(etag.unwrap(), current);
    // The stale tag is refused with the current version.
    let stale = call(
        "PATCH",
        &format!("{BASE}/lima"),
        &maya,
        Some(&patch),
        &[("If-Match", &current), ("Idempotency-Key", "life-6")],
    );
    expect(
        &app,
        stale,
        StatusCode::PRECONDITION_FAILED,
        "version_conflict",
    )
    .await;
    // A bad config key is a validation error naming the key.
    let bad = call(
        "PATCH",
        &format!("{BASE}/lima"),
        &maya,
        Some(&json!({"config": {"image_stable": "x"}})),
        &[],
    );
    expect(
        &app,
        bad,
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    )
    .await;

    // The default, then none.
    let (status, _, set) = run(
        &app,
        call(
            "POST",
            SET_DEFAULT,
            &maya,
            Some(&json!({"name": "prod-k8s"})),
            &[("Idempotency-Key", "life-7")],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{set}");
    assert_eq!(set["name"], "prod-k8s");
    let (_, _, list) = run(&app, call("GET", BASE, &maya, None, &[])).await;
    assert_eq!(list["instance_default"], "prod-k8s");
    let flags: Vec<_> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["is_default"].as_bool().unwrap())
        .collect();
    assert_eq!(flags, [false, true]);
    let unknown = call(
        "POST",
        SET_DEFAULT,
        &maya,
        Some(&json!({"name": "nope"})),
        &[],
    );
    expect(
        &app,
        unknown,
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    )
    .await;
    let (status, _, none) = run(
        &app,
        call(
            "POST",
            SET_DEFAULT,
            &maya,
            Some(&json!({"name": null})),
            &[],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{none}");
    assert!(none["name"].is_null());
    // An explicit "none" is stored as the empty string.
    let stored: Value =
        sqlx::query_scalar("SELECT value FROM settings.value WHERE key = 'threads.default_runner'")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!(stored, json!(""));
    let (_, _, list) = run(&app, call("GET", BASE, &maya, None, &[])).await;
    assert!(list["instance_default"].is_null());

    // A project default is counted on the profile and cleared with null.
    let (status, _, set) = run(
        &app,
        call(
            "POST",
            SET_PROJECT_DEFAULT,
            &maya,
            Some(&json!({"project": "default", "name": "prod-k8s"})),
            &[("Idempotency-Key", "life-8")],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{set}");
    assert_eq!(set["name"], "prod-k8s");
    let (_, _, one) = run(
        &app,
        call("GET", &format!("{BASE}/prod-k8s"), &maya, None, &[]),
    )
    .await;
    assert_eq!(one["project_override_count"], 1);
    expect(
        &app,
        call(
            "POST",
            SET_PROJECT_DEFAULT,
            &maya,
            Some(&json!({"project": "no-such-project", "name": "prod-k8s"})),
            &[],
        ),
        StatusCode::NOT_FOUND,
        "not_found",
    )
    .await;
    let (status, _, _) = run(
        &app,
        call(
            "POST",
            SET_PROJECT_DEFAULT,
            &maya,
            Some(&json!({"project": "default", "name": null})),
            &[],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, _, one) = run(
        &app,
        call("GET", &format!("{BASE}/prod-k8s"), &maya, None, &[]),
    )
    .await;
    assert_eq!(one["project_override_count"], 0);

    // Disable stops new starts only.
    let (status, _, off) = run(
        &app,
        call(
            "POST",
            &format!("{BASE}/lima:disable"),
            &maya,
            Some(&json!({})),
            &[("Idempotency-Key", "life-9")],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{off}");
    assert_eq!(off["enabled"], false);

    // Kinds this release does not serve are refused (`host` is served, behind the server file's
    // gate: see the host tests below).
    for kind in ["e2b"] {
        let mut body = docker();
        body["name"] = json!("other");
        body["kind"] = json!(kind);
        let res = expect(
            &app,
            call("POST", BASE, &maya, Some(&body), &[]),
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_failed",
        )
        .await;
        assert!(
            res.to_string().contains("not available in this release"),
            "{res}"
        );
    }
    expect(
        &app,
        call("GET", &format!("{BASE}/missing"), &maya, None, &[]),
        StatusCode::NOT_FOUND,
        "not_found",
    )
    .await;

    // Every change left an audit row of names only, and one domain event each.
    for (action, n) in [
        ("threads.runner_created", 2),
        ("threads.runner_updated", 1),
        ("threads.runner_disabled", 1),
        ("threads.runner_enabled", 1),
        // Four that somebody asked for, and the first enabled runner.
        ("threads.runner_default_set", 5),
    ] {
        let rows = audit_rows(&t, action).await;
        assert_eq!(rows.len(), n, "{action}: {rows:?}");
        for row in &rows {
            assert!(
                row["runner"].is_string() || row["scope"].is_string(),
                "{row}"
            );
        }
    }
    let events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events.outbox WHERE type = 'threads.runner.changed'",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    assert_eq!(events, 2 + 1 + 1 + 1 + 5);
}

#[tokio::test]
async fn a_secret_is_never_accepted_inline_stored_returned_audited_or_logged() {
    let logs = Logs::default();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(logs.clone())
            .finish(),
    );
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;

    const SECRETS: [&str; 5] = [
        "sk-ant-oat01-fictional-INLINE-SECRET",
        "hunter2-fictional",
        "-----BEGIN PRIVATE KEY-----",
        "ghp_fictionalINLINEtoken0123456789",
        "client-key-data-fictional",
    ];
    let attempts = [
        // A secret as the reference value.
        json!({"name": "a1", "kind": "docker", "secret_refs": {"host": SECRETS[0]}}),
        json!({"name": "a2", "kind": "docker", "secret_refs": {"host": "env:HOST", "extra": "env:X"}}),
        // A secret-looking field in the config, whatever the value.
        json!({"name": "a3", "kind": "docker", "config": {"host": "unix:///x.sock", "password": SECRETS[1]}}),
        json!({"name": "a4", "kind": "k8s", "config": {"image_stable": "i:1", "token": SECRETS[3]}}),
        // Credentials inside a connection string.
        json!({"name": "a5", "kind": "docker", "config": {"host": format!("ssh://root:{}@lima.example", SECRETS[1])}}),
        // A kubeconfig document pasted into the config.
        json!({"name": "a6", "kind": "k8s", "config": {"image_stable": "i:1", "kubeconfig": format!("apiVersion: v1\n{}: abc", SECRETS[4])}}),
        json!({"name": "a7", "kind": "k8s", "config": {"image_stable": "i:1"}, "secret_refs": {"kubeconfig": SECRETS[2]}}),
        // A secret in a field the schema does not have.
        json!({"name": "a8", "kind": "docker", "config": {"host": "unix:///x.sock"}, "secret": SECRETS[0]}),
        json!({"name": "a9", "kind": "docker", "config": {"host": "unix:///x.sock"}, "api_key": SECRETS[3]}),
    ];
    for (case, body) in attempts.iter().enumerate() {
        let key = format!("sec-case-{case}");
        let (status, _, out) = run(
            &app,
            call(
                "POST",
                BASE,
                &maya,
                Some(body),
                &[("Idempotency-Key", key.as_str())],
            ),
        )
        .await;
        assert!(
            status == StatusCode::UNPROCESSABLE_ENTITY || status == StatusCode::BAD_REQUEST,
            "{body}: {status} {out}"
        );
        // Refused by validation itself, not by a reused idempotency key.
        assert!(
            matches!(
                out["code"].as_str(),
                Some("validation_failed" | "unknown_field")
            ),
            "{body}: {out}"
        );
        let text = out.to_string();
        for secret in SECRETS {
            assert!(
                !text.contains(secret),
                "the response echoes a secret: {text}"
            );
        }
    }
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.runner_profile")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(rows, 0, "a rejected request creates nothing");

    // A patch is held to the same rules.
    create(&app, &maya, &k8s(), "sec-2").await;
    for body in [
        json!({"config": {"api_key": SECRETS[3]}}),
        json!({"secret_refs": {"kubeconfig": SECRETS[0]}}),
        json!({"config": {"kubeconfig": format!("apiVersion: v1\n{}", SECRETS[4])}}),
    ] {
        let (status, _, out) = run(
            &app,
            call(
                "PATCH",
                &format!("{BASE}/prod-k8s"),
                &maya,
                Some(&body),
                &[],
            ),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {out}");
        for secret in SECRETS {
            assert!(!out.to_string().contains(secret));
        }
    }

    // The accepted reference is a name: the response, the audit row and the event carry the name
    // and no resolved value, and the core never resolves it.
    let body = json!({"secret_refs": {"kubeconfig": "env:PROD_KUBECONFIG_FICTIONAL"}});
    let (status, _, out) = run(
        &app,
        call(
            "PATCH",
            &format!("{BASE}/prod-k8s"),
            &maya,
            Some(&body),
            &[],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(
        out["secret_refs"]["kubeconfig"],
        "env:PROD_KUBECONFIG_FICTIONAL"
    );
    let rows = audit_rows(&t, "threads.runner_updated").await;
    assert_eq!(rows.len(), 1);
    assert!(rows[0].to_string().contains("kubeconfig"));
    let everything = format!(
        "{out}{}{}",
        rows[0],
        sqlx::query_scalar::<_, Value>("SELECT payload FROM events.outbox WHERE type = 'threads.runner.changed' ORDER BY id DESC LIMIT 1")
            .fetch_one(t.test.admin())
            .await
            .unwrap()
    );
    assert!(!everything.contains("kubeconfig-resolved-VALUE-0001"));
    for secret in SECRETS {
        assert!(!everything.contains(secret));
    }
    let captured = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    for secret in SECRETS.iter().chain(&["kubeconfig-resolved-VALUE-0001"]) {
        assert!(!captured.contains(secret), "a log line carries {secret}");
    }
}

#[tokio::test]
async fn an_identity_field_of_a_referenced_profile_cannot_move() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    create(&app, &maya, &docker(), "id-1").await;

    // A sandbox pinned to the profile (the thread is not needed for this check).
    let mut tx = t.test.admin().begin().await.unwrap();
    sqlx::query("SET LOCAL session_replication_role = replica")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO threads.sandbox (id, thread_id, desired_state, runner) VALUES ('th-4101', gen_random_uuid(), 'running', 'lima')")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    for body in [
        json!({"config": {"host": "tcp://other.example:2375"}}),
        json!({"secret_refs": {"host": "env:OTHER_DOCKER_HOST"}}),
    ] {
        let err = expect(
            &app,
            call("PATCH", &format!("{BASE}/lima"), &maya, Some(&body), &[]),
            StatusCode::CONFLICT,
            "conflict",
        )
        .await;
        assert_eq!(err["reason"], "runner_identity_changed", "{err}");
    }
    // A field that does not decide the backend still moves, and the recorded identity stays.
    let (status, _, out) = run(
        &app,
        call(
            "PATCH",
            &format!("{BASE}/lima"),
            &maya,
            Some(&json!({"config": {"zone": "office"}})),
            &[],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    // Disabling a referenced profile is fine; the sandbox keeps being served.
    let (status, _, _) = run(
        &app,
        call(
            "POST",
            &format!("{BASE}/lima:disable"),
            &maya,
            Some(&json!({})),
            &[],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn a_grandfathered_default_is_shown_and_acknowledged_later() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    sqlx::query("INSERT INTO threads.runner_profile (name, kind, enabled, implicit, cross_thread, acknowledgement_missing, capabilities, backend_identity) VALUES ('default', 'docker', true, true, 'shared', true, $1, 'docker:daemon-1')")
        .bind(json!({"docker_in_thread": "privileged-vm", "egress": "host-guard", "isolation": "vm", "snapshots": true, "snapshot_kind": "copy", "console": "tunnel"}))
        .execute(t.test.admin())
        .await
        .unwrap();
    let (status, _, one) = run(
        &app,
        call("GET", &format!("{BASE}/default"), &maya, None, &[]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{one}");
    assert_eq!(one["implicit"], true);
    assert_eq!(one["enabled"], true);
    assert_eq!(one["acknowledgement_missing"], true);
    assert_eq!(one["acknowledged"], false);
    assert_eq!(one["egress_badge"], "host-guard");
    assert_eq!(one["capabilities"]["isolation"], "vm");
    assert_eq!(one["capabilities"]["docker_in_thread"], "privileged-vm");
    assert_eq!(one["capabilities"]["snapshots"], true);
    // With no setting written, the enabled `default` is the instance default.
    assert_eq!(one["is_default"], true);
    let (status, _, ack) = run(
        &app,
        call(
            "POST",
            &format!("{BASE}/default:enable"),
            &maya,
            Some(&json!({"acknowledge": true})),
            &[],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ack}");
    assert_eq!(ack["acknowledgement_missing"], false);
    assert_eq!(ack["acknowledged"], true);
}

/// OS4b PR review M5: moving the backend settings of a profile nothing references drops the
/// identity the control plane recorded, so its next announce records the new backend.
#[tokio::test]
async fn moving_backend_settings_of_an_unreferenced_profile_drops_the_recorded_identity() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    create(&app, &maya, &docker(), "ident-1").await;
    let identity = || async {
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT backend_identity FROM threads.runner_profile WHERE name = 'lima'",
        )
        .fetch_one(t.test.admin())
        .await
        .unwrap()
    };
    sqlx::query("UPDATE threads.runner_profile SET backend_identity = 'docker:daemon-1' WHERE name = 'lima'")
        .execute(t.test.admin())
        .await
        .unwrap();
    // A setting that does not decide the backend keeps it.
    let (status, _, out) = run(
        &app,
        call(
            "PATCH",
            &format!("{BASE}/lima"),
            &maya,
            Some(&json!({"config": {"zone": "office"}})),
            &[],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(identity().await.as_deref(), Some("docker:daemon-1"));
    let (status, _, out) = run(
        &app,
        call(
            "PATCH",
            &format!("{BASE}/lima"),
            &maya,
            Some(&json!({"config": {"host": "tcp://other.example:2375"}})),
            &[],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(identity().await, None);
}

fn host() -> Value {
    json!({"name": "laptop", "kind": "host", "config": {"root": "/srv/wp-host"}})
}

/// The app of a server whose configuration file enables `[runners.host]` through the same
/// `WRAPT__` environment layering as any other key of the file.
async fn app_with_host_enabled() -> TestApp {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    support::grant_platform_roles(&test).await;
    let config = support::config(&test, &[("WRAPT__RUNNERS__HOST__ENABLED", "true")]);
    support::build_on(test, config, wrapt_app::ProcessRole::Server, vec![]).await
}

#[tokio::test]
async fn a_host_profile_is_refused_unless_the_server_file_enables_it() {
    // Off by default (the repository's own file does not enable it).
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    let refused = expect(
        &app,
        call(
            "POST",
            BASE,
            &maya,
            Some(&host()),
            &[("Idempotency-Key", "h-1")],
        ),
        StatusCode::CONFLICT,
        "conflict",
    )
    .await;
    assert_eq!(refused["reason"], "host_runner_disabled", "{refused}");
    // The profile body has no `enabled` key that could turn it on, and the section is not an
    // API setting: an `enabled` key in `config` is a validation error either way.
    let bad = json!({"name": "laptop", "kind": "host", "config": {"enabled": true}});
    let (status, _, _) = run(
        &app,
        call(
            "POST",
            BASE,
            &maya,
            Some(&bad),
            &[("Idempotency-Key", "h-2")],
        ),
    )
    .await;
    assert!(status == StatusCode::UNPROCESSABLE_ENTITY || status == StatusCode::CONFLICT);
}

#[tokio::test]
async fn an_enabled_host_profile_shows_its_prohibitions_and_who_it_runs_as() {
    let t = app_with_host_enabled().await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    let (made, _) = create(&app, &maya, &host(), "h-3").await;
    assert_eq!(made["kind"], "host");
    assert_eq!(made["cross_thread"], "shared");
    // Several people on the instance: created disabled until an acknowledgement.
    assert_eq!(made["enabled"], false);
    assert_eq!(made["runs_as"], "server-user");
    let list = made["prohibitions"].as_array().unwrap();
    assert_eq!(list.len(), 7, "{made}");
    for (i, p) in list.iter().enumerate() {
        assert_eq!(p["n"], i + 1);
        assert_eq!(p["status"], "enforced");
        assert!(!p["title"].as_str().unwrap().is_empty());
    }
    // `enabled` is no setting of the profile.
    let bad = json!({"name": "other", "kind": "host", "config": {"enabled": true}});
    expect(
        &app,
        call(
            "POST",
            BASE,
            &maya,
            Some(&bad),
            &[("Idempotency-Key", "h-4")],
        ),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    )
    .await;
    // Other kinds carry neither field.
    let (docker, _) = create(&app, &maya, &docker(), "h-5").await;
    assert!(docker.get("prohibitions").is_none() && docker.get("runs_as").is_none());
}

const MARKER: &str = "ghp_fictionalMARKERsecret0123456789";

async fn app_with_store_key() -> TestApp {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    support::grant_platform_roles(&test).await;
    let key = support::integrations::master_key();
    let config = support::config(
        &test,
        &[("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", key.as_str())],
    );
    support::build_on(test, config, wrapt_app::ProcessRole::Server, vec![]).await
}

async fn status_of(app: &HttpApp, req: Request<Body>) -> (StatusCode, String) {
    let res = send(app, req, None).await;
    let status = res.status();
    (status, support::body_text(res).await)
}

#[tokio::test]
async fn an_admin_sets_lists_and_deletes_runner_secrets_without_any_echo() {
    let logs = Logs::default();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(logs.clone())
            .finish(),
    );
    let t = app_with_store_key().await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    create(&app, &maya, &docker(), "sec-1").await;
    let path = format!("{BASE}/lima/secrets/repo_token");

    // Set: 204, no body, whatever the value.
    let (status, text) = status_of(
        &app,
        call("PATCH", &path, &maya, Some(&json!({"value": MARKER})), &[]),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{text}");
    assert!(text.is_empty(), "{text}");
    // Rotate: the same.
    let (status, _) = status_of(
        &app,
        call(
            "PATCH",
            &path,
            &maya,
            Some(&json!({"value": format!("{MARKER}2")})),
            &[],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    status_of(
        &app,
        call(
            "PATCH",
            &format!("{BASE}/lima/secrets/another"),
            &maya,
            Some(&json!({"value": MARKER})),
            &[],
        ),
    )
    .await;

    // The list is names only, sorted.
    let (status, _, body) = run(
        &app,
        call("GET", &format!("{BASE}/lima/secrets"), &maya, None, &[]),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"names": ["another", "repo_token"]}));

    // No profile view, list or audit row carries the value.
    let mut everything = String::new();
    for p in [BASE.to_owned(), format!("{BASE}/lima")] {
        let (_, _, out) = run(&app, call("GET", &p, &maya, None, &[])).await;
        everything.push_str(&out.to_string());
    }
    let audit: Vec<Value> = sqlx::query_scalar("SELECT to_jsonb(e) FROM audit.entry e")
        .fetch_all(t.test.admin())
        .await
        .unwrap();
    everything.push_str(&serde_json::to_string(&audit).unwrap());
    let profile_rows: Vec<Value> =
        sqlx::query_scalar("SELECT to_jsonb(p) FROM threads.runner_profile p")
            .fetch_all(t.test.admin())
            .await
            .unwrap();
    everything.push_str(&serde_json::to_string(&profile_rows).unwrap());
    let outbox: Vec<Value> = sqlx::query_scalar("SELECT to_jsonb(o) FROM events.outbox o")
        .fetch_all(t.test.admin())
        .await
        .unwrap();
    everything.push_str(&serde_json::to_string(&outbox).unwrap());
    assert!(
        !everything.contains(MARKER),
        "a stored view carries the value"
    );
    // Threads' own audit rows: the profile is the subject, the secret's name the only detail.
    let sets = audit_rows(&t, "threads.runner_secret_set").await;
    assert_eq!(sets.len(), 3);
    assert!(sets.contains(&json!({"secret": "repo_token"})));

    // Delete: 204, idempotent, audited with the name only.
    let (status, text) = status_of(&app, call("DELETE", &path, &maya, None, &[])).await;
    assert_eq!((status, text.as_str()), (StatusCode::NO_CONTENT, ""));
    let (status, _) = status_of(&app, call("DELETE", &path, &maya, None, &[])).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        audit_rows(&t, "threads.runner_secret_delete").await.len(),
        2
    );
    let (_, _, body) = run(
        &app,
        call("GET", &format!("{BASE}/lima/secrets"), &maya, None, &[]),
    )
    .await;
    assert_eq!(body, json!({"names": ["another"]}));

    let captured = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(!captured.contains(MARKER), "a log line carries the value");
}

#[tokio::test]
async fn runner_secret_input_is_validated_and_only_for_existing_profiles() {
    let t = app_with_store_key().await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    create(&app, &maya, &docker(), "val-1").await;
    let patch = |path: &str, body: Value| call("PATCH", path, &maya, Some(&body), &[]);
    // An unknown profile is 404 on all three, and nothing is stored.
    for req in [
        patch(
            &format!("{BASE}/nobody/secrets/tok"),
            json!({"value": MARKER}),
        ),
        call(
            "DELETE",
            &format!("{BASE}/nobody/secrets/tok"),
            &maya,
            None,
            &[],
        ),
        call("GET", &format!("{BASE}/nobody/secrets"), &maya, None, &[]),
    ] {
        expect(&app, req, StatusCode::NOT_FOUND, "not_found").await;
    }
    // A bad name, an empty value and an unknown field are 4xx and never echo the value.
    for (path, body) in [
        (
            format!("{BASE}/lima/secrets/Bad_Name"),
            json!({"value": MARKER}),
        ),
        (format!("{BASE}/lima/secrets/tok"), json!({"value": ""})),
        (
            format!("{BASE}/lima/secrets/tok"),
            json!({"value": MARKER, "x": 1}),
        ),
        (format!("{BASE}/lima/secrets/tok"), json!({})),
    ] {
        let (status, text) = status_of(&app, patch(&path, body.clone())).await;
        assert!(status.is_client_error(), "{body}: {status}");
        assert!(!text.contains(MARKER), "{text}");
    }
    let (_, _, body) = run(
        &app,
        call("GET", &format!("{BASE}/lima/secrets"), &maya, None, &[]),
    )
    .await;
    assert_eq!(body, json!({"names": []}));
}

#[tokio::test]
async fn runner_secrets_need_a_recent_sign_in_to_change_but_not_to_list() {
    let t = app_with_store_key().await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    create(&app, &maya, &docker(), "step-1").await;
    let path = format!("{BASE}/lima/secrets/tok");
    let (status, _) = status_of(
        &app,
        call("PATCH", &path, &maya, Some(&json!({"value": "v-1"})), &[]),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    t.clock.advance(jiff::SignedDuration::from_secs(16 * 60));
    expect(
        &app,
        call("PATCH", &path, &maya, Some(&json!({"value": MARKER})), &[]),
        StatusCode::FORBIDDEN,
        "step_up_required",
    )
    .await;
    expect(
        &app,
        call("DELETE", &path, &maya, None, &[]),
        StatusCode::FORBIDDEN,
        "step_up_required",
    )
    .await;
    let (status, _, body) = run(
        &app,
        call("GET", &format!("{BASE}/lima/secrets"), &maya, None, &[]),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"names": ["tok"]}));
    // Nothing changed by the refused calls.
    assert_eq!(audit_rows(&t, "threads.runner_secret_set").await.len(), 1);
    assert!(
        audit_rows(&t, "threads.runner_secret_delete")
            .await
            .is_empty()
    );
}

/// ADR-0004 has no `PUT`: the secret write is a merge `PATCH`, and a `PUT` on the path is not
/// routed, so the convention cannot regress.
#[tokio::test]
async fn put_on_a_runner_secret_is_not_routed() {
    let t = app_with_store_key().await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    create(&app, &maya, &docker(), "put-1").await;
    let path = format!("{BASE}/lima/secrets/tok");
    let (status, _) = status_of(
        &app,
        call("PUT", &path, &maya, Some(&json!({"value": MARKER})), &[]),
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    let (status, _, body) = run(
        &app,
        call("GET", &format!("{BASE}/lima/secrets"), &maya, None, &[]),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"names": []}));
}
