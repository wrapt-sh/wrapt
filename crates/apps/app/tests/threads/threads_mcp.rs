//! The Threads MCP tools in the composed app (plan AG6a G10): `tools/list` for the thread's
//! agent (its own grant, issued by Threads) and for a person's token, and calls through the
//! gateway: the agent sees and writes its own thread only. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use std::sync::Arc;
use support::build::of_this_build;
use support::mcp;
use support::{
    MAYA, TOM, TestApp, body_json, config, grant_platform_roles, http_app, load_fixture_people,
    send,
};
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_core::Ctx;
use wrapt_testkit::TestDb;

const HOST: &str = "localhost:5173";
const SANDBOX_HOST: &str = "127.0.0.1:18086";

async fn thread_app() -> (TestApp, mcp::AgentCreds, String) {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let cfg = config(&test, &[("WRAPT__SERVER__SANDBOX_LISTEN", SANDBOX_HOST)]);
    let clock = wrapt_testkit::manual_clock();
    let dyn_clock: Arc<dyn wrapt_core::time::Clock> = clock.clone();
    let app = build_with(
        cfg,
        ProcessRole::Server,
        Overrides {
            db: Some(support::app_pool(&test).await),
            clock: Some(dyn_clock),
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

async fn agent_call(
    app: &wrapt_http::HttpApp,
    creds: &mcp::AgentCreds,
    tool: &str,
    args: Value,
) -> Value {
    let req = mcp::request(
        SANDBOX_HOST,
        Some(&creds.token),
        Some(&creds.sandbox),
        "tools/call",
        Some(tool),
        json!({"name": tool, "arguments": args}),
    );
    body_json(send(app, req, None).await).await
}

fn failed(body: &Value) -> bool {
    body["result"]["isError"] == true || body.get("error").is_some()
}

/// A campaign of the owner: the thread's grant, issued by Threads, lists and reads it
/// (amendment A3).
async fn a_campaign_of_the_owner(
    public: &wrapt_http::HttpApp,
    sandbox: &wrapt_http::HttpApp,
    creds: &mcp::AgentCreds,
    pat: &str,
) {
    let res = send(
        public,
        Request::builder()
            .method("POST")
            .uri("/api/v1/campaigns")
            .header(header::HOST, HOST)
            .header(header::AUTHORIZATION, format!("Bearer {pat}"))
            .header("Idempotency-Key", uuid::Uuid::now_v7().to_string())
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"name": "Fictional launch"}).to_string()))
            .unwrap(),
        None,
    )
    .await;
    assert_eq!(res.status(), 201, "{}", support::body_text(res).await);
    let campaigns = agent_call(sandbox, creds, "campaigns_list", json!({})).await;
    assert!(!failed(&campaigns), "{campaigns}");
    let key = mcp::ok_content(&campaigns)["items"][0]["key"]
        .as_str()
        .unwrap()
        .to_owned();
    let got = agent_call(sandbox, creds, "campaigns_get", json!({"key": key})).await;
    assert!(!failed(&got), "{got}");
    assert_eq!(
        mcp::ok_content(&got)["campaign"]["name"],
        "Fictional launch"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_agent_lists_the_thread_tools_and_works_on_its_own_thread_only() {
    let (t, creds, pat) = thread_app().await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let public = http_app(&t);

    // The agent of TH-1: the platform tools and both Threads toolsets.
    let listed = body_json(
        send(
            &sandbox,
            mcp::request(
                SANDBOX_HOST,
                Some(&creds.token),
                Some(&creds.sandbox),
                "tools/list",
                None,
                json!({}),
            ),
            None,
        )
        .await,
    )
    .await;
    // The always-on Comments, Inbox and Review toolsets and the Tasks, Notes, Boards and Campaigns toolsets of
    // the sources that are on (MCP2) sit beside the core and Threads tools.
    assert_eq!(
        mcp::tool_names(&listed),
        of_this_build(&[
            "boards_add_items",
            "boards_arrange_items",
            "boards_create_board",
            "boards_find",
            "boards_fit_frame",
            "boards_get",
            "boards_list",
            "boards_place_item",
            "boards_read_items",
            "boards_revert_edit",
            "boards_update_items",
            "campaigns_add_task",
            "campaigns_create",
            "campaigns_create_link",
            "campaigns_get",
            "campaigns_import_attendees",
            "campaigns_launch",
            "campaigns_leads",
            "campaigns_link_lead",
            "campaigns_list",
            "campaigns_log_feedback",
            "campaigns_partners",
            "campaigns_performance",
            "campaigns_propose_access",
            "campaigns_record_readout",
            "campaigns_record_spend",
            "campaigns_spend",
            "campaigns_stop",
            "campaigns_unlink_lead",
            "campaigns_update",
            "campaigns_upsert_partner",
            "comments_create",
            "comments_list",
            "inbox_list",
            "inbox_notify",
            "inbox_resolve",
            "internet_fetch",
            "links_list",
            "notes_attach",
            "notes_create",
            "notes_edit",
            "notes_get",
            "notes_list",
            "notes_revert_edit",
            "notes_search",
            "outreach_draft",
            "outreach_drafts",
            "review_feedback",
            "review_get",
            "review_propose",
            "search_query",
            "tasks_branch_name",
            "tasks_create",
            "tasks_edit_description",
            "tasks_get",
            "tasks_link",
            "tasks_search",
            "tasks_update",
            "threads_add_context",
            "threads_get",
            "threads_get_context",
            "threads_link_pr",
            "threads_post_message",
            "threads_request_approval",
            "threads_search",
            "wrapt_get",
            "wrapt_whoami",
        ])
    );

    // A person's token lists the same Threads tools.
    let listed = body_json(send(&public, mcp::list(HOST, Some(&pat)), None).await).await;
    let names = mcp::tool_names(&listed);
    for name in [
        "threads_get",
        "threads_search",
        "threads_get_context",
        "threads_post_message",
        "threads_link_pr",
        "threads_add_context",
        "threads_request_approval",
    ] {
        assert!(names.contains(&name.to_owned()), "{name} in {names:?}");
    }

    if cfg!(feature = "bundled-plugins") {
        a_campaign_of_the_owner(&public, &sandbox, &creds, &pat).await;
    }

    // A second thread of the same owner exists; the agent of TH-1 cannot reach it.
    let res = send(
        &public,
        Request::builder()
            .method("POST")
            .uri("/api/v1/threads")
            .header(header::HOST, HOST)
            .header(header::AUTHORIZATION, format!("Bearer {pat}"))
            .header("Idempotency-Key", uuid::Uuid::now_v7().to_string())
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"goal": "Another goal"}).to_string()))
            .unwrap(),
        None,
    )
    .await;
    assert_eq!(res.status(), 201);

    // The agent reads its own thread (no key) and cannot reach the second one.
    let own = agent_call(&sandbox, &creds, "threads_get", json!({})).await;
    assert!(!failed(&own), "{own}");
    assert_eq!(mcp::ok_content(&own)["key"], "TH-1");
    assert_eq!(mcp::ok_content(&own)["goal"], "Read the docs");
    let other = agent_call(&sandbox, &creds, "threads_get", json!({"key": "TH-2"})).await;
    assert!(failed(&other), "{other}");
    assert!(other.to_string().contains("not_found"), "{other}");
    let found = agent_call(&sandbox, &creds, "threads_search", json!({})).await;
    let items = mcp::ok_content(&found)["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["key"], "TH-1");

    // A write through the gateway: the policy of the thread's grant is `direct` for
    // `threads:write`, so the message lands in the chat.
    let posted = agent_call(
        &sandbox,
        &creds,
        "threads_post_message",
        json!({"text": "Hello from the agent", "idempotency_key": "k-1"}),
    )
    .await;
    assert!(!failed(&posted), "{posted}");
    let seq = mcp::ok_content(&posted)["seq"].as_i64().unwrap();
    let stored: String = sqlx::query_scalar(
        "SELECT payload->>'text' FROM threads.event WHERE seq = $1 AND kind = 'message.agent'",
    )
    .bind(seq)
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    assert_eq!(stored, "Hello from the agent");
    // The context tool returns the same text the sandbox binding carries.
    let ctx = agent_call(&sandbox, &creds, "threads_get_context", json!({})).await;
    assert!(
        mcp::ok_content(&ctx)["context_md"]
            .as_str()
            .unwrap()
            .contains("Read the docs"),
        "{ctx}"
    );
}

async fn make_thread(app: &wrapt_http::HttpApp, pat: &str, body: Value) {
    let res = send(
        app,
        Request::builder()
            .method("POST")
            .uri("/api/v1/threads")
            .header(header::HOST, HOST)
            .header(header::AUTHORIZATION, format!("Bearer {pat}"))
            .header("Idempotency-Key", uuid::Uuid::now_v7().to_string())
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
        None,
    )
    .await;
    assert_eq!(res.status(), 201);
}

async fn find(app: &wrapt_http::HttpApp, pat: &str, query: &str) -> Vec<String> {
    let res = send(
        app,
        Request::builder()
            .uri(format!("/api/v1/search?q={query}&kinds=thread"))
            .header(header::HOST, HOST)
            .header(header::AUTHORIZATION, format!("Bearer {pat}"))
            .body(Body::empty())
            .unwrap(),
        None,
    )
    .await;
    assert_eq!(res.status(), 200);
    body_json(res).await["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| g["items"].as_array().unwrap().clone())
        .map(|h| h["ref"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn threads_are_found_by_title_and_goal_and_a_private_thread_only_by_its_members() {
    let (t, _creds, maya) = thread_app().await;
    let public = http_app(&t);
    make_thread(
        &public,
        &maya,
        json!({"goal": "Migrate the billing tables to the new ledger"}),
    )
    .await;
    make_thread(
        &public,
        &maya,
        json!({"goal": "Draft the secret roadmap for next year", "private": true}),
    )
    .await;
    wrapt_testkit::events::drain(&t.app.platform.events, t.test.db())
        .await
        .unwrap();
    let tom = mcp::pat(&t, TOM).await;
    // Relevance: the thread about billing is the first hit for "billing", for everybody.
    assert_eq!(
        find(&public, &maya, "billing")
            .await
            .first()
            .map(String::as_str),
        Some("TH-2")
    );
    assert_eq!(
        find(&public, &tom, "billing")
            .await
            .first()
            .map(String::as_str),
        Some("TH-2")
    );
    // The key finds a thread too.
    assert_eq!(
        find(&public, &maya, "TH-1")
            .await
            .first()
            .map(String::as_str),
        Some("TH-1")
    );
    // The private thread: its owner finds it, another member does not.
    assert_eq!(find(&public, &maya, "roadmap").await, ["TH-3"]);
    assert!(find(&public, &tom, "roadmap").await.is_empty());
}

// ---- the console seam: the console service sees a real Threads thread ----

async fn ticket(app: &wrapt_http::HttpApp, pat: &str, key: &str) -> (u16, Value) {
    let res = send(
        app,
        Request::builder()
            .method("POST")
            .uri(format!("/api/v1/threads/{key}/console/ticket"))
            .header(header::HOST, HOST)
            .header(header::AUTHORIZATION, format!("Bearer {pat}"))
            .header("Idempotency-Key", uuid::Uuid::now_v7().to_string())
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CONTENT_LENGTH, 2)
            .body(Body::from("{}"))
            .unwrap(),
        None,
    )
    .await;
    let status = res.status().as_u16();
    (status, body_json(res).await)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_console_service_sees_a_real_thread_through_the_registered_provider() {
    let (t, _creds, maya) = thread_app().await;
    let public = http_app(&t);
    let tom = mcp::pat(&t, TOM).await;
    let admin = t.test.admin();

    // The machine is up: the owner gets an interactive ticket, another member only watches.
    sqlx::query("UPDATE threads.sandbox SET state = 'ready', machine = $1 WHERE id = 'th-1'")
        .bind(json!({"id": "machine-1"}))
        .execute(admin)
        .await
        .unwrap();
    let (status, body) = ticket(&public, &maya, "TH-1").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["mode"], "interactive");
    let (status, body) = ticket(&public, &tom, "TH-1").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["mode"], "read-only");

    // A thread that does not exist, and a private thread of somebody else: 404.
    let (status, _) = ticket(&public, &maya, "TH-99").await;
    assert_eq!(status, 404);
    make_thread(&public, &maya, json!({"goal": "private", "private": true})).await;
    let (status, _) = ticket(&public, &tom, "TH-2").await;
    assert_eq!(status, 404);

    // The thread is suspending: no ticket, and the answer says why.
    sqlx::query("UPDATE threads.sandbox SET state = 'suspended_hot' WHERE id = 'th-1'")
        .execute(admin)
        .await
        .unwrap();
    let (status, body) = ticket(&public, &maya, "TH-1").await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["code"], "thread_not_running");

    // An admin freeze of the owner shuts the console, whatever the machine does.
    sqlx::query("UPDATE threads.sandbox SET state = 'ready' WHERE id = 'th-1'")
        .execute(admin)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO threads.user_freeze (user_id, frozen_by, frozen_at) VALUES ($1, $1, now())",
    )
    .bind(MAYA.as_uuid())
    .execute(admin)
    .await
    .unwrap();
    let (status, _) = ticket(&public, &maya, "TH-1").await;
    assert_eq!(status, 403);
}
