//! OV4h end to end: the repositories the GitHub App installation covers are listed for the setup
//! admin, bound to a project with the connection named, and a thread of that project asks GitHub
//! for a token for exactly that repository with the unchanged thread permissions. Without a GitHub
//! connection the allow-list behaves as before. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::integrations::{Api, Github, borrowed, master_key};
use support::{TestApp, body_json, send};
use wrapt_core::Ctx;
use wrapt_core::principal::Scope;
use wrapt_db::Tx;
use wrapt_identity::CreateServiceAccount;
use wrapt_jobs::JobDraft;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

const HOST: &str = "localhost:5173";
const SANDBOX_LISTEN: &str = "127.0.0.1:18088";
const AVAILABLE: &str = "/api/v1/threads/repos/available";
const AVAILABLE_T: &str = "/api/v1/threads/repos/available";

/// Threads on for everyone, with an enabled runner profile (as `threads_github.rs`).
async fn enable(t: &TestApp) {
    sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ('threads.enabled', $1, 1, $2, now()) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value")
        .bind(json!({"all": true, "groups": [], "users": [], "percentage": 0}))
        .bind(json!({"type": "user", "user_id": wrapt_identity::SYSTEM_USER_ID}))
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app.platform.settings.load().await.unwrap();
    sqlx::query(
        "WITH b AS (INSERT INTO threads.runner_binding (profile, account) VALUES ('default', 'control-plane') ON CONFLICT DO NOTHING), p AS (INSERT INTO threads.runner_profile (name, kind, enabled, implicit, backend_identity) VALUES ('default', 'k8s', true, true, 'k8s:test/default') ON CONFLICT DO NOTHING) INSERT INTO threads.runner_lease (profile, owner_id, epoch, fenced, expires_at, renewed_at) VALUES ('default', 'legacy:control-plane', 1, false, now() + interval '10 years', now()) ON CONFLICT DO NOTHING",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    // A Claude account: a thread for a person with none is refused (OS5b-1).
    support::claude_account(t).await;
}

/// An app with the fake GitHub App connected (or none) and `repos` as `[threads] repos`.
async fn api(github: Option<&Github>, repos: Option<&str>) -> Api {
    let settings = github
        .map(|g| g.settings(&master_key()))
        .unwrap_or_default();
    let mut all = borrowed(&settings);
    all.push(("WRAPT__SERVER__SANDBOX_LISTEN", SANDBOX_LISTEN));
    all.push(("WRAPT__THREADS__CONTROL_PLANE_ACCOUNTS", "control-plane"));
    if let Some(repos) = repos {
        all.push(("WRAPT__THREADS__REPOS", repos));
    }
    let api = Api::new(&all).await;
    enable(&api.t).await;
    let sys = Ctx::system("test", api.t.clock.clone());
    api.t
        .app
        .platform
        .integrations
        .ensure_configured(&sys)
        .await
        .unwrap();
    api
}

async fn bind(api: &Api, repo: &str, connection: Option<&Value>, status: u16) -> Value {
    let mut body = json!({"kind": "github_repo", "external_id": repo,
                          "config": {"base_branch": "main"}});
    if let Some(c) = connection {
        body["connection_id"] = c.clone();
    }
    api.check(
        Some(&api.maya),
        "POST",
        "/api/v1/projects/{slug}/resources",
        "/api/v1/projects/default/resources",
        Some(&body),
        status,
    )
    .await
}

/// Starts a thread in the default project and returns the control plane's token.
async fn start_thread(api: &Api) -> String {
    api.check(
        Some(&api.maya),
        "POST",
        "/api/v1/threads",
        "/api/v1/threads",
        Some(&json!({"goal": "Fix the widget", "project": "default"})),
        201,
    )
    .await;
    let t = &api.t;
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
    let sys = Ctx::system("test", t.clock.clone());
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
    p.identity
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
        .token
}

async fn credentials(t: &TestApp, account: &str) -> Value {
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let req = Request::builder()
        .method("GET")
        .uri("/api/internal/sandbox/th-1/credentials?generation=1")
        .header(header::HOST, HOST)
        .header(header::AUTHORIZATION, format!("Bearer {account}"))
        .body(Body::empty())
        .unwrap();
    let res = send(&sandbox, req, None).await;
    assert_eq!(res.status(), 200);
    body_json(res).await
}

/// The bodies of the repository-scoped token requests the fake GitHub has seen.
async fn thread_mints(github: &Github) -> Vec<Value> {
    github
        .server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.method.as_str() == "POST" && r.url.path().ends_with("/access_tokens"))
        .map(|r| serde_json::from_slice::<Value>(&r.body).unwrap_or(Value::Null))
        .filter(|b| b["permissions"]["contents"] == "write")
        .collect()
}

#[tokio::test]
async fn an_installation_repository_is_listed_bound_and_gets_a_token_for_exactly_it() {
    let github = Github::start().await;
    // No allow-list: the installation is the only source.
    let api = api(Some(&github), None).await;

    let page = api
        .check(Some(&api.maya), "GET", AVAILABLE_T, AVAILABLE, None, 200)
        .await;
    assert_eq!(page["source"], "github", "{page}");
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{page}");
    let repo = &items[0];
    assert_eq!(repo["repo"], "acme-example/api");
    assert_eq!(repo["private"], true);
    assert_eq!(repo["default_branch"], "main");
    let connection = repo["connection_id"].clone();
    assert!(connection.is_string(), "{repo}");

    // Members cannot list it.
    let (status, _, _) = api.call(Some(&api.tom), "GET", AVAILABLE, None).await;
    assert_eq!(status, 403);

    // Bind it with the connection named; the stored binding keeps both.
    bind(&api, "acme-example/api", Some(&connection), 201).await;
    let list = api
        .check(
            Some(&api.maya),
            "GET",
            "/api/v1/projects/{slug}/resources",
            "/api/v1/projects/default/resources",
            None,
            200,
        )
        .await;
    let bound = &list["items"][0];
    assert_eq!(bound["external_id"], "acme-example/api", "{list}");
    assert_eq!(bound["connection_id"], connection, "{list}");
    assert_eq!(bound["config"]["base_branch"], "main", "{list}");
    let again = api
        .check(
            Some(&api.maya),
            "GET",
            AVAILABLE_T,
            "/api/v1/threads/repos/available?project=default",
            None,
            200,
        )
        .await;
    assert_eq!(again["items"][0]["bound"], true, "{again}");

    // A thread of the project: the repository step asks for a token for exactly that repository
    // with the unchanged thread permissions.
    let account = start_thread(&api).await;
    let got = credentials(&api.t, &account).await;
    assert_eq!(got["github"]["repositories"], json!(["acme-example/api"]));
    assert_eq!(got["github_denied"], json!([]));
    let mints = thread_mints(&github).await;
    assert_eq!(mints.len(), 1, "{mints:?}");
    assert_eq!(mints[0]["repositories"], json!(["api"]));
    assert_eq!(
        mints[0]["permissions"],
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
async fn without_a_github_connection_the_allow_list_behaves_as_before() {
    let api = api(None, Some("acme-example/api,acme-example/other")).await;

    let page = api
        .check(Some(&api.maya), "GET", AVAILABLE_T, AVAILABLE, None, 200)
        .await;
    assert_eq!(page["source"], "allow_list", "{page}");
    let names: Vec<&str> = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["repo"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["acme-example/api", "acme-example/other"]);
    assert!(page["items"][0]["connection_id"].is_null(), "{page}");

    // The old route lists the same names.
    let old = api
        .check(
            Some(&api.maya),
            "GET",
            "/api/v1/threads/repos",
            "/api/v1/threads/repos",
            None,
            200,
        )
        .await;
    assert_eq!(old.as_array().map_or(2, Vec::len), 2, "{old}");

    // An allow-listed repository starts a thread; one that is not listed (and no installation
    // covers) is refused when the thread is created.
    bind(&api, "unlisted-example/repo", None, 201).await;
    let (status, _, body) = api
        .call(
            Some(&api.maya),
            "POST",
            "/api/v1/threads",
            Some(&json!({"goal": "Fix the widget", "project": "default"})),
        )
        .await;
    assert_eq!(status, 422, "{body}");
    assert!(body.to_string().contains("no longer allowed"), "{body}");
}
