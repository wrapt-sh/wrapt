//! GitHub links for tasks through the composed app (WK3 G4, ADR-0035, plan D1, D6, D11): a
//! signed `pull_request` delivery on SV3's hooks listener links the task by its key and moves it
//! to In review; the merge moves it to Done; a pull request a thread links reaches the task
//! through `threads.pr.linked`. GitHub is a local fake (SV3's test support); nothing leaves the
//! machine. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;
use crate::tasks_form::{self, Tasks};

use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use serde_json::{Value, json};
use sqlx::Row as _;
use support::integrations::{
    Api, Github, WEBHOOK_SECRET, borrowed, master_key, pull_request, sign,
};
use support::realtime::{free_addr, serving_app};
use support::spec::Spec;
use support::{TestApp, raw};
use wiremock::matchers::{body_string_contains, header as header_is, method, path};
use wiremock::{Mock, Request, Respond, ResponseTemplate};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

const REPO: &str = "acme-example/api";

/// A pull request the fake serves, changed by the test between deliveries.
#[derive(Clone)]
struct Served(Arc<Mutex<Value>>);

impl Respond for Served {
    fn respond(&self, _: &Request) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(self.0.lock().unwrap().clone())
    }
}

/// Makes the fake serve `number` as `served`, ahead of the fixture's own pull request 7.
async fn serve(github: &Github, number: u64, first: Value) -> Served {
    let served = Served(Arc::new(Mutex::new(first)));
    Mock::given(method("GET"))
        .and(path(format!("/repos/{REPO}/pulls/{number}")))
        .respond_with(served.clone())
        .with_priority(1)
        .mount(&github.server)
        .await;
    served
}

/// The server with `settings` and Tasks in it.
async fn server(settings: &[(String, String)]) -> (Api, Tasks) {
    let test = tasks_form::database().await;
    support::grant_platform_roles(&test).await;
    let config = support::config(&test, &borrowed(settings));
    let t = Box::pin(support::realtime::app_from_config(test, config, true)).await;
    let tasks = Tasks::start(&t).await;
    let mut api = Api::from_app(t).await;
    api.spec = Spec::new(&tasks.document(&api.t));
    (api, tasks)
}

async fn drain(t: &TestApp, tasks: &Tasks) {
    // Jobs and events feed each other (a delivery is a job, its outbox event a consumer's
    // work): drain until a round finds nothing.
    for _ in 0..4 {
        drain_until_idle(
            &t.app.jobs,
            t.test.db(),
            DrainOptions::new().with_clock(t.clock.clone()),
        )
        .await
        .unwrap();
        tasks.drain(t).await;
    }
}

async fn enable(t: &TestApp) {
    for key in ["threads.enabled", "tasks.enabled"] {
        sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ($1, $2, 1, $3, now()) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value")
            .bind(key)
            .bind(json!({"all": true, "groups": [], "users": [], "percentage": 0}))
            .bind(json!({"type": "user", "user_id": wrapt_identity::SYSTEM_USER_ID}))
            .execute(t.test.admin())
            .await
            .unwrap();
    }
    t.app.platform.settings.load().await.unwrap();
    // The control plane's announce (OS4b): threads need an enabled runner profile.
    sqlx::query("WITH b AS (INSERT INTO threads.runner_binding (profile, account) VALUES ('default', 'control-plane') ON CONFLICT DO NOTHING), p AS (INSERT INTO threads.runner_profile (name, kind, enabled, implicit, backend_identity) VALUES ('default', 'k8s', true, true, 'k8s:test/default') ON CONFLICT DO NOTHING) INSERT INTO threads.runner_lease (profile, owner_id, epoch, fenced, expires_at, renewed_at) VALUES ('default', 'legacy:control-plane', 1, false, now() + interval '10 years', now()) ON CONFLICT DO NOTHING")
        .execute(t.test.admin())
        .await
        .unwrap();
}

async fn github_token(t: &TestApp) -> String {
    for _ in 0..200 {
        let row = sqlx::query(
            "SELECT webhook_token FROM integrations.connection \
             WHERE provider = 'github' AND status = 'active'",
        )
        .fetch_optional(t.test.admin())
        .await
        .unwrap();
        if let Some(row) = row {
            return row.get("webhook_token");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the configured GitHub connection was never ensured");
}

fn event(action: &str, number: u64) -> String {
    json!({
        "action": action,
        "number": number,
        "pull_request": {"number": number, "title": "STALE TITLE FROM THE PAYLOAD"},
        "repository": {"id": 11, "full_name": REPO},
        "installation": {"id": 9001},
        "sender": {"login": "maya-example"},
    })
    .to_string()
}

async fn deliver(hooks: std::net::SocketAddr, token: &str, id: &str, body: &str) -> u16 {
    raw(
        hooks,
        "POST",
        &format!("/v1/github/{token}"),
        &[
            ("Content-Type", "application/json"),
            ("X-GitHub-Event", "pull_request"),
            ("X-GitHub-Delivery", id),
            ("X-Hub-Signature-256", &sign(WEBHOOK_SECRET, body)),
        ],
        body,
    )
    .await
    .status
}

async fn status_of(api: &Api, key: &str) -> String {
    let task = api
        .check(
            Some(&api.maya),
            "GET",
            "/api/v1/tasks/{key}",
            &format!("/api/v1/tasks/{key}"),
            None,
            200,
        )
        .await;
    task["status"]["name"]
        .as_str()
        .or_else(|| task["status"].as_str())
        .unwrap_or_else(|| panic!("no status: {task}"))
        .to_owned()
}

async fn code_links(api: &Api, key: &str) -> Vec<Value> {
    api.check(
        Some(&api.maya),
        "GET",
        "/api/v1/tasks/{key}/code-links",
        &format!("/api/v1/tasks/{key}/code-links"),
        None,
        200,
    )
    .await
    .as_array()
    .unwrap()
    .clone()
}

async fn new_task(api: &Api, title: &str) -> String {
    let made = api
        .check(
            Some(&api.maya),
            "POST",
            "/api/v1/tasks",
            "/api/v1/tasks",
            Some(&json!({"title": title})),
            201,
        )
        .await;
    made["key"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn a_pull_request_delivery_links_the_task_moves_it_to_in_review_and_the_merge_to_done() {
    let github = Github::start().await;
    let (listen, hooks) = (free_addr(), free_addr());
    let mut settings = github.settings(&master_key());
    settings.push(("WRAPT__SERVER__LISTEN".to_owned(), listen.to_string()));
    settings.push(("WRAPT__SERVER__HOOKS_LISTEN".to_owned(), hooks.to_string()));
    let (api, tasks) = server(&settings).await;
    let t = &api.t;
    let key = new_task(&api, "Widget rollout").await;
    assert_eq!(status_of(&api, &key).await, "todo");

    let mut fixture = pull_request(8, "2026-10-27T09:00:00Z");
    fixture["title"] = json!(format!("{key}: add the widget"));
    fixture["body"] = json!("No other references.");
    let served = serve(&github, 8, fixture.clone()).await;

    serving_app(&t.app, listen, false, Duration::from_millis(50), |_| async {
        let token = github_token(t).await;
        assert_eq!(deliver(hooks, &token, "dlv-open", &event("opened", 8)).await, 202);
        drain(t, &tasks).await;
        assert_eq!(status_of(&api, &key).await, "in_review");
        let links = code_links(&api, &key).await;
        assert_eq!(links.len(), 1, "{links:?}");
        let link = &links[0];
        assert_eq!(link["kind"], "pr");
        assert_eq!(link["repository"]["full_name"], REPO, "{link}");
        assert_eq!(link["number"], 8);
        assert_eq!(link["state"], "open");
        assert_eq!(link["closing"], true);
        assert_eq!(link["source"], "title");
        let entries: Vec<(String, Value)> = sqlx::query_as(
            "SELECT summary, actor FROM events.activity WHERE subject_ref = $1 ORDER BY occurred_at, id",
        )
        .bind(&key)
        .fetch_all(t.test.admin())
        .await
        .unwrap();
        let moved = entries
            .iter()
            .find(|(s, _)| s.contains("PR #8"))
            .unwrap_or_else(|| panic!("no activity names the PR: {entries:?}"));
        assert!(moved.0.contains(REPO), "{moved:?}");
        assert!(
            moved.1.to_string().contains("github"),
            "the actor is the integration: {moved:?}"
        );

        // The merge: the provider now says so.
        let mut merged = fixture.clone();
        merged["state"] = json!("closed");
        merged["merged"] = json!(true);
        merged["merged_at"] = json!("2026-10-27T10:00:00Z");
        merged["closed_at"] = json!("2026-10-27T10:00:00Z");
        merged["updated_at"] = json!("2026-10-27T10:00:00Z");
        *served.0.lock().unwrap() = merged;
        assert_eq!(deliver(hooks, &token, "dlv-close", &event("closed", 8)).await, 202);
        drain(t, &tasks).await;
        assert_eq!(status_of(&api, &key).await, "done");
        let links = code_links(&api, &key).await;
        assert_eq!(links[0]["state"], "merged", "{links:?}");
        assert!(links[0]["merged_at"].is_string());
    })
    .await;
}

#[tokio::test]
async fn a_pull_request_a_thread_links_becomes_a_thread_code_link_of_its_task() {
    let github = Github::start().await;
    let seat_key =
        base64::engine::general_purpose::STANDARD.encode(b"fictional-e2e-seat-key-32-bytes!");
    let mut settings = github.settings(&master_key());
    for (k, v) in [
        ("WRAPT__THREADS__SEAT_KEY", seat_key.as_str()),
        ("WRAPT__THREADS__REPOS", REPO),
    ] {
        settings.push((k.to_owned(), v.to_owned()));
    }
    let (api, tasks) = server(&settings).await;
    let t = &api.t;
    enable(t).await;
    // No server runs here, so connect the configured installation as startup would.
    let cx = wrapt_core::Ctx::system("test", t.clock.clone());
    let report = t
        .app
        .platform
        .integrations
        .ensure_configured(&cx)
        .await
        .unwrap();
    assert_eq!(report.connected, ["github"], "{report:?}");
    let key = new_task(&api, "Pilot rollout plan").await;
    let maya = Some(&api.maya);

    let bucket = api
        .check(
            maya,
            "POST",
            "/api/v1/threads/pool/buckets",
            "/api/v1/threads/pool/buckets",
            Some(
                &json!({"label": "claude-seat-maya", "provider": "anthropic",
                         "sharing": "personal", "holder_id": support::MAYA.to_string(),
                         "plan": "Claude Max"}),
            ),
            201,
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let uri = format!("/api/v1/threads/pool/buckets/{bucket}/credential");
    api.check(
        maya,
        "POST",
        "/api/v1/threads/pool/buckets/{id}/credential",
        &uri,
        Some(&json!({"credential_type": "claude_oauth_token",
                     "secret": "sk-ant-oat01-fictional-secret-WK300001"})),
        200,
    )
    .await;
    api.check(
        maya,
        "POST",
        "/api/v1/projects/{slug}/resources",
        "/api/v1/projects/default/resources",
        Some(&json!({"kind": "github_repo", "external_id": REPO,
                     "config": {"base_branch": "main"}})),
        201,
    )
    .await;
    let project = "default".to_owned();
    let thread = api
        .check(
            maya,
            "POST",
            "/api/v1/threads",
            "/api/v1/threads",
            Some(&json!({"task": key, "project": project})),
            201,
        )
        .await["key"]
        .as_str()
        .unwrap()
        .to_owned();
    drain(t, &tasks).await;
    assert!(code_links(&api, &key).await.is_empty());

    api.check(
        maya,
        "POST",
        "/api/v1/threads/{key}/prs",
        &format!("/api/v1/threads/{thread}/prs"),
        Some(&json!({"repo": REPO, "number": 7,
                     "url": "https://github.example/acme-example/api/pull/7",
                     "head_branch": "feature-x"})),
        201,
    )
    .await;
    drain(t, &tasks).await;
    let links = code_links(&api, &key).await;
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(links[0]["number"], 7);
    assert_eq!(links[0]["repository"]["full_name"], REPO);
    assert_eq!(links[0]["source"], "thread");
    assert_eq!(links[0]["closing"], true);
}

/// Connects `maya-example`'s GitHub login to Maya through the real `github_user` connector
/// (OAuth against the fake), as the Shell onboarding step does.
async fn connect_maya_github(api: &Api, github: &Github) {
    const CLIENT_ID: &str = "Iv1.example-client";
    Mock::given(method("POST"))
        .and(path("/login/oauth/access_token"))
        .and(body_string_contains("code=code-maya"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"access_token": "ghu_maya", "token_type": "bearer", "scope": ""}),
        ))
        .mount(&github.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/user"))
        .and(header_is("authorization", "Bearer ghu_maya"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"id": 4242, "login": "Maya-Example"})),
        )
        .mount(&github.server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(format!("/applications/{CLIENT_ID}/token")))
        .respond_with(ResponseTemplate::new(204))
        .mount(&github.server)
        .await;
    let connect = "/api/v1/integrations/connections:connect";
    let started = api
        .check(
            Some(&api.maya),
            "POST",
            connect,
            connect,
            Some(&json!({"provider": "github_user", "scope_kind": "user"})),
            202,
        )
        .await;
    let authorize = url::Url::parse(started["authorize_url"].as_str().unwrap()).unwrap();
    let q: std::collections::BTreeMap<_, _> = authorize.query_pairs().into_owned().collect();
    let redirect = url::Url::parse(&q["redirect_uri"]).unwrap();
    let callback = format!(
        "{}?code=code-maya&state={}",
        redirect.path(),
        url::form_urlencoded::byte_serialize(q["state"].as_bytes()).collect::<String>()
    );
    let req = axum::http::Request::builder()
        .method("GET")
        .uri(callback)
        .header(axum::http::header::COOKIE, &api.maya.cookie)
        .body(axum::body::Body::empty())
        .unwrap();
    let res = support::send(&api.app, req, None).await;
    assert_eq!(res.status().as_u16(), 303);
}

#[tokio::test]
async fn a_persons_own_github_connection_attributes_the_pull_request_without_an_admin_mapping() {
    let github = Github::start().await;
    let (listen, hooks) = (free_addr(), free_addr());
    let mut settings = github.settings(&master_key());
    settings.push(("WRAPT__SERVER__LISTEN".to_owned(), listen.to_string()));
    settings.push(("WRAPT__SERVER__HOOKS_LISTEN".to_owned(), hooks.to_string()));
    for (k, v) in [
        ("CLIENT_ID", "Iv1.example-client".to_owned()),
        ("CLIENT_SECRET", "client-secret-example".to_owned()),
        ("OAUTH_BASE_URL", github.server.uri()),
    ] {
        settings.push((format!("WRAPT__INTEGRATIONS__GITHUB__{k}"), v));
    }
    let (api, tasks) = server(&settings).await;
    let t = &api.t;
    connect_maya_github(&api, &github).await;
    let key = new_task(&api, "Widget rollout").await;
    let mut fixture = pull_request(8, "2026-10-27T09:00:00Z");
    fixture["title"] = json!(format!("{key}: add the widget"));
    fixture["body"] = json!("No other references.");
    fixture["user"] = json!({"login": "maya-example", "id": 4242});
    serve(&github, 8, fixture).await;

    serving_app(
        &t.app,
        listen,
        false,
        Duration::from_millis(50),
        |_| async {
            let token = github_token(t).await;
            assert_eq!(
                deliver(hooks, &token, "dlv-own", &event("opened", 8)).await,
                202
            );
            drain(t, &tasks).await;
            // No tasks.github.people setting exists: the actor comes from Maya's own connection.
            let actors: Vec<Value> = sqlx::query_scalar(
            "SELECT actor FROM events.activity WHERE subject_ref = $1 AND summary LIKE '%PR #8%'",
        )
        .bind(&key)
        .fetch_all(t.test.admin())
        .await
        .unwrap();
            assert!(!actors.is_empty());
            for actor in &actors {
                assert_eq!(
                    actor["user_id"],
                    json!(support::MAYA.to_string()),
                    "{actor}"
                );
                assert_eq!(actor["integration"], "github");
            }
            let links = code_links(&api, &key).await;
            let person = &links[0]["author"]["user"];
            assert_eq!(person["id"], json!(support::MAYA.to_string()), "{links:?}");
            assert!(person["name"].as_str().is_some_and(|n| !n.is_empty()));
        },
    )
    .await;
}
