//! The server-side internet tool for a thread's agent, in the composed app (group
//! GR): `internet.fetch` asks the Threads egress directory for the policy of
//! the agent's subject (`TH-1`). The thread machine has direct internet access whatever classes
//! its owner holds (plan threads-ux-v2 D4), so a host outside the allow-list is fetched too; the
//! URL guard of the tool still applies. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, header};
use axum::response::Response;
use serde_json::{Value, json};
use support::mcp;
use support::{
    MAYA, TestApp, body_json, config, grant_platform_roles, http_app, load_fixture_people, send,
};
use tokio::net::TcpListener;
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_core::Ctx;
use wrapt_egress_api::AddressGuard;
use wrapt_mcp::{HttpFetcher, NameLookup};
use wrapt_testkit::TestDb;

const HOST: &str = "localhost:5173";
const SANDBOX_HOST: &str = "127.0.0.1:18085";

/// Every name resolves to the local page (the policy is the only thing that decides).
struct FetchNames(SocketAddr);

impl NameLookup for FetchNames {
    fn lookup<'a>(
        &'a self,
        _host: &'a str,
    ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<SocketAddr>>> + Send + 'a>> {
        let addr = self.0;
        Box::pin(async move { Ok(vec![addr]) })
    }
}

async fn spawn_page() -> SocketAddr {
    let app = Router::new().fallback(|| async {
        let mut res = Response::new(Body::from("fictional page"));
        res.headers_mut()
            .insert("content-type", "text/plain".parse().unwrap());
        res
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

async fn fetch(app: &wrapt_http::HttpApp, creds: &mcp::AgentCreds, url: &str) -> Value {
    let req = mcp::request(
        SANDBOX_HOST,
        Some(&creds.token),
        Some(&creds.sandbox),
        "tools/call",
        Some("internet_fetch"),
        json!({"name": "internet_fetch", "arguments": {"url": url}}),
    );
    body_json(send(app, req, None).await).await
}

fn refused(body: &Value) -> bool {
    body["result"]["isError"] == true || body.get("error").is_some()
}

async fn thread_app(page: SocketAddr) -> (TestApp, mcp::AgentCreds, String) {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let cfg = config(&test, &[("WRAPT__SERVER__SANDBOX_LISTEN", SANDBOX_HOST)]);
    let fetcher = HttpFetcher::new(
        AddressGuard::new().with_exempt(page),
        Arc::new(FetchNames(page)),
    )
    .unwrap();
    let clock = wrapt_testkit::manual_clock();
    let dyn_clock: Arc<dyn wrapt_core::time::Clock> = clock.clone();
    let app = build_with(
        cfg,
        ProcessRole::Server,
        Overrides {
            db: Some(support::app_pool(&test).await),
            clock: Some(dyn_clock),
            internet_fetcher: Some(Arc::new(fetcher)),
            ..Overrides::default()
        },
    )
    .await
    .unwrap();
    let t = TestApp { test, app, clock };
    load_fixture_people(&t).await;
    for key in ["threads.enabled"] {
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
    support::claude_account(&t).await;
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
    let pat = mcp::pat(&t, MAYA).await;
    let public = http_app(&t);
    let res = send(
        &public,
        Request::builder()
            .method("POST")
            .uri("/api/v1/threads")
            .header(header::HOST, HOST)
            .header(header::AUTHORIZATION, format!("Bearer {pat}"))
            .header("Idempotency-Key", uuid::Uuid::now_v7().to_string())
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"goal": "Read the docs"}).to_string()))
            .unwrap(),
        None,
    )
    .await;
    assert_eq!(res.status(), 201, "{}", support::body_text(res).await);
    // The thread (it queues: no seat pool in this app), forced into provisioning with an open
    // grant intent, as admission would leave it; the reconcile job issues the thread's grant.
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
    let mut tx = wrapt_db::Tx::begin(&p.db, wrapt_threads::SCHEMA, &sys)
        .await
        .unwrap();
    t.app
        .jobs
        .enqueue(
            &mut tx,
            wrapt_jobs::JobDraft::new("threads.grants.reconcile", &json!({})),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let report = wrapt_testkit::jobs::drain_until_idle(
        &t.app.jobs,
        &p.db,
        wrapt_testkit::jobs::DrainOptions::new(),
    )
    .await
    .unwrap();
    assert_eq!(report.completed, 1);
    let grant = p
        .identity
        .agent_grants()
        .latest_for_sandbox(&sys, "th-1")
        .await
        .expect("the reconcile job issued the grant");
    let token = p
        .identity
        .agent_grants()
        .mint_token(&sys, grant.id)
        .await
        .unwrap();
    let creds = mcp::AgentCreds {
        token: token.token,
        sandbox: "th-1".to_owned(),
        grant_id: grant.id,
    };
    (t, creds, pat)
}

#[tokio::test(flavor = "multi_thread")]
async fn internet_fetch_follows_the_threads_policy_for_the_agents_subject() {
    let page = spawn_page().await;
    let (t, creds, _pat) = thread_app(page).await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();

    // A host on the global allow-list is allowed for the thread's subject.
    let ok = fetch(&sandbox, &creds, "http://github.com/docs").await;
    assert!(!refused(&ok), "{ok}");
    assert_eq!(
        ok["result"]["structuredContent"]["content"]["text"],
        "fictional page"
    );
    // The open web: a host outside the allow-list is fetched as well (no class closes it).
    for url in ["http://blocked.example/x", "http://api.anthropic.com/x"] {
        let open = fetch(&sandbox, &creds, url).await;
        assert!(!refused(&open), "{url}: {open}");
    }
}
