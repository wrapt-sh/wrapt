//! The internal credentials route with a GitHub App (SV3 G6, D20): the thread's repositories are
//! sent to GitHub with exactly the thread permissions, the answer carries a one-hour token for
//! what the installation covers and lists what it does not; without an App `github` is `null`.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::integrations::{Github, INSTALLATION, borrowed, master_key};
use support::mcp;
use support::{
    MAYA, TestApp, body_json, build_on, config, grant_platform_roles, http_app,
    load_fixture_people, send,
};
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, ResponseTemplate};
use wrapt_core::Ctx;
use wrapt_core::principal::Scope;
use wrapt_db::Tx;
use wrapt_identity::CreateServiceAccount;
use wrapt_jobs::JobDraft;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

const HOST: &str = "localhost:5173";
const SANDBOX_LISTEN: &str = "127.0.0.1:18087";
const TOKEN: &str = "ghs_fictional_thread_token";

async fn enable(t: &TestApp) {
    sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ('threads.enabled', $1, 1, $2, now()) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value")
        .bind(json!({"all": true, "groups": [], "users": [], "percentage": 0}))
        .bind(json!({"type": "user", "user_id": wrapt_identity::SYSTEM_USER_ID}))
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app.platform.settings.load().await.unwrap();
    // The control plane's announce (OS4b): threads need an enabled runner profile.
    sqlx::query(
        "WITH b AS (INSERT INTO threads.runner_binding (profile, account) VALUES ('default', 'control-plane') ON CONFLICT DO NOTHING), p AS (INSERT INTO threads.runner_profile (name, kind, enabled, implicit, backend_identity) VALUES ('default', 'k8s', true, true, 'k8s:test/default') ON CONFLICT DO NOTHING) INSERT INTO threads.runner_lease (profile, owner_id, epoch, fenced, expires_at, renewed_at) VALUES ('default', 'legacy:control-plane', 1, false, now() + interval '10 years', now()) ON CONFLICT DO NOTHING",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    // A Claude account: a thread for a person with none is refused (OS5b-1).
    support::claude_account(t).await;
}

fn request(method: &str, path: &str, token: &str, body: Option<Value>) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, HOST)
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    if method != "GET" {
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

/// An app whose threads may use `acme-example/api` and `acme-example/other`, with a thread TH-1
/// on both, a live agent grant and a control-plane account; returns the app and its token.
async fn app_with_thread(settings: &[(&str, &str)]) -> (TestApp, String) {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let mut all = vec![
        ("WRAPT__SERVER__SANDBOX_LISTEN", SANDBOX_LISTEN),
        ("WRAPT__THREADS__CONTROL_PLANE_ACCOUNTS", "control-plane"),
        (
            "WRAPT__THREADS__REPOS",
            "acme-example/api,acme-example/other",
        ),
    ];
    all.extend_from_slice(settings);
    let cfg = config(&test, &all);
    let t = build_on(test, cfg, wrapt_app::ProcessRole::Server, vec![]).await;
    load_fixture_people(&t).await;
    enable(&t).await;
    let sys = Ctx::system("test", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(&t.app.platform.db, &sys)
        .await
        .unwrap();
    t.app
        .jobs
        .sync(&t.app.platform.db, &sys, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    t.app
        .platform
        .integrations
        .ensure_configured(&sys)
        .await
        .unwrap();
    let app = http_app(&t);
    let pat = mcp::pat(&t, MAYA).await;
    // A thread's repositories come from its project's bindings (ADR-0112): the first project
    // binds both repositories (through the registry, as the system), and Maya starts TH-1 in it.
    let project = "default";
    for repo in ["acme-example/api", "acme-example/other"] {
        wrapt_projects_api::ResourceBindings::bind_idempotent(
            &t.app.platform.projects,
            &sys,
            wrapt_projects_api::ProjectId::from_uuid(wrapt_projects_api::DEFAULT_PROJECT_ID),
            "github_repo",
            repo,
            json!({"base_branch": "main"}),
        )
        .await
        .unwrap();
    }
    let res = send(
        &app,
        request(
            "POST",
            "/api/v1/threads",
            &pat,
            Some(json!({"goal": "Fix the widget", "project": project})),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 201, "{}", support::body_text(res).await);
    let admin = t.test.admin();
    sqlx::query("UPDATE threads.thread SET status = 'provisioning', queue_entered_at = NULL WHERE number = 1")
        .execute(admin)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO threads.sandbox (id, thread_id, desired_state, state, generation, grant_state, grant_intent_at, desired_changed_at)
         SELECT 'th-1', id, 'running', 'pending', 1, 'issuing', '2000-01-01T00:00:00Z', now() FROM threads.thread WHERE number = 1",
    )
    .execute(admin)
    .await
    .unwrap();
    let p = &t.app.platform;
    let mut tx = Tx::begin(&p.db, wrapt_threads::SCHEMA, &sys).await.unwrap();
    t.app
        .jobs
        .enqueue(
            &mut tx,
            JobDraft::new("threads.grants.reconcile", &json!({})),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    drain_until_idle(&t.app.jobs, &p.db, DrainOptions::new())
        .await
        .unwrap();
    let account = p
        .identity
        .service_accounts()
        .create(
            &sys,
            CreateServiceAccount {
                name: "control-plane".to_owned(),
                scopes: vec!["sandbox:admin".parse::<Scope>().unwrap()],
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
        .token;
    (t, account)
}

async fn credentials(t: &TestApp, account: &str) -> Value {
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let res = send(
        &sandbox,
        request(
            "GET",
            "/api/internal/sandbox/th-1/credentials?generation=1",
            account,
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 200);
    body_json(res).await
}

#[tokio::test]
async fn threads_github_credentials_carry_a_one_hour_token_for_the_threads_repositories() {
    let github = Github::start().await;
    // The token expires one hour after the test clock, with a higher priority than the shared
    // mock's fixed answer.
    Mock::given(method("POST"))
        .and(path(format!(
            "/app/installations/{INSTALLATION}/access_tokens"
        )))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "token": TOKEN,
            "expires_at": "2026-10-20T14:06:11Z",
        })))
        .with_priority(1)
        .mount(&github.server)
        .await;
    let settings = github.settings(&master_key());
    let (t, account) = app_with_thread(&borrowed(&settings)).await;
    let got = credentials(&t, &account).await;

    assert!(got["agent"]["token"].as_str().unwrap().len() > 8);
    let gh = &got["github"];
    assert_eq!(gh["token"], TOKEN, "{got}");
    assert_eq!(gh["expires_at"], "2026-10-20T14:06:11Z");
    assert_eq!(
        gh["refresh_after"], "2026-10-20T13:36:11Z",
        "halfway through the hour"
    );
    // The installation covers `api` only; `other` is listed as denied.
    assert_eq!(gh["repositories"], json!(["acme-example/api"]));
    assert_eq!(got["github_denied"], json!(["acme-example/other"]));

    // The mint asked for the covered repository and exactly the thread permissions.
    let mints: Vec<Value> = github
        .server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.method.as_str() == "POST" && r.url.path().ends_with("/access_tokens"))
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect();
    let thread_mint = mints
        .iter()
        .find(|m| m["permissions"]["contents"] == "write")
        .expect("a per-thread mint");
    assert_eq!(thread_mint["repositories"], json!(["api"]));
    assert_eq!(
        thread_mint["permissions"],
        json!({
            "contents": "write",
            "pull_requests": "write",
            "metadata": "read",
            "checks": "read",
            "actions": "read",
        })
    );
}

#[tokio::test]
async fn threads_github_credentials_are_null_without_an_app() {
    let (t, account) = app_with_thread(&[]).await;
    let got = credentials(&t, &account).await;
    assert!(got["agent"]["token"].as_str().unwrap().len() > 8);
    assert!(got.as_object().unwrap().contains_key("github"), "{got}");
    assert!(got["github"].is_null(), "{got}");
    assert_eq!(got["github_denied"], json!([]));
}

// ---- token revocation (threads-token-revocation, ADR-0057 control 6) ----

const EXPIRES: &str = "2026-10-20T14:06:11Z";

/// What the tests change about the fake GitHub while a test runs.
struct Knobs {
    /// The installation's repositories, as the listing answers them.
    listing: Arc<Mutex<Vec<Value>>>,
    /// The status `DELETE /installation/token` answers.
    delete_status: Arc<AtomicU16>,
}

fn listed(id: u64, name: &str, private: bool) -> Value {
    json!({"id": id, "full_name": name, "private": private, "default_branch": "main"})
}

/// A fake GitHub whose installation lists `api` (private) and `other` (public), mints
/// `ghs_fictional_thread_token_<n>` for each thread mint and revokes through `DELETE`.
async fn revoking_github() -> (Github, Knobs) {
    let github = Github::start().await;
    let listing = Arc::new(Mutex::new(vec![
        listed(11, "acme-example/api", true),
        listed(12, "acme-example/other", false),
    ]));
    let delete_status = Arc::new(AtomicU16::new(204));
    let shown = listing.clone();
    Mock::given(method("GET"))
        .and(path("/installation/repositories"))
        .respond_with(move |_: &wiremock::Request| {
            let repos = shown.lock().unwrap().clone();
            ResponseTemplate::new(200)
                .set_body_json(json!({"total_count": repos.len(), "repositories": repos}))
        })
        .with_priority(1)
        .mount(&github.server)
        .await;
    let minted = Arc::new(AtomicUsize::new(0));
    Mock::given(method("POST"))
        .and(path(format!(
            "/app/installations/{INSTALLATION}/access_tokens"
        )))
        .and(body_partial_json(
            json!({"permissions": {"contents": "write"}}),
        ))
        .respond_with(move |req: &wiremock::Request| {
            let n = minted.fetch_add(1, Ordering::SeqCst) + 1;
            let body: Value = serde_json::from_slice(&req.body).unwrap();
            let repos: Vec<Value> = body["repositories"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|r| json!({"full_name": format!("acme-example/{}", r.as_str().unwrap())}))
                .collect();
            ResponseTemplate::new(201).set_body_json(json!({
                "token": format!("ghs_fictional_thread_token_{n}"),
                "expires_at": EXPIRES,
                "permissions": body["permissions"],
                "repositories": repos,
            }))
        })
        .with_priority(1)
        .mount(&github.server)
        .await;
    let status = delete_status.clone();
    Mock::given(method("DELETE"))
        .and(path("/installation/token"))
        .respond_with(move |_: &wiremock::Request| {
            ResponseTemplate::new(status.load(Ordering::SeqCst))
        })
        .with_priority(1)
        .mount(&github.server)
        .await;
    (
        github,
        Knobs {
            listing,
            delete_status,
        },
    )
}

async fn revoking_app() -> (TestApp, String, Github, Knobs) {
    let (github, knobs) = revoking_github().await;
    let settings = github.settings(&master_key());
    let (t, account) = app_with_thread(&borrowed(&settings)).await;
    (t, account, github, knobs)
}

/// The bearer tokens of every `DELETE /installation/token` GitHub saw, in order.
async fn deletes(github: &Github) -> Vec<String> {
    github
        .server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.method.as_str() == "DELETE" && r.url.path() == "/installation/token")
        .map(|r| {
            r.headers["authorization"]
                .to_str()
                .unwrap()
                .trim_start_matches("Bearer ")
                .to_owned()
        })
        .collect()
}

/// The bodies of the per-thread mints GitHub saw, in order.
async fn thread_mints(github: &Github) -> Vec<Value> {
    github
        .server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.method.as_str() == "POST" && r.url.path().ends_with("/access_tokens"))
        .filter_map(|r| serde_json::from_slice::<Value>(&r.body).ok())
        .filter(|b| b["permissions"]["contents"] == "write")
        .collect()
}

async fn listing_reads(github: &Github) -> usize {
    github
        .server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.method.as_str() == "GET" && r.url.path() == "/installation/repositories")
        .count()
}

async fn token_states(t: &TestApp) -> Vec<(bool, String)> {
    sqlx::query_as("SELECT restricted, state FROM integrations.issued_token ORDER BY issued_at, id")
        .fetch_all(t.test.admin())
        .await
        .unwrap()
}

async fn drain(t: &TestApp) {
    drain_until_idle(
        &t.app.jobs,
        &t.app.platform.db,
        DrainOptions::new().with_clock(t.clock.clone()),
    )
    .await
    .unwrap();
}

/// Runs the Threads job through the job runner.
async fn threads_job(t: &TestApp) {
    let sys = Ctx::system("test", t.clock.clone());
    let mut tx = Tx::begin(&t.app.platform.db, wrapt_threads::SCHEMA, &sys)
        .await
        .unwrap();
    t.app
        .jobs
        .enqueue(&mut tx, JobDraft::new("threads.github_tokens", &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    drain(t).await;
}

async fn raise_classes(t: &TestApp) {
    sqlx::query("UPDATE threads.thread SET classes = ARRAY['revenue'] WHERE number = 1")
        .execute(t.test.admin())
        .await
        .unwrap();
}

async fn refreshes(t: &TestApp) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM threads.driver_command WHERE kind = 'refresh_credentials'",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap()
}

fn token_of(got: &Value) -> String {
    got["github"]["token"].as_str().expect("a token").to_owned()
}

#[tokio::test]
async fn a_thread_that_gains_a_class_loses_its_token_and_the_next_one_is_restricted() {
    let (t, account, github, _knobs) = revoking_app().await;
    let first = token_of(&credentials(&t, &account).await);
    assert_eq!(token_states(&t).await, [(false, "live".to_owned())]);
    // Without a gained class nothing is revoked.
    threads_job(&t).await;
    assert!(deletes(&github).await.is_empty());

    raise_classes(&t).await;
    threads_job(&t).await;
    assert_eq!(deletes(&github).await, std::slice::from_ref(&first));
    assert_eq!(token_states(&t).await, [(false, "revoked".to_owned())]);

    let reads = listing_reads(&github).await;
    let got = credentials(&t, &account).await;
    let second = token_of(&got);
    assert_ne!(second, first);
    assert!(
        listing_reads(&github).await > reads,
        "a restricted mint reads visibility fresh"
    );
    let mints = thread_mints(&github).await;
    assert_eq!(mints.len(), 2);
    assert_eq!(mints[0]["repositories"], json!(["api", "other"]));
    assert_eq!(
        mints[1]["repositories"],
        json!(["api"]),
        "only the private repository"
    );
    assert_eq!(got["github"]["repositories"], json!(["acme-example/api"]));
    assert_eq!(
        token_states(&t).await,
        [(false, "revoked".to_owned()), (true, "live".to_owned())]
    );
}

#[tokio::test]
async fn a_repository_that_turns_public_loses_the_restricted_tokens_covering_it() {
    let (t, account, github, knobs) = revoking_app().await;
    // An unrestricted token first, then a restricted one (the Threads job does not run between).
    let unrestricted = token_of(&credentials(&t, &account).await);
    raise_classes(&t).await;
    let restricted = token_of(&credentials(&t, &account).await);
    assert_eq!(
        token_states(&t).await,
        [(false, "live".to_owned()), (true, "live".to_owned())]
    );

    // `api` is public now; the integrations job finds the restricted token covering it.
    *knobs.listing.lock().unwrap() = vec![
        listed(11, "acme-example/api", false),
        listed(12, "acme-example/other", false),
    ];
    t.app
        .platform
        .integrations
        .run_issued_tokens()
        .await
        .unwrap();
    assert_eq!(deletes(&github).await, [restricted]);
    assert_eq!(
        token_states(&t).await,
        [(false, "live".to_owned()), (true, "revoked".to_owned())]
    );
    assert!(!deletes(&github).await.contains(&unrestricted));
}

#[tokio::test]
async fn a_repository_publicized_delivery_revokes_the_restricted_tokens_covering_it() {
    let hooks = support::realtime::free_addr().to_string();
    let (github, _knobs) = revoking_github().await;
    let mut settings = github.settings(&master_key());
    settings.push(("WRAPT__SERVER__HOOKS_LISTEN".to_owned(), hooks));
    let (t, account) = app_with_thread(&borrowed(&settings)).await;
    let unrestricted = token_of(&credentials(&t, &account).await);
    raise_classes(&t).await;
    let restricted = token_of(&credentials(&t, &account).await);

    let webhook_token: String = sqlx::query_scalar(
        "SELECT webhook_token FROM integrations.connection WHERE provider = 'github' AND status = 'active'",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    let body = json!({
        "action": "publicized",
        "repository": {"id": 11, "full_name": "acme-example/api"},
        "installation": {"id": 9001},
        "sender": {"login": "tom-example"},
    })
    .to_string();
    let req = Request::builder()
        .method("POST")
        .uri(format!("/v1/github/{webhook_token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header("X-GitHub-Event", "repository")
        .header("X-GitHub-Delivery", "dlv-publicized")
        .header(
            "X-Hub-Signature-256",
            support::integrations::sign(support::integrations::WEBHOOK_SECRET, &body),
        )
        .body(Body::from(body))
        .unwrap();
    let hooks_app = wrapt_app::http::hooks_app(&t.app).unwrap();
    let res = tower::ServiceExt::oneshot(hooks_app, req).await.unwrap();
    assert_eq!(res.status(), 202);
    drain(&t).await;

    assert_eq!(deletes(&github).await, [restricted]);
    assert_eq!(
        token_states(&t).await,
        [(false, "live".to_owned()), (true, "revoked".to_owned())]
    );
    assert!(!deletes(&github).await.contains(&unrestricted));
}

#[tokio::test]
async fn a_thread_that_ends_loses_its_live_tokens() {
    let (t, account, github, _knobs) = revoking_app().await;
    let token = token_of(&credentials(&t, &account).await);
    sqlx::query("UPDATE threads.thread SET status = 'done' WHERE number = 1")
        .execute(t.test.admin())
        .await
        .unwrap();
    threads_job(&t).await;
    assert_eq!(deletes(&github).await, [token]);
    assert_eq!(token_states(&t).await, [(false, "revoked".to_owned())]);
}

#[tokio::test]
async fn a_failed_revocation_withholds_the_token_and_the_guest_is_told_twice() {
    let (t, account, github, knobs) = revoking_app().await;
    sqlx::query(
        "UPDATE threads.sandbox SET machine = $1 WHERE thread_id IN (SELECT id FROM threads.thread WHERE number = 1)",
    )
    .bind(json!({"capabilities": ["refresh_credentials_v1", "relay_refresh_credentials_v1"]}))
    .execute(t.test.admin())
    .await
    .unwrap();
    knobs.delete_status.store(500, Ordering::SeqCst);

    let first = token_of(&credentials(&t, &account).await);
    raise_classes(&t).await;
    threads_job(&t).await;
    assert_eq!(deletes(&github).await, std::slice::from_ref(&first));
    assert_eq!(token_states(&t).await, [(false, "revoking".to_owned())]);
    assert_eq!(refreshes(&t).await, 1, "the guest is told to refresh");

    // While it is pending no token is delivered and none is minted.
    let got = credentials(&t, &account).await;
    assert!(got["github"].is_null(), "{got}");
    assert_eq!(thread_mints(&github).await.len(), 1);

    // GitHub answers again; the integrations job settles the row once it is due.
    knobs.delete_status.store(204, Ordering::SeqCst);
    t.clock.advance(jiff::SignedDuration::from_mins(5));
    t.app
        .platform
        .integrations
        .run_issued_tokens()
        .await
        .unwrap();
    assert_eq!(token_states(&t).await, [(false, "revoked".to_owned())]);
    assert_eq!(deletes(&github).await, [first.clone(), first.clone()]);
    threads_job(&t).await;
    assert_eq!(refreshes(&t).await, 2);

    let got = credentials(&t, &account).await;
    let second = token_of(&got);
    assert_ne!(second, first);
    assert_eq!(thread_mints(&github).await.len(), 2);
}

#[tokio::test]
async fn no_token_is_stored_or_audited_in_clear() {
    let (t, account, _github, knobs) = revoking_app().await;
    let first = token_of(&credentials(&t, &account).await);
    raise_classes(&t).await;
    knobs.delete_status.store(500, Ordering::SeqCst);
    threads_job(&t).await;
    knobs.delete_status.store(204, Ordering::SeqCst);
    t.clock.advance(jiff::SignedDuration::from_mins(5));
    t.app
        .platform
        .integrations
        .run_issued_tokens()
        .await
        .unwrap();
    let second = token_of(&credentials(&t, &account).await);
    assert_ne!(first, second);

    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT row_to_json(t)::text FROM integrations.issued_token t
         UNION ALL SELECT row_to_json(e)::text FROM audit.entry e",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    assert!(rows.len() > 2, "rows and audit entries exist");
    for row in &rows {
        for token in [&first, &second] {
            assert!(!row.contains(token.as_str()), "a token is in clear: {row}");
        }
    }
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit.entry WHERE action = 'integrations.issued_token.revoked'",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    assert!(
        audited >= 2,
        "the failed and the settled attempt are audited"
    );
}
