//! The internal sandbox API (AG3 plan D7-D9): `GET /api/internal/sandbox/egress`,
//! `GET /api/internal/sandbox/{id}/session` and `POST /api/internal/sandbox/egress/records`, on the
//! sandbox listener only and for the egress tier's service account only. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::mcp;
use support::{
    MAYA, TOM, TestApp, body_json, body_text, build_on, config, grant_platform_roles, header_of,
    http_app, load_fixture_people, send, sign_in,
};
use uuid::Uuid;
use wrapt_app::cli::ServiceAccountsCommand;
use wrapt_app::{AppBuilder, ProcessRole};
use wrapt_core::Ctx;
use wrapt_core::principal::Scope;
use wrapt_egress_api::internal::{
    Channel, EgressDenial, EgressRecord, Integrations, MAX_RECORDS_PER_BATCH, RecordBatch,
    SandboxEgress, Verdict,
};
use wrapt_egress_api::{DirectoryError, EffectivePolicy, EgressDirectory};
use wrapt_identity::CreateServiceAccount;
use wrapt_testkit::TestDb;

const SANDBOX: &str = "sb-fictional-1";
const SANDBOX_LISTEN: &str = "127.0.0.1:18081";

/// A directory the tests control.
#[derive(Default)]
struct FakeDirectory {
    sandboxes: Mutex<Vec<SandboxEgress>>,
    fail_sandboxes: AtomicBool,
    fail_denials: AtomicBool,
    denials: Mutex<Vec<EgressDenial>>,
}

impl FakeDirectory {
    fn with(sandboxes: Vec<SandboxEgress>) -> Arc<Self> {
        Arc::new(Self {
            sandboxes: Mutex::new(sandboxes),
            ..Self::default()
        })
    }

    fn denials(&self) -> Vec<EgressDenial> {
        self.denials.lock().unwrap().clone()
    }
}

#[async_trait]
impl EgressDirectory for FakeDirectory {
    async fn sandboxes(&self, _cx: &Ctx) -> Result<Vec<SandboxEgress>, DirectoryError> {
        if self.fail_sandboxes.load(Ordering::SeqCst) {
            return Err(DirectoryError::Unavailable("fictional outage".to_owned()));
        }
        Ok(self.sandboxes.lock().unwrap().clone())
    }

    async fn policy_for_subject(
        &self,
        _cx: &Ctx,
        _subject: &str,
    ) -> Result<Option<EffectivePolicy>, DirectoryError> {
        Ok(None)
    }

    async fn record_denials(
        &self,
        _cx: &Ctx,
        denials: &[EgressDenial],
    ) -> Result<(), DirectoryError> {
        if self.fail_denials.load(Ordering::SeqCst) {
            return Err(DirectoryError::Internal("fictional failure".to_owned()));
        }
        self.denials.lock().unwrap().extend_from_slice(denials);
        Ok(())
    }
}

fn entry(sandbox: &str) -> SandboxEgress {
    SandboxEgress {
        sandbox: sandbox.to_owned(),
        subject: "TH-1".to_owned(),
        addresses: vec!["10.20.0.5".parse().unwrap()],
        policy: EffectivePolicy::deny_all(),
        integrations: Integrations::default(),
    }
}

/// One adapter per fake directory.
fn adapters(dirs: &[Arc<FakeDirectory>]) -> Vec<support::Adapter> {
    dirs.iter()
        .cloned()
        .map(|d| -> support::Adapter {
            Box::new(move |app: &mut AppBuilder| {
                app.egress_directory(d);
            })
        })
        .collect()
}

fn settings_of<'a>(settings: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    let mut all = vec![("WRAPT__SERVER__SANDBOX_LISTEN", SANDBOX_LISTEN)];
    all.extend_from_slice(settings);
    all
}

/// The app with no egress account listed (`[sandbox] egress_accounts` empty).
async fn app_with(dirs: Vec<Arc<FakeDirectory>>, settings: &[(&str, &str)]) -> TestApp {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let cfg = config(&test, &settings_of(settings));
    let t = build_on(test, cfg, ProcessRole::Server, adapters(&dirs)).await;
    load_fixture_people(&t).await;
    t
}

/// The app rebuilt on the same database with `adjust` applied to its configuration, after the
/// accounts it lists exist.
async fn rebuilt(
    t: TestApp,
    dirs: &[Arc<FakeDirectory>],
    settings: &[(&str, &str)],
    adjust: impl FnOnce(&mut wrapt_app::config::AppConfig),
) -> TestApp {
    support::rebuild_with(t, &settings_of(settings), adapters(dirs), adjust).await
}

/// The app as the egress tier's own account sees it: the account exists, is listed in
/// `[sandbox] egress_accounts`, and holds `sandbox:admin`. Returns the app and its token.
async fn listed_app(dirs: Vec<Arc<FakeDirectory>>, settings: &[(&str, &str)]) -> (TestApp, String) {
    let t = app_with(dirs.clone(), settings).await;
    let account = service_account(&t, "egress-tier", &["sandbox:admin"]).await;
    let t = rebuilt(t, &dirs, settings, |cfg| {
        cfg.sandbox.egress_accounts = vec![account.id];
    })
    .await;
    (t, account.token)
}

/// A service account holding `scopes`.
async fn service_account(
    t: &TestApp,
    name: &str,
    scopes: &[&str],
) -> wrapt_identity::CreatedServiceAccount {
    t.app
        .platform
        .identity
        .service_accounts()
        .create(
            &Ctx::system("test", t.clock.clone()),
            CreateServiceAccount {
                name: name.to_owned(),
                scopes: scopes.iter().map(|s| s.parse::<Scope>().unwrap()).collect(),
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
}

/// A service account holding `scopes`; returns its token.
async fn service_token(t: &TestApp, name: &str, scopes: &[&str]) -> String {
    service_account(t, name, scopes).await.token
}

async fn egress_token(t: &TestApp) -> String {
    service_token(t, "egress-tier", &["sandbox:admin"]).await
}

fn request(
    method: &str,
    path: &str,
    token: Option<&str>,
    key: Option<&str>,
    body: Option<&Value>,
) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        b = b.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    if let Some(key) = key {
        b = b.header("idempotency-key", key);
    }
    match body {
        Some(body) => b
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    }
}

fn record(sandbox: &str, host: &str, decision: Verdict, channel: Channel) -> EgressRecord {
    EgressRecord {
        id: Uuid::now_v7().to_string(),
        grant_id: None,
        sandbox: sandbox.to_owned(),
        subject: "TH-1".to_owned(),
        channel,
        host: host.to_owned(),
        port: 443,
        decision,
        reason: (decision == Verdict::Deny).then(|| "not_allowed".to_owned()),
        bytes_up: 120,
        bytes_down: 4_096,
        duration_ms: 35,
        at: "2026-10-25T10:00:00Z".parse().unwrap(),
    }
}

fn batch(records: Vec<EgressRecord>) -> Value {
    serde_json::to_value(RecordBatch { records }).unwrap()
}

fn key() -> String {
    Uuid::now_v7().to_string()
}

/// `(action, outcome, actor, agent_ref, actor_user_id, details)` of every egress audit row.
type Row = (String, String, Value, Option<String>, Uuid, Value);

async fn egress_rows(t: &TestApp) -> Vec<Row> {
    sqlx::query_as(
        "SELECT action, outcome, actor, agent_ref, actor_user_id, details FROM audit.entry \
         WHERE action LIKE 'egress.%' ORDER BY occurred_at, id",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap()
}

// ------------------------------------------------------------------------ who may call

#[tokio::test]
async fn only_a_service_account_with_the_internal_permission_passes() {
    let (t, token) = listed_app(vec![], &[]).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let creds = mcp::agent(&t, TOM, SANDBOX).await;
    let pat = mcp::pat(&t, TOM).await;
    let public = http_app(&t);
    let cookie = sign_in(&public, MAYA).await;
    let weak = service_token(&t, "no-permission", &["tasks:read"]).await;
    let good = token.clone();
    let body = batch(vec![]);
    let session_path = format!("/api/internal/sandbox/{SANDBOX}/session");
    let routes: [(&str, &str, Option<&Value>); 3] = [
        ("GET", "/api/internal/sandbox/egress", None),
        ("GET", session_path.as_str(), None),
        ("POST", "/api/internal/sandbox/egress/records", Some(&body)),
    ];
    for (method, path, payload) in routes {
        let k = key();
        let send_as = |token: Option<&str>, extra: Option<(&str, &str)>| {
            let mut req = request(method, path, token, Some(&k), payload);
            if let Some((name, value)) = extra {
                req.headers_mut().insert(
                    name.parse::<header::HeaderName>().unwrap(),
                    value.parse().unwrap(),
                );
            }
            send(&sandbox, req, None)
        };
        // Anonymous, a PAT, a session cookie and a bad token: 401.
        assert_eq!(
            send_as(None, None).await.status(),
            401,
            "{method} {path} anonymous"
        );
        assert_eq!(
            send_as(Some(&pat), None).await.status(),
            401,
            "{method} {path} PAT"
        );
        assert_eq!(
            send_as(None, Some(("cookie", cookie.as_str())))
                .await
                .status(),
            401,
            "{method} {path} cookie"
        );
        assert_eq!(
            send_as(Some("hrn_sat_not-a-token"), None).await.status(),
            401,
            "{method} {path} malformed"
        );
        // An agent token with its sandbox id, and a service account without the permission: 403.
        assert_eq!(
            send_as(Some(&creds.token), Some(("x-workplace-sandbox", SANDBOX)))
                .await
                .status(),
            403,
            "{method} {path} agent"
        );
        assert_eq!(
            send_as(Some(&weak), None).await.status(),
            403,
            "{method} {path} weak"
        );
        // The egress service account passes (the session route may still say 404/410, never 401/403).
        let status = send_as(Some(&good), None).await.status();
        assert!(
            ![401, 403].contains(&status.as_u16()),
            "{method} {path}: {status}"
        );
    }
}

#[tokio::test]
async fn the_public_listener_has_no_internal_routes() {
    let (t, token) = listed_app(vec![], &[]).await;
    let public = http_app(&t);
    for (method, path) in [
        ("GET", "/api/internal/sandbox/egress"),
        ("GET", "/api/internal/sandbox/sb-fictional-1/session"),
        ("POST", "/api/internal/sandbox/egress/records"),
    ] {
        let res = send(
            &public,
            request(method, path, Some(&token), Some(&key()), None),
            None,
        )
        .await;
        assert_eq!(res.status(), 404, "{method} {path}");
    }
    // The token itself is not accepted on the public listener either.
    let res = send(
        &public,
        request("GET", "/api/v1/me", Some(&token), None, None),
        None,
    )
    .await;
    assert_eq!(res.status(), 401);
}

#[tokio::test]
async fn the_internal_routes_are_not_in_the_public_openapi_document() {
    let t = app_with(vec![], &[]).await;
    let public = http_app(&t);
    let res = send(
        &public,
        request("GET", "/api/v1/openapi.json", None, None, None),
        None,
    )
    .await;
    assert_eq!(res.status(), 200);
    assert!(!body_text(res).await.contains("/api/internal"));
}

#[tokio::test]
async fn a_service_account_token_is_refused_on_mcp() {
    let (t, token) = listed_app(vec![], &[]).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    for header_value in [None, Some(SANDBOX)] {
        let res = send(
            &sandbox,
            mcp::request(
                SANDBOX_LISTEN,
                Some(&token),
                header_value,
                "tools/list",
                None,
                json!({}),
            ),
            None,
        )
        .await;
        assert_eq!(res.status(), 403, "{header_value:?}");
    }
}

// ------------------------------------------------------------------------ the directory

#[tokio::test]
async fn the_directory_is_the_union_of_the_providers_and_a_provider_error_is_503() {
    let a = FakeDirectory::with(vec![entry("sb-fictional-1")]);
    let b = FakeDirectory::with(vec![entry("sb-fictional-2")]);
    let (t, token) = listed_app(vec![a.clone(), b.clone()], &[]).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let get = || {
        request(
            "GET",
            "/api/internal/sandbox/egress",
            Some(&token),
            None,
            None,
        )
    };

    let res = send(&sandbox, get(), None).await;
    assert_eq!(res.status(), 200);
    assert_eq!(header_of(&res, "cache-control"), "no-store");
    let body = body_json(res).await;
    let want = json!([entry("sb-fictional-1"), entry("sb-fictional-2")]);
    assert_eq!(body["sandboxes"], serde_json::to_value(want).unwrap());
    assert!(body["generated_at"].is_string());

    b.fail_sandboxes.store(true, Ordering::SeqCst);
    let res = send(&sandbox, get(), None).await;
    assert_eq!(res.status(), 503);
    assert_eq!(body_json(res).await["code"], "service_unavailable");
}

#[tokio::test]
async fn with_no_provider_the_directory_is_empty() {
    let (t, token) = listed_app(vec![], &[]).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let res = send(
        &sandbox,
        request(
            "GET",
            "/api/internal/sandbox/egress",
            Some(&token),
            None,
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 200);
    assert_eq!(body_json(res).await["sandboxes"], json!([]));
}

// ------------------------------------------------------------------------ the session

#[tokio::test]
async fn the_session_carries_a_working_agent_token_and_is_never_cached() {
    let (t, token) = listed_app(vec![], &[]).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let _ = mcp::agent(&t, TOM, SANDBOX).await;
    let path = format!("/api/internal/sandbox/{SANDBOX}/session");

    let res = send(
        &sandbox,
        request("GET", &path, Some(&token), None, None),
        None,
    )
    .await;
    assert_eq!(res.status(), 200);
    assert_eq!(header_of(&res, "cache-control"), "no-store");
    let body = body_json(res).await;
    let agent_token = body["token"].as_str().unwrap().to_owned();
    assert!(wrapt_identity::agent_token_is_well_formed(&agent_token));
    assert_eq!(body["cnf"]["sandbox"], SANDBOX);
    assert_eq!(body["subject"], "TH-1");
    assert_eq!(body["toolsets"], json!(["core"]));
    assert_eq!(body["policies"], json!({"*": {"mode": "review"}}));
    assert_eq!(body["epoch"], 1);
    assert!(body["expires_at"].is_string());
    assert!(body.get("credentials").is_none());
    assert!(body.get("budgets").is_none() && body.get("holder").is_none());

    // The token works on /mcp with the sandbox id, and only with it.
    let res = send(
        &sandbox,
        mcp::request(
            SANDBOX_LISTEN,
            Some(&agent_token),
            Some(SANDBOX),
            "tools/list",
            None,
            json!({}),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 200);
    let res = send(
        &sandbox,
        mcp::request(
            SANDBOX_LISTEN,
            Some(&agent_token),
            Some("sb-fictional-other"),
            "tools/list",
            None,
            json!({}),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 401);

    // Each call mints another token.
    let again = send(
        &sandbox,
        request("GET", &path, Some(&token), None, None),
        None,
    )
    .await;
    assert_ne!(body_json(again).await["token"], agent_token.as_str());
}

#[tokio::test]
async fn no_grant_is_404_and_a_revoked_grant_is_410_grant_revoked() {
    let (t, token) = listed_app(vec![], &[]).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let get = |id: &str| {
        request(
            "GET",
            &format!("/api/internal/sandbox/{id}/session"),
            Some(&token),
            None,
            None,
        )
    };

    let res = send(&sandbox, get("sb-fictional-never"), None).await;
    assert_eq!(res.status(), 404);
    assert_eq!(body_json(res).await["code"], "not_found");

    let creds = mcp::agent(&t, TOM, SANDBOX).await;
    assert_eq!(send(&sandbox, get(SANDBOX), None).await.status(), 200);
    t.app
        .platform
        .identity
        .agent_grants()
        .revoke(
            &Ctx::system("test", t.clock.clone()),
            creds.grant_id,
            "done",
        )
        .await
        .unwrap();
    let res = send(&sandbox, get(SANDBOX), None).await;
    assert_eq!(res.status(), 410);
    assert_eq!(header_of(&res, "content-type"), "application/problem+json");
    assert_eq!(header_of(&res, "cache-control"), "no-store");
    let problem = body_json(res).await;
    assert_eq!(problem["code"], "grant_revoked");
    assert_eq!(problem["status"], 410);
    assert!(problem["type"].as_str().unwrap().ends_with("grant_revoked"));
    assert!(problem["request_id"].is_string());
    assert!(problem.get("token").is_none());
}

#[tokio::test]
async fn the_session_carries_no_credential_and_does_not_ask_the_directory() {
    // A person's own credentials are delivered by `/sandbox/{id}/credentials`, not here.
    let a = FakeDirectory::with(vec![entry("sb-fictional-1")]);
    let (t, token) = listed_app(vec![a.clone()], &[]).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let _ = mcp::agent(&t, TOM, "sb-fictional-1").await;
    // A directory failure no longer matters to the session: it is not consulted.
    a.fail_sandboxes.store(true, Ordering::SeqCst);
    let res = send(
        &sandbox,
        request(
            "GET",
            "/api/internal/sandbox/sb-fictional-1/session",
            Some(&token),
            None,
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 200);
    let body = body_json(res).await;
    assert!(body["token"].is_string());
    assert!(body.get("credentials").is_none());
}

// ------------------------------------------------------------------------ the records

const RECORDS: &str = "/api/internal/sandbox/egress/records";

#[tokio::test]
async fn records_become_audit_rows_attributed_to_the_sandboxs_agent_and_denials_reach_the_provider()
{
    let a = FakeDirectory::with(vec![entry(SANDBOX)]);
    let (t, token) = listed_app(vec![a.clone()], &[]).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let creds = mcp::agent(&t, TOM, SANDBOX).await;
    let body = batch(vec![
        record(SANDBOX, "api.example", Verdict::Allow, Channel::Connect),
        record(SANDBOX, "blocked.example", Verdict::Deny, Channel::Http),
        record(SANDBOX, "acme.example", Verdict::Allow, Channel::Credential),
        record(
            "sb-fictional-ungranted",
            "other.example",
            Verdict::Allow,
            Channel::Mcp,
        ),
    ]);
    let res = send(
        &sandbox,
        request("POST", RECORDS, Some(&token), Some(&key()), Some(&body)),
        None,
    )
    .await;
    assert_eq!(res.status(), 204);

    let rows = egress_rows(&t).await;
    let actions: Vec<(&str, &str)> = rows.iter().map(|r| (r.0.as_str(), r.1.as_str())).collect();
    assert_eq!(
        actions,
        [
            ("egress.connect", "success"),
            ("egress.http", "denied"),
            ("egress.inject", "success"),
            ("egress.inject", "success"),
        ]
    );
    // The first three belong to the sandbox's agent: the thread, the grant and the user.
    for row in &rows[..3] {
        assert_eq!(row.2["type"], "agent", "{:?}", row.2);
        assert_eq!(row.3.as_deref(), Some("TH-1"));
        assert_eq!(row.4, TOM.as_uuid());
        assert_eq!(
            row.2["agent"]["grant_id"],
            creds.grant_id.as_uuid().to_string()
        );
    }
    // A sandbox without a grant falls back to the service account.
    assert_eq!(rows[3].2["type"], "integration");
    assert_eq!(rows[3].2["integration"], "service_account");
    assert!(rows[3].3.is_none());

    // The details hold exactly the permitted fields, nothing about paths, headers or credentials.
    let mut keys: Vec<&str> = rows[1]
        .5
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "bytes_down",
            "bytes_up",
            "channel",
            "decision",
            "duration_ms",
            "host",
            "port",
            "reason",
            "sandbox",
            "subject"
        ]
    );
    assert_eq!(rows[1].5["host"], "blocked.example");
    assert_eq!(rows[1].5["decision"], "deny");
    assert_eq!(rows[1].5["reason"], "not_allowed");
    assert_eq!(rows[0].5["bytes_down"], 4_096);
    assert!(rows[0].5.get("reason").is_none());

    // Only the denial reaches the provider.
    let denials = a.denials();
    assert_eq!(denials.len(), 1);
    assert_eq!(denials[0].host, "blocked.example");
    assert_eq!(denials[0].sandbox, SANDBOX);
    assert_eq!(denials[0].channel, Channel::Http);
    assert_eq!(denials[0].reason, "not_allowed");
}

#[tokio::test]
async fn hosts_the_audit_gate_would_refuse_are_recorded_by_digest_not_dropped() {
    let (t, token) = listed_app(vec![], &[]).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let _ = mcp::agent(&t, TOM, SANDBOX).await;
    let body = batch(vec![
        // An IP literal is an ordinary denial target.
        record(SANDBOX, "203.0.113.5", Verdict::Deny, Channel::Connect),
        // A name that looks like an email address or a phone number is client-controlled text.
        record(
            SANDBOX,
            "user@secret.example",
            Verdict::Deny,
            Channel::Connect,
        ),
        record(
            SANDBOX,
            "123-456-7890.example",
            Verdict::Deny,
            Channel::Connect,
        ),
    ]);
    let res = send(
        &sandbox,
        request("POST", RECORDS, Some(&token), Some(&key()), Some(&body)),
        None,
    )
    .await;
    assert_eq!(res.status(), 204);
    let rows = egress_rows(&t).await;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].5["host"], "203.0.113.5");
    for row in &rows[1..] {
        assert!(row.5.get("host").is_none(), "{:?}", row.5);
        assert_eq!(row.5["host_sha256_128"].as_str().unwrap().len(), 32);
        assert!(row.5["host_chars"].as_u64().unwrap() > 0);
    }
    let all = serde_json::to_string(&rows.iter().map(|r| &r.5).collect::<Vec<_>>()).unwrap();
    assert!(!all.contains("secret.example") && !all.contains("7890"));
}

#[tokio::test]
async fn more_than_500_records_is_a_400_and_writes_nothing() {
    let (t, token) = listed_app(vec![], &[]).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let one = record(SANDBOX, "api.example", Verdict::Allow, Channel::Connect);
    let body = batch(vec![one.clone(); MAX_RECORDS_PER_BATCH + 1]);
    let res = send(
        &sandbox,
        request("POST", RECORDS, Some(&token), Some(&key()), Some(&body)),
        None,
    )
    .await;
    assert_eq!(res.status(), 400);
    assert_eq!(body_json(res).await["code"], "malformed_request");
    assert!(egress_rows(&t).await.is_empty());
    // A malformed body is a 400 too.
    let bad = json!({"records": [{"sandbox": SANDBOX}]});
    let res = send(
        &sandbox,
        request("POST", RECORDS, Some(&token), Some(&key()), Some(&bad)),
        None,
    )
    .await;
    assert_eq!(res.status(), 400);
}

#[tokio::test]
async fn a_post_without_an_idempotency_key_is_428() {
    let (t, token) = listed_app(vec![], &[]).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let body = batch(vec![record(
        SANDBOX,
        "api.example",
        Verdict::Allow,
        Channel::Connect,
    )]);
    let res = send(
        &sandbox,
        request("POST", RECORDS, Some(&token), None, Some(&body)),
        None,
    )
    .await;
    assert_eq!(res.status(), 428);
    assert!(egress_rows(&t).await.is_empty());
}

#[tokio::test]
async fn the_same_batch_with_the_same_key_is_applied_once() {
    let a = FakeDirectory::with(vec![]);
    let (t, token) = listed_app(vec![a.clone()], &[]).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let _ = mcp::agent(&t, TOM, SANDBOX).await;
    let body = batch(vec![
        record(SANDBOX, "api.example", Verdict::Allow, Channel::Connect),
        record(SANDBOX, "blocked.example", Verdict::Deny, Channel::Connect),
    ]);
    let k = key();
    for _ in 0..2 {
        let res = send(
            &sandbox,
            request("POST", RECORDS, Some(&token), Some(&k), Some(&body)),
            None,
        )
        .await;
        assert_eq!(res.status(), 204);
    }
    assert_eq!(egress_rows(&t).await.len(), 2);
    assert_eq!(a.denials().len(), 1);
    // The same key with another body is refused, not applied.
    let other = batch(vec![record(
        SANDBOX,
        "third.example",
        Verdict::Allow,
        Channel::Connect,
    )]);
    let res = send(
        &sandbox,
        request("POST", RECORDS, Some(&token), Some(&k), Some(&other)),
        None,
    )
    .await;
    assert_eq!(res.status(), 422);
    assert_eq!(egress_rows(&t).await.len(), 2);
    // Another key applies it again.
    let res = send(
        &sandbox,
        request("POST", RECORDS, Some(&token), Some(&key()), Some(&body)),
        None,
    )
    .await;
    assert_eq!(res.status(), 204);
    assert_eq!(egress_rows(&t).await.len(), 4);
}

#[tokio::test]
async fn a_failing_provider_makes_the_batch_503_and_leaves_no_rows_so_a_retry_is_clean() {
    let a = FakeDirectory::with(vec![]);
    let (t, token) = listed_app(vec![a.clone()], &[]).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let _ = mcp::agent(&t, TOM, SANDBOX).await;
    let body = batch(vec![record(
        SANDBOX,
        "blocked.example",
        Verdict::Deny,
        Channel::Connect,
    )]);
    let k = key();
    a.fail_denials.store(true, Ordering::SeqCst);
    let res = send(
        &sandbox,
        request("POST", RECORDS, Some(&token), Some(&k), Some(&body)),
        None,
    )
    .await;
    assert_eq!(res.status(), 503);
    assert!(egress_rows(&t).await.is_empty());
    // The 503 released the key: the retry with the same key applies the batch once.
    a.fail_denials.store(false, Ordering::SeqCst);
    let res = send(
        &sandbox,
        request("POST", RECORDS, Some(&token), Some(&k), Some(&body)),
        None,
    )
    .await;
    assert_eq!(res.status(), 204);
    assert_eq!(egress_rows(&t).await.len(), 1);
    assert_eq!(a.denials().len(), 1);
}

#[tokio::test]
async fn a_denial_redelivered_after_a_partial_provider_failure_keeps_its_id_so_providers_count_it_once()
 {
    // Provider A takes the denial; provider B fails the first delivery. The batch is a 503, the
    // tier posts it again under the same key, and A receives the same denial again.
    let a = FakeDirectory::with(vec![]);
    let b = FakeDirectory::with(vec![]);
    let (t, token) = listed_app(vec![a.clone(), b.clone()], &[]).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let _ = mcp::agent(&t, TOM, SANDBOX).await;
    let body = batch(vec![record(
        SANDBOX,
        "blocked.example",
        Verdict::Deny,
        Channel::Connect,
    )]);
    let sent_id = body["records"][0]["id"].as_str().unwrap().to_owned();
    let k = key();
    b.fail_denials.store(true, Ordering::SeqCst);
    let res = send(
        &sandbox,
        request("POST", RECORDS, Some(&token), Some(&k), Some(&body)),
        None,
    )
    .await;
    assert_eq!(res.status(), 503);
    b.fail_denials.store(false, Ordering::SeqCst);
    let res = send(
        &sandbox,
        request("POST", RECORDS, Some(&token), Some(&k), Some(&body)),
        None,
    )
    .await;
    assert_eq!(res.status(), 204);

    // A heard the denial twice, with the id the tier minted both times.
    let heard = a.denials();
    assert_eq!(heard.len(), 2, "{heard:?}");
    assert!(heard.iter().all(|d| d.id == sent_id), "{heard:?}");
    // A provider that deduplicates by id counts it once; B only ever took the second delivery.
    let counted: std::collections::BTreeSet<_> = heard.iter().map(|d| d.id.clone()).collect();
    assert_eq!(counted.len(), 1);
    assert_eq!(b.denials().len(), 1);
    assert_eq!(b.denials()[0].id, sent_id);
    assert_eq!(
        egress_rows(&t).await.len(),
        1,
        "audit rows are not duplicated"
    );
}

#[tokio::test]
async fn a_record_stamped_with_an_old_grant_keeps_that_grants_actor_after_the_sandbox_is_reassigned()
 {
    let (t, token) = listed_app(vec![FakeDirectory::with(vec![])], &[]).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    // Tom's run held the sandbox first; Maya's run took the same id afterwards.
    let old = mcp::agent(&t, TOM, SANDBOX).await;
    t.app
        .platform
        .identity
        .agent_grants()
        .revoke(
            &wrapt_core::Ctx::system("test", t.clock.clone()),
            old.grant_id,
            "run ended",
        )
        .await
        .unwrap();
    let _new = mcp::agent(&t, MAYA, SANDBOX).await;
    let mut stamped = record(SANDBOX, "old.example", Verdict::Allow, Channel::Connect);
    stamped.grant_id = Some(old.grant_id.to_string());
    let unstamped = record(
        SANDBOX,
        "unstamped.example",
        Verdict::Allow,
        Channel::Connect,
    );
    // A stamp for a grant of another sandbox is not trusted.
    let other = mcp::agent(&t, TOM, "sb-other").await;
    let mut foreign = record(SANDBOX, "foreign.example", Verdict::Allow, Channel::Connect);
    foreign.grant_id = Some(other.grant_id.to_string());
    let res = send(
        &sandbox,
        request(
            "POST",
            RECORDS,
            Some(&token),
            Some(&key()),
            Some(&batch(vec![stamped, unstamped, foreign])),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 204);
    let rows = egress_rows(&t).await;
    let actor_of = |host: &str| -> (Option<String>, Uuid) {
        let r = rows.iter().find(|r| r.5["host"] == host).unwrap();
        (r.3.clone(), r.4)
    };
    assert_eq!(actor_of("old.example").1, TOM.as_uuid(), "{rows:?}");
    assert_eq!(actor_of("unstamped.example").1, MAYA.as_uuid(), "{rows:?}");
    assert_eq!(actor_of("foreign.example").1, MAYA.as_uuid(), "{rows:?}");
}

// ------------------------------------------------------------------------ only the listed accounts

/// The three egress routes, with a sandbox id for the session route.
fn egress_routes(sandbox_id: &str) -> [(&'static str, String, Option<Value>); 3] {
    [
        ("GET", "/api/internal/sandbox/egress".to_owned(), None),
        (
            "GET",
            format!("/api/internal/sandbox/{sandbox_id}/session"),
            None,
        ),
        (
            "POST",
            RECORDS.to_owned(),
            Some(batch(vec![record(
                SANDBOX,
                "api.example",
                Verdict::Allow,
                Channel::Connect,
            )])),
        ),
    ]
}

async fn status_on_every_route(
    sandbox: &wrapt_http::HttpApp,
    token: &str,
    sandbox_id: &str,
) -> Vec<(String, u16)> {
    let mut out = Vec::new();
    for (method, path, body) in egress_routes(sandbox_id) {
        let res = send(
            sandbox,
            request(method, &path, Some(token), Some(&key()), body.as_ref()),
            None,
        )
        .await;
        out.push((format!("{method} {path}"), res.status().as_u16()));
    }
    out
}

#[tokio::test]
async fn an_unlisted_sandbox_admin_account_is_refused_on_every_egress_route() {
    let dirs = vec![FakeDirectory::with(vec![entry(SANDBOX)])];
    let t = app_with(dirs.clone(), &[]).await;
    let listed = service_account(&t, "egress-tier", &["sandbox:admin"]).await;
    let gateway = service_account(&t, "console-gateway", &["sandbox:admin"]).await;
    let t = rebuilt(t, &dirs, &[], |cfg| {
        cfg.sandbox.egress_accounts = vec![listed.id];
        cfg.console.gateway_accounts = vec![gateway.id];
    })
    .await;
    // Created after the app was built, never listed anywhere.
    let fresh = service_token(&t, "another-admin", &["sandbox:admin"]).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    // A live grant: before the fix the session route minted its agent token for any admin account.
    let _ = mcp::agent(&t, TOM, SANDBOX).await;

    // The listed account passes (the records batch is checked last: it writes).
    let listed_statuses = status_on_every_route(&sandbox, &listed.token, SANDBOX).await;
    assert_eq!(
        listed_statuses.iter().map(|s| s.1).collect::<Vec<_>>(),
        [200, 200, 204],
        "{listed_statuses:?}"
    );
    let written = egress_rows(&t).await.len();

    for (who, token) in [
        ("gateway", gateway.token.as_str()),
        ("fresh admin", fresh.as_str()),
    ] {
        for sandbox_id in [SANDBOX, "sb-fictional-never"] {
            let statuses = status_on_every_route(&sandbox, token, sandbox_id).await;
            for (route, status) in statuses {
                assert_eq!(status, 403, "{who}: {route}");
            }
        }
    }
    assert_eq!(
        egress_rows(&t).await.len(),
        written,
        "a refused caller writes no audit row"
    );
}

#[tokio::test]
async fn an_empty_egress_list_refuses_everyone() {
    let t = app_with(vec![FakeDirectory::with(vec![entry(SANDBOX)])], &[]).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let token = egress_token(&t).await;
    let _ = mcp::agent(&t, TOM, SANDBOX).await;
    for (route, status) in status_on_every_route(&sandbox, &token, SANDBOX).await {
        assert_eq!(status, 403, "{route}");
    }
    assert!(egress_rows(&t).await.is_empty());
}

#[tokio::test]
async fn a_listed_account_without_sandbox_admin_is_refused() {
    let dirs = vec![FakeDirectory::with(vec![entry(SANDBOX)])];
    let t = app_with(dirs.clone(), &[]).await;
    let weak = service_account(&t, "egress-tier", &["tasks:read"]).await;
    let t = rebuilt(t, &dirs, &[], |cfg| {
        cfg.sandbox.egress_accounts = vec![weak.id];
    })
    .await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let _ = mcp::agent(&t, TOM, SANDBOX).await;
    for (route, status) in status_on_every_route(&sandbox, &weak.token, SANDBOX).await {
        assert_eq!(status, 403, "{route}");
    }
    assert!(egress_rows(&t).await.is_empty());
}

#[tokio::test]
async fn a_revoked_listed_account_is_refused() {
    let dirs = vec![FakeDirectory::with(vec![entry(SANDBOX)])];
    let t = app_with(dirs.clone(), &[]).await;
    let account = service_account(&t, "egress-tier", &["sandbox:admin"]).await;
    let t = rebuilt(t, &dirs, &[], |cfg| {
        cfg.sandbox.egress_accounts = vec![account.id];
    })
    .await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let _ = mcp::agent(&t, TOM, SANDBOX).await;
    let before = status_on_every_route(&sandbox, &account.token, SANDBOX).await;
    assert_eq!(
        before.iter().map(|s| s.1).collect::<Vec<_>>(),
        [200, 200, 204],
        "{before:?}"
    );
    wrapt_app::cli::run_service_accounts(&t.app, ServiceAccountsCommand::Revoke { id: account.id })
        .await
        .unwrap();
    for (route, status) in status_on_every_route(&sandbox, &account.token, SANDBOX).await {
        assert_eq!(status, 401, "{route}");
    }
}

// ------------------------------------------------------------------------ the command line

#[tokio::test]
async fn service_accounts_create_list_and_revoke_through_the_command_line() {
    let t = app_with(vec![], &[]).await;
    let out = wrapt_app::cli::run_service_accounts(
        &t.app,
        ServiceAccountsCommand::Create {
            name: "egress-tier".to_owned(),
            scope: vec!["sandbox:admin".to_owned()],
            expires_in_days: None,
        },
    )
    .await
    .unwrap();
    let text = out.join("\n");
    // The token is printed once.
    let token = out
        .iter()
        .find_map(|l| l.strip_prefix("token: "))
        .expect("a token line")
        .to_owned();
    assert!(wrapt_identity::service_account_token_is_well_formed(&token));
    let id: Uuid = out
        .iter()
        .find_map(|l| l.strip_prefix("id: "))
        .expect("an id line")
        .parse()
        .unwrap();
    assert!(text.contains("shown once"));

    let listed = wrapt_app::cli::run_service_accounts(&t.app, ServiceAccountsCommand::List)
        .await
        .unwrap()
        .join("\n");
    assert!(listed.contains("egress-tier") && listed.contains(&id.to_string()));
    assert!(listed.contains("sandbox:admin"));
    assert!(!listed.contains(&token) && !listed.contains("hrn_sat_"));

    // The printed token works on the internal API once the egress tier lists the account.
    let t = rebuilt(t, &[], &[], |cfg| cfg.sandbox.egress_accounts = vec![id]).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let res = send(
        &sandbox,
        request(
            "GET",
            "/api/internal/sandbox/egress",
            Some(&token),
            None,
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 200);

    wrapt_app::cli::run_service_accounts(&t.app, ServiceAccountsCommand::Revoke { id })
        .await
        .unwrap();
    let listed = wrapt_app::cli::run_service_accounts(&t.app, ServiceAccountsCommand::List)
        .await
        .unwrap()
        .join("\n");
    assert!(!listed.contains(&id.to_string()));
    let res = send(
        &sandbox,
        request(
            "GET",
            "/api/internal/sandbox/egress",
            Some(&token),
            None,
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 401);

    // Both changes are in the security audit log, without the secret.
    let audit: Vec<(String, Value, Value)> = sqlx::query_as(
        "SELECT action, details, actor FROM audit.entry WHERE action LIKE 'service_account.%' \
         ORDER BY occurred_at, id",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    let actions: Vec<&str> = audit.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(
        actions,
        ["service_account.created", "service_account.revoked"]
    );
    assert_eq!(audit[0].1["account_id"], id.to_string());
    assert_eq!(audit[0].1["scopes"], json!(["sandbox:admin"]));
    assert_eq!(audit[1].1["account_id"], id.to_string());
    assert_eq!(audit[0].2["type"], "system");
    assert!(!serde_json::to_string(&audit).unwrap().contains(&token));

    // A bad scope or an unknown id is an error, with no secret in it.
    let e = wrapt_app::cli::run_service_accounts(
        &t.app,
        ServiceAccountsCommand::Create {
            name: "x".to_owned(),
            scope: vec!["not-a-scope".to_owned()],
            expires_in_days: None,
        },
    )
    .await
    .unwrap_err();
    assert!(e.contains("not-a-scope"), "{e}");
    let e = wrapt_app::cli::run_service_accounts(
        &t.app,
        ServiceAccountsCommand::Revoke { id: Uuid::now_v7() },
    )
    .await
    .unwrap_err();
    assert!(!e.contains(&token));
}
