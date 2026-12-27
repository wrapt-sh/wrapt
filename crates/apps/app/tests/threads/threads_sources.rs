//! Every installed module is on for a thread's agent (plan threads-ux-v2 D4; it replaced the
//! per-thread data-source toggles of AG6a D8), in the composed app: the thread's agent token
//! reaches Tasks through `wrapt.get`, `links.list` and `search.query`, and the REST API no
//! longer takes a source toggle. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::mcp::{self, call};
use support::{
    MAYA, TestApp, body_json, build_on, config, grant_platform_roles, http_app,
    load_fixture_people, send,
};
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_jobs::JobDraft;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

const HOST: &str = "localhost:5173";
const SANDBOX_HOST: &str = "127.0.0.1:18084";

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
    // A Claude account: a thread for a person with none is refused (OS5b-1).
    support::claude_account(t).await;
}

fn rest(method: &str, path: &str, token: &str, body: Option<Value>) -> Request<Body> {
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

/// `wrapt_get T-1` as the agent: the whole JSON-RPC answer.
async fn tool(
    app: &wrapt_http::HttpApp,
    creds: &mcp::AgentCreds,
    name: &str,
    args: Value,
) -> Value {
    let req = mcp::request(
        SANDBOX_HOST,
        Some(&creds.token),
        Some(&creds.sandbox),
        "tools/call",
        Some(name),
        json!({"name": name, "arguments": args}),
    );
    let _ = call;
    body_json(send(app, req, None).await).await
}

/// The state of the first resolved ref of a `wrapt_get` answer.
fn state_of(body: &Value) -> String {
    body["result"]["structuredContent"]["items"][0]["state"]
        .as_str()
        .unwrap_or("none")
        .to_owned()
}

fn is_error(body: &Value) -> bool {
    body["result"]["isError"] == true || body.get("error").is_some()
}

#[tokio::test]
async fn an_installed_module_is_reachable_through_the_core_tools_and_the_toggle_is_gone() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let cfg = config(
        &test,
        &[("WRAPT__SERVER__SANDBOX_LISTEN", "127.0.0.1:18084")],
    );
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
    let app = http_app(&t);
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let pat = mcp::pat(&t, MAYA).await;

    // A task for the agent to find.
    let res = send(
        &app,
        rest(
            "POST",
            "/api/v1/tasks",
            &pat,
            Some(json!({"title": "Pilot rollout plan"})),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 201, "{}", support::body_text(res).await);
    wrapt_testkit::events::drain(&t.app.platform.events, t.test.db())
        .await
        .unwrap();
    // A thread (it queues: no seat pool in this app), forced into provisioning with an open
    // grant intent, as admission would leave it; the reconcile job issues the grant.
    let res = send(
        &app,
        rest(
            "POST",
            "/api/v1/threads",
            &pat,
            Some(json!({"goal": "Plan the pilot"})),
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
    let cx = Ctx::system("test", t.clock.clone());
    let mut tx = Tx::begin(&p.db, wrapt_threads::SCHEMA, &cx).await.unwrap();
    t.app
        .jobs
        .enqueue(
            &mut tx,
            JobDraft::new("threads.grants.reconcile", &json!({})),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let report = drain_until_idle(&t.app.jobs, &p.db, DrainOptions::new())
        .await
        .unwrap();
    assert_eq!(report.completed, 1);

    let grant = p
        .identity
        .agent_grants()
        .latest_for_sandbox(&cx, "th-1")
        .await
        .expect("the reconcile job issued the grant");
    let token = p
        .identity
        .agent_grants()
        .mint_token(&cx, grant.id)
        .await
        .unwrap();
    let creds = mcp::AgentCreds {
        token: token.token,
        sandbox: "th-1".to_owned(),
        grant_id: grant.id,
    };

    // Tasks is installed: the agent reads the task, finds it by search, lists its links.
    let got = tool(&sandbox, &creds, "wrapt_get", json!({"refs": ["T-1"]})).await;
    assert_eq!(state_of(&got), "active", "{got}");
    let hits = tool(&sandbox, &creds, "search_query", json!({"q": "Pilot"})).await;
    assert!(!is_error(&hits), "{hits}");
    assert!(
        hits.to_string().contains("T-1"),
        "search finds the task: {hits}"
    );
    let links = tool(&sandbox, &creds, "links_list", json!({"ref": "T-1"})).await;
    assert!(!is_error(&links), "{links}");

    // There is no toggle to switch it off: the patch no longer takes `sources` (400), and the
    // grant stays as it was.
    let res = send(
        &app,
        rest(
            "PATCH",
            "/api/v1/threads/TH-1",
            &pat,
            Some(json!({"sources": {"tasks": false}})),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 400, "{}", support::body_text(res).await);
    let got = tool(&sandbox, &creds, "wrapt_get", json!({"refs": ["T-1"]})).await;
    assert_eq!(state_of(&got), "active", "{got}");
}
