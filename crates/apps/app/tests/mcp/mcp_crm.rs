//! CRM tools through the assembled gateway (CC4 G4, D18): profiles and scopes, PAT calls,
//! agent writes through the real review gate, a loop run's writes, replay and the result budget.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::http::StatusCode;
use serde_json::{Value, json};
use support::mcp::{self, AgentCreds, AgentProfile, call, list, ok_content, tool_names};
use support::{MAYA, TOM, TestApp, body_json, send};
use wrapt_app::ProcessRole;
use wrapt_core::{
    Actor, Ctx,
    actor::{AgentInfo, AgentKind},
    principal::{
        AgentScope, DataClass, PolicyKey, PolicyMode, Principal, PrincipalKind, Role, WritePolicies,
    },
};
use wrapt_http::{HttpApp, ratelimit::RateQuota};
use wrapt_identity::{CreatePat, GrantTarget};
use wrapt_testkit::TestDb;

const HOST: &str = "localhost:5173";
const SANDBOX_HOST: &str = "localhost:8081";
const READ: &[&str] = &["crm:read"];
const WRITE: &[&str] = &[
    "crm:read",
    "crm:write",
    "tasks:write",
    "review:read",
    "review:write",
];

struct World {
    t: TestApp,
    app: HttpApp,
    sandbox: HttpApp,
    token: String,
}

impl World {
    async fn new() -> Self {
        let test = TestDb::new().await.unwrap();
        support::grant_platform_roles(&test).await;
        let mut cfg = support::config(
            &test,
            &[("WRAPT__SERVER__SANDBOX_LISTEN", "127.0.0.1:8081")],
        );
        cfg.http.rate_limits.token = RateQuota::new(1000, 1, 1000);
        cfg.http.rate_limits.agent_write = RateQuota::new(1000, 1, 1000);
        cfg.http.rate_limits.agent = RateQuota::new(1000, 1, 1000);
        let t = support::build_on(test, cfg, ProcessRole::Server, vec![]).await;
        let cx = Ctx::system("mcp.crm.tests", t.clock.clone());
        t.app
            .platform
            .graph
            .sync_registry(&t.app.platform.db, &cx)
            .await
            .unwrap();
        t.app
            .jobs
            .sync(&t.app.platform.db, &cx, wrapt_jobs::Generation(1))
            .await
            .unwrap();
        support::load_fixture_people(&t).await;
        let app = support::http_app(&t);
        let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
        // Both people hold the personal-data class; a token or grant still has to carry it.
        for user in [MAYA, TOM] {
            t.app
                .platform
                .identity
                .grant_data_class(
                    &support::session_cx(&t, MAYA, Role::Admin, 60),
                    GrantTarget::User(user),
                    DataClass::CrmPii,
                    "fixture",
                    None,
                )
                .await
                .unwrap();
        }
        // Maya's token for the writes: the CRM scopes, Tasks, and the personal-data class.
        let scopes = [
            "crm:read",
            "crm:write",
            "tasks:read",
            "tasks:write",
            "review:read",
            "review:write",
            "dc:crm.pii",
        ];
        let token = t
            .app
            .platform
            .identity
            .tokens()
            .create(
                &support::session_cx(&t, MAYA, Role::Admin, 60),
                CreatePat {
                    name: "crm tools".to_owned(),
                    scopes: Some(scopes.map(|s| s.parse().unwrap()).to_vec()),
                    expires_in_days: None,
                },
            )
            .await
            .unwrap()
            .token;
        Self {
            t,
            app,
            sandbox,
            token,
        }
    }

    /// A call as Maya's personal access token.
    async fn pat(&self, name: &str, args: Value) -> Value {
        let response = send(&self.app, call(HOST, Some(&self.token), name, args), None).await;
        assert_eq!(response.status(), StatusCode::OK);
        body_json(response).await
    }

    async fn agent(
        &self,
        sandbox: &str,
        subject: &str,
        scopes: &[&str],
        classes: &[&str],
        mode: &str,
    ) -> AgentCreds {
        mcp::agent_with_subject(
            &self.t,
            TOM,
            sandbox,
            subject,
            AgentProfile {
                toolsets: &["crm", "crm-write"],
                scopes,
                data_classes: classes,
                resource_limit: None,
                policies: json!({"*": {"mode": mode}}),
            },
        )
        .await
    }

    async fn call_as(&self, agent: &AgentCreds, name: &str, args: Value) -> Value {
        let request = mcp::request(
            SANDBOX_HOST,
            Some(&agent.token),
            Some(&agent.sandbox),
            "tools/call",
            Some(name),
            json!({"name": name, "arguments": args}),
        );
        let response = send(&self.sandbox, request, None).await;
        assert_eq!(response.status(), StatusCode::OK);
        body_json(response).await
    }

    async fn tools(&self, agent: &AgentCreds) -> Value {
        let request = mcp::request(
            SANDBOX_HOST,
            Some(&agent.token),
            Some(&agent.sandbox),
            "tools/list",
            None,
            json!({}),
        );
        body_json(send(&self.sandbox, request, None).await).await
    }

    /// A company made through the PAT; its version.
    async fn company(&self, name: &str, extra: Value) -> Value {
        let mut args = json!({"name": name, "idempotency_key": format!("seed-{name}")});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let body = self.pat("crm_upsert_company", args).await;
        ok_content(&body).clone()
    }
}

fn error_code(body: &Value) -> String {
    assert_eq!(body["result"]["isError"], true, "{body}");
    let value: Value =
        serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    value["code"].as_str().unwrap().to_owned()
}

fn crm_tools(body: &Value) -> Value {
    Value::Array(
        body["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["name"].as_str().unwrap().starts_with("crm_"))
            .cloned()
            .collect(),
    )
}

macro_rules! snapshot {
    ($name:literal, $value:expr) => {
        insta::with_settings!({prepend_module_to_snapshot => false, snapshot_path => "snapshots"}, {
            insta::assert_json_snapshot!($name, $value);
        });
    };
}

#[tokio::test]
async fn tools_list_for_an_agent_and_a_pat() {
    let w = World::new().await;
    let agent = w
        .agent("sbx-full", "TH-1", WRITE, &["crm.pii"], "review")
        .await;
    let body = w.tools(&agent).await;
    let names = tool_names(&body);
    for tool in [
        "crm_search",
        "crm_get_company",
        "crm_timeline",
        "crm_upsert_company",
        "crm_update_stage",
        "crm_set_next_action",
        "crm_add_contact",
        "crm_propose_field",
        "crm_propose_merge",
        "crm_acknowledge_signal",
    ] {
        assert!(names.contains(&tool.to_owned()), "{tool}");
    }
    snapshot!("mcp_crm__crm_agent", crm_tools(&body));

    // Without tasks:write the next-action tool is not offered; without the class, adding a
    // contact is refused.
    let narrow = w
        .agent(
            "sbx-narrow",
            "TH-1",
            &["crm:read", "crm:write"],
            &[],
            "review",
        )
        .await;
    let names = tool_names(&w.tools(&narrow).await);
    assert!(names.contains(&"crm_upsert_company".to_owned()));
    assert!(!names.contains(&"crm_set_next_action".to_owned()));
    let refused = w
        .call_as(
            &narrow,
            "crm_add_contact",
            json!({"company": "C-1", "person": "P-1", "idempotency_key": "x"}),
        )
        .await;
    assert_eq!(error_code(&refused), "forbidden", "{refused}");
    let refused = w
        .call_as(
            &narrow,
            "crm_set_next_action",
            json!({"deal": "D-1", "kind": "follow_up", "due": "2026-11-03", "idempotency_key": "x"}),
        )
        .await;
    assert!(
        refused["error"].is_object() || refused["result"]["isError"] == true,
        "{refused}"
    );

    // A read-only agent sees only the read tools.
    let reader = w.agent("sbx-read", "TH-1", READ, &[], "review").await;
    let names = tool_names(&w.tools(&reader).await);
    assert!(names.contains(&"crm_search".to_owned()));
    assert!(!names.iter().any(|n| n == "crm_upsert_company"));

    let default_pat = mcp::pat(&w.t, MAYA).await;
    let body = body_json(send(&w.app, list(HOST, Some(&default_pat)), None).await).await;
    assert!(tool_names(&body).contains(&"crm_get_company".to_owned()));
    snapshot!("mcp_crm__crm_default_pat", crm_tools(&body));
}

#[tokio::test]
async fn a_pat_reads_and_writes_directly_and_replays() {
    let w = World::new().await;
    let made = w
        .company(
            "Kestrel Robotics",
            json!({"website": "kestrel-robotics.example", "create_deal": true}),
        )
        .await;
    assert_eq!(made["status"], "applied");
    let key = made["ref"].as_str().unwrap().to_owned();
    let again = w
        .company(
            "Kestrel Robotics",
            json!({"website": "kestrel-robotics.example", "create_deal": true}),
        )
        .await;
    assert_eq!(again, made);

    let body = w.pat("crm_get_company", json!({"company": key})).await;
    let company = ok_content(&body);
    assert_eq!(company["name"], "Kestrel Robotics");
    let body = w
        .pat("crm_search", json!({"kind": "deal", "q": "stage:inbound"}))
        .await;
    let deal = ok_content(&body)["items"][0]["deal"]
        .as_str()
        .unwrap()
        .to_owned();

    let body = w
        .pat(
            "crm_update_stage",
            json!({"deal": deal, "stage": "demo", "expected_version": company["deal"]["version"], "idempotency_key": "stage-1"}),
        )
        .await;
    assert_eq!(ok_content(&body)["status"], "applied");

    let body = w
        .pat(
            "crm_set_next_action",
            json!({"deal": deal, "kind": "follow_up", "due": "2026-11-03", "title": "Send the pilot terms", "idempotency_key": "next-1"}),
        )
        .await;
    assert_eq!(ok_content(&body)["status"], "applied", "{body}");
    let body = w
        .pat("crm_search", json!({"kind": "deal", "q": "stage:demo"}))
        .await;
    assert_eq!(
        ok_content(&body)["items"][0]["next_action"]["kind"],
        "follow_up"
    );

    let body = w
        .pat(
            "crm_add_contact",
            json!({"company": key, "person": {"full_name": "Jonas Reyes", "email": "jonas@kestrel-robotics.example"}, "title": "CTO", "idempotency_key": "contact-1"}),
        )
        .await;
    assert_eq!(ok_content(&body)["status"], "applied", "{body}");
    let body = w
        .pat(
            "crm_search",
            json!({"email": "jonas@kestrel-robotics.example"}),
        )
        .await;
    assert_eq!(ok_content(&body)["resolution"]["company"]["key"], key);

    let body = w
        .pat("crm_timeline", json!({"company": key, "kinds": ["crm"]}))
        .await;
    assert!(ok_content(&body)["items"].is_array());
    let reused = w
        .pat(
            "crm_upsert_company",
            json!({"name": "Different", "idempotency_key": "seed-Kestrel Robotics"}),
        )
        .await;
    assert_eq!(error_code(&reused), "idempotency_key_reused");
}

#[tokio::test]
async fn an_email_lookup_is_refused_without_the_class() {
    let w = World::new().await;
    w.company(
        "Kestrel Robotics",
        json!({"website": "kestrel-robotics.example"}),
    )
    .await;
    let agent = w.agent("sbx-read", "TH-1", READ, &[], "review").await;
    let body = w
        .call_as(
            &agent,
            "crm_search",
            json!({"email": "jonas@kestrel-robotics.example"}),
        )
        .await;
    assert_eq!(error_code(&body), "forbidden");
    let body = w
        .call_as(
            &agent,
            "crm_search",
            json!({"domain": "kestrel-robotics.example"}),
        )
        .await;
    assert_eq!(ok_content(&body)["resolution"]["company"]["key"], "C-1");
}

#[tokio::test]
async fn gated_writes_return_the_proposal_and_change_nothing() {
    let w = World::new().await;
    let made = w
        .company("Kestrel Robotics", json!({"create_deal": true}))
        .await;
    let version = made["version"].clone();
    let agent = w
        .agent("sbx-review", "TH-2", WRITE, &["crm.pii"], "review")
        .await;
    let body = w
        .call_as(
            &agent,
            "crm_upsert_company",
            json!({"company": "C-1", "expected_version": version, "source": "Referral from a conference", "idempotency_key": "ag-1", "reason": "Heard on the call", "confidence": 0.8}),
        )
        .await;
    let held = ok_content(&body);
    assert_eq!(held["status"], "proposed", "{body}");
    let proposal = held["proposal"].as_str().unwrap().to_owned();
    assert!(proposal.starts_with("PC-"));
    assert_eq!(held["review_url"], format!("/review/{proposal}"));

    // Replay returns the same proposal.
    let replay = w
        .call_as(
            &agent,
            "crm_upsert_company",
            json!({"company": "C-1", "expected_version": version, "source": "Referral from a conference", "idempotency_key": "ag-1", "reason": "Heard on the call", "confidence": 0.8}),
        )
        .await;
    assert_eq!(ok_content(&replay)["proposal"], proposal);

    // The company is unchanged.
    let body = w.pat("crm_get_company", json!({"company": "C-1"})).await;
    assert!(ok_content(&body)["source"].is_null());

    // propose_field always reviews, even under a direct grant.
    let direct = w
        .agent("sbx-direct", "TH-3", WRITE, &["crm.pii"], "direct")
        .await;
    let body = w
        .call_as(
            &direct,
            "crm_propose_field",
            json!({"target": "C-1", "field": "source", "value": "Newsletter", "evidence": [{"quote": "found us via the newsletter"}], "expected_version": version, "idempotency_key": "pf-1"}),
        )
        .await;
    assert_eq!(ok_content(&body)["status"], "proposed", "{body}");

    // A move between open stages follows the direct grant; Won is always reviewed.
    let body = w.pat("crm_search", json!({"kind": "deal"})).await;
    let deal = ok_content(&body)["items"][0].clone();
    let body = w
        .call_as(
            &direct,
            "crm_update_stage",
            json!({"deal": deal["deal"], "stage": "demo", "expected_version": deal["version"], "idempotency_key": "mv-1"}),
        )
        .await;
    assert_eq!(ok_content(&body)["status"], "applied", "{body}");
    let version = ok_content(&body)["version"].clone();
    let body = w
        .call_as(
            &direct,
            "crm_update_stage",
            json!({"deal": deal["deal"], "stage": "won", "expected_version": version, "idempotency_key": "mv-2"}),
        )
        .await;
    assert_eq!(ok_content(&body)["status"], "proposed", "{body}");
    let body = w.pat("crm_search", json!({"kind": "deal"})).await;
    assert_eq!(ok_content(&body)["items"][0]["stage"], "demo");

    // A new contact by an agent under review is held.
    let body = w
        .call_as(
            &agent,
            "crm_add_contact",
            json!({"company": "C-1", "person": {"full_name": "Jonas Reyes", "email": "jonas@kestrel-robotics.example"}, "idempotency_key": "ac-1"}),
        )
        .await;
    assert_eq!(ok_content(&body)["status"], "proposed", "{body}");
}

/// The context of a loop run holding a real grant, so the gate finds its policies and guards.
async fn loop_cx(w: &World) -> Ctx {
    let creds = w.agent("sbx-loop", "L-1/run-1", WRITE, &[], "direct").await;
    let info = AgentInfo {
        kind: AgentKind::LoopRun,
        reference: "L-1/run-1".parse().unwrap(),
        grant_id: creds.grant_id,
        provider: "loops".to_owned(),
    };
    let scope = AgentScope::new(
        info.grant_id,
        info.reference.clone(),
        "2030-01-01T00:00:00Z".parse().unwrap(),
    )
    .with_policies(WritePolicies::new().with(PolicyKey::Any, PolicyMode::Direct))
    .with_toolsets(["crm", "crm-write"]);
    let mut principal = Principal::new(TOM, Role::Member, PrincipalKind::Agent).with_agent(scope);
    principal.scopes = Some(WRITE.iter().map(|s| s.parse().unwrap()).collect());
    Ctx::builder(
        Actor::Agent {
            user_id: TOM,
            agent: info,
        },
        principal,
        w.t.clock.clone(),
    )
    .build()
    .unwrap()
}

#[tokio::test]
async fn a_loop_runs_write_lands_as_a_pending_proposal() {
    let w = World::new().await;
    let made = w.company("Kestrel Robotics", json!({})).await;
    let run = loop_cx(&w).await;
    let tools = &w.t.app.platform.tools;
    let held = tools
        .call(
            &run,
            "crm_upsert_company",
            json!({"company": "C-1", "expected_version": made["version"], "source": "Enrichment run", "idempotency_key": "lp-1"}),
        )
        .await
        .unwrap();
    assert_eq!(held.value["status"], "proposed", "{:?}", held.value);
    assert_eq!(held.outcome, wrapt_mcp_api::Outcome::Proposed);
    let created = tools
        .call(
            &run,
            "crm_upsert_company",
            json!({"name": "Tessellate AI", "idempotency_key": "lp-2"}),
        )
        .await
        .unwrap();
    assert_eq!(created.value["status"], "proposed");
    // Nothing changed in the CRM: one company, and it has no source.
    let body = w.pat("crm_search", json!({})).await;
    assert_eq!(ok_content(&body)["items"].as_array().unwrap().len(), 1);
    let body = w.pat("crm_get_company", json!({"company": "C-1"})).await;
    assert!(ok_content(&body)["source"].is_null());
}

/// An idempotent replay never discloses a task the caller can no longer read.
#[tokio::test]
async fn a_replay_drops_the_next_action_after_its_task_access_narrowed() {
    let w = World::new().await;
    w.company(
        "Kestrel Robotics",
        json!({"website": "kestrel-robotics.example", "create_deal": true}),
    )
    .await;
    let args = json!({"deal": "D-1", "kind": "follow_up", "due": "2026-11-03", "title": "Send the pilot terms", "idempotency_key": "next-narrow"});
    let first = w.pat("crm_set_next_action", args.clone()).await;
    assert_eq!(
        ok_content(&first)["next_action"]["kind"],
        "follow_up",
        "{first}"
    );
    // The task becomes readable by Tom only.
    let task: uuid::Uuid = sqlx::query_scalar("SELECT task_id FROM crm.linked_task")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE graph.entity SET visibility = 'restricted', acl_principals = ARRAY[$2::uuid] WHERE id = $1")
        .bind(task)
        .bind(TOM.as_uuid())
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let replay = w.pat("crm_set_next_action", args).await;
    let text = replay.to_string();
    assert!(
        !text.contains("follow_up") && !text.contains("task_key") && !text.contains("2026-11-03"),
        "{replay}"
    );
}

/// Identical concurrent creates make one company, however they interleave.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn overlapping_identical_creates_make_one_company() {
    let w = World::new().await;
    let args = json!({"name": "Driftwood CMS", "idempotency_key": "race-1"});
    let calls: Vec<Value> =
        futures_util::future::join_all((0..6).map(|_| w.pat("crm_upsert_company", args.clone())))
            .await;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM crm.company")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 1, "{calls:?}");
    assert!(calls.iter().all(|c| ok_content(c) == ok_content(&calls[0])));
}

#[tokio::test]
async fn acknowledging_a_signal_works_with_a_direct_grant_and_a_loop_run_gets_forbidden() {
    let w = World::new().await;
    w.company(
        "Kestrel Robotics",
        json!({"website": "kestrel-robotics.example", "create_deal": true}),
    )
    .await;
    let feed = wrapt_app::modules::crm::signal_feed(&w.t.app.platform);
    feed.apply(
        &Ctx::system("mcp.crm.tests", w.t.clock.clone()),
        serde_json::from_value(json!({
            "kind": "web_buying_signal", "fact_id": {"event_id": uuid::Uuid::now_v7()},
            "company": {"domain": "kestrel-robotics.example"},
            "detected_at": "2026-10-28T11:00:00Z", "pages": ["/pricing"], "people": 2,
            "views": 3, "period_days": 7, "source": "identified",
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    let body = w.pat("crm_get_company", json!({"company": "C-1"})).await;
    let signal = ok_content(&body)["open_signals"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let run = loop_cx(&w).await;
    let refused =
        w.t.app
            .platform
            .tools
            .call(
                &run,
                "crm_acknowledge_signal",
                json!({"signal_id": signal, "idempotency_key": "lp-ack"}),
            )
            .await
            .unwrap_err();
    assert_eq!(
        refused.code,
        wrapt_core::ErrorCode::Forbidden,
        "{refused:?}"
    );
    // A direct grant (an agent profile with the write policy `direct`) acknowledges.
    let agent = w.agent("sbx-ack", "TH-1", WRITE, &[], "direct").await;
    let done = w
        .call_as(
            &agent,
            "crm_acknowledge_signal",
            json!({"signal_id": signal, "idempotency_key": "ack-1"}),
        )
        .await;
    assert_eq!(ok_content(&done)["status"], "applied", "{done}");
    let body = w.pat("crm_get_company", json!({"company": "C-1"})).await;
    assert!(
        ok_content(&body)["open_signals"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn the_resolve_job_of_an_acknowledgement_survives_the_revocation_of_the_agent_grant() {
    // CC5a review M5: the cleanup runs as the system, not as the agent that acknowledged.
    let w = World::new().await;
    w.company(
        "Kestrel Robotics",
        json!({"website": "kestrel-robotics.example", "create_deal": true}),
    )
    .await;
    let feed = wrapt_app::modules::crm::signal_feed(&w.t.app.platform);
    feed.apply(
        &Ctx::system("mcp.crm.tests", w.t.clock.clone()),
        serde_json::from_value(json!({
            "kind": "web_buying_signal", "fact_id": {"event_id": uuid::Uuid::now_v7()},
            "company": {"domain": "kestrel-robotics.example"},
            "detected_at": "2026-10-28T11:00:00Z", "pages": ["/pricing"], "people": 2,
            "views": 3, "period_days": 7, "source": "identified",
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    let drain = || async {
        wrapt_testkit::jobs::drain_until_idle(
            &w.t.app.jobs,
            &w.t.app.platform.db,
            wrapt_testkit::jobs::DrainOptions::new()
                .with_guard(std::sync::Arc::new(w.t.app.actor_guard())),
        )
        .await
        .unwrap()
    };
    // The delivery runs first, as it would in production.
    let delivered = drain().await;
    assert_eq!(delivered.discarded, 0, "{delivered:?}");
    let body = w.pat("crm_get_company", json!({"company": "C-1"})).await;
    let signal = ok_content(&body)["open_signals"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let agent = w
        .agent("sbx-ack-revoke", "TH-1", WRITE, &[], "direct")
        .await;
    let done = w
        .call_as(
            &agent,
            "crm_acknowledge_signal",
            json!({"signal_id": signal, "idempotency_key": "ack-revoke"}),
        )
        .await;
    assert_eq!(ok_content(&done)["status"], "applied", "{done}");
    // The thread stops before the queue gets to the resolve job.
    w.t.app
        .platform
        .identity
        .agent_grants()
        .revoke(
            &Ctx::system("mcp.crm.tests", w.t.clock.clone()),
            agent.grant_id,
            "thread_stopped",
        )
        .await
        .unwrap();
    let report = drain().await;
    assert_eq!(report.discarded, 0, "the job ran as the system: {report:?}");
    assert!(report.completed >= 1, "{report:?}");
}

#[tokio::test]
async fn propose_merge_is_always_review_required_and_listed_with_crm_write() {
    let w = World::new().await;
    w.company("Kestrel Robotics", json!({})).await;
    w.company("Kestrel Robotics Ltd", json!({})).await;
    // The tool is a crm:write tool: an agent without the scope is not offered it.
    let reader = w.agent("sbx-reader", "TH-1", READ, &[], "review").await;
    assert!(!tool_names(&w.tools(&reader).await).contains(&"crm_propose_merge".to_owned()));
    // A direct grant would apply other writes at once; the merge is only proposed.
    let direct = w
        .agent("sbx-direct", "TH-3", WRITE, &["crm.pii"], "direct")
        .await;
    let listed = crm_tools(&w.tools(&direct).await);
    let tool = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "crm_propose_merge")
        .unwrap();
    assert!(
        tool["inputSchema"]["required"]
            .as_array()
            .unwrap()
            .contains(&json!("into"))
    );
    let body = w
        .call_as(
            &direct,
            "crm_propose_merge",
            json!({"from": "C-2", "into": "C-1", "reason": "Same company under its legal name", "idempotency_key": "pm-1"}),
        )
        .await;
    let held = ok_content(&body);
    assert_eq!(held["status"], "proposed", "{body}");
    let proposal = held["proposal"].as_str().unwrap().to_owned();
    assert!(proposal.starts_with("PC-"));
    // Nothing merged; the proposal waits in the review queue as a crm.merge.
    let body = w.pat("crm_get_company", json!({"company": "C-2"})).await;
    assert_eq!(ok_content(&body)["key"], "C-2");
    let body = w.pat("crm_search", json!({"text": "Kestrel"})).await;
    assert_eq!(ok_content(&body)["items"].as_array().unwrap().len(), 2);
    let body = w.pat("review_get", json!({"proposal": proposal})).await;
    let review = ok_content(&body);
    assert_eq!(review["kind"], "crm.merge", "{body}");
    assert_eq!(review["state"], "pending", "{body}");
    // A replay returns the same proposal.
    let again = w
        .call_as(
            &direct,
            "crm_propose_merge",
            json!({"from": "C-2", "into": "C-1", "reason": "Same company under its legal name", "idempotency_key": "pm-1"}),
        )
        .await;
    assert_eq!(ok_content(&again)["proposal"], proposal);
    // A bad pair is refused.
    let bad = w
        .call_as(
            &direct,
            "crm_propose_merge",
            json!({"from": "C-2", "into": "P-1", "reason": "x", "idempotency_key": "pm-2"}),
        )
        .await;
    assert_eq!(error_code(&bad), "validation_failed", "{bad}");
}
