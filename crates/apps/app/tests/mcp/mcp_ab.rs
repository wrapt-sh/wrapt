//! A/B tests tools through the assembled gateway (DT10 A17, A18, D19): the toolsets and scopes,
//! agent drafts and submissions, the review-gated `ab.propose_change` with the shell's real gate
//! (the `ab.change` handler holds every change for a person whatever the grant says),
//! approval and revert, replay and the result budget.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use serde_json::{Value, json};
use support::mcp::{self, AgentCreds, AgentProfile, call, list, ok_content, tool_names};
use support::{MAYA, TOM, TestApp, body_json, send};
use wrapt_app::ProcessRole;
use wrapt_core::Ctx;
use wrapt_http::{HttpApp, ratelimit::RateQuota};
use wrapt_testkit::TestDb;

const HOST: &str = "localhost:5173";
const SANDBOX_HOST: &str = "localhost:8081";
const BUDGET: usize = 24_000;
const SCOPES: &[&str] = &[
    "ab:read",
    "ab:write",
    "review:read",
    "review:write",
    "tasks:read",
];
const AB_TOOLS: [&str; 8] = [
    "ab_get_experiment",
    "ab_get_flags",
    "ab_get_results",
    "ab_plan_sample",
    "ab_propose_change",
    "ab_propose_experiment",
    "ab_search_experiments",
    "ab_submit_review",
];

struct World {
    t: TestApp,
    app: HttpApp,
    sandbox: HttpApp,
    maya: String,
    tom: String,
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
        let cx = Ctx::system("mcp.ab.tests", t.clock.clone());
        t.app
            .platform
            .graph
            .sync_registry(&t.app.platform.db, &cx)
            .await
            .unwrap();
        // The queues: stopping an experiment enqueues its final refresh.
        t.app
            .jobs
            .sync(&t.app.platform.db, &cx, wrapt_jobs::Generation(1))
            .await
            .unwrap();
        support::load_fixture_people(&t).await;
        let app = support::http_app(&t);
        let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
        let maya = mcp::pat(&t, MAYA).await;
        let tom = mcp::pat(&t, TOM).await;
        let w = Self {
            t,
            app,
            sandbox,
            maya,
            tom,
        };
        // The A/A item of the launch checklist is not what these tests are about.
        w.setting("ab.aa_policy", json!("none")).await;
        w
    }

    async fn setting(&self, key: &str, value: Value) {
        sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ($1, $2, 1, $3, now()) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
            .bind(key)
            .bind(value)
            .bind(json!({"type": "user", "user_id": MAYA.to_string()}))
            .execute(self.t.test.admin())
            .await
            .unwrap();
        self.t.app.platform.settings.load().await.unwrap();
    }

    /// A REST call as a personal access token.
    async fn rest(
        &self,
        token: &str,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> (u16, Value) {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, HOST)
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let request = match body {
            Some(value) => b
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&value).unwrap())),
            None => b.body(Body::empty()),
        }
        .unwrap();
        let response = send(&self.app, request, None).await;
        let status = response.status().as_u16();
        let text = support::body_text(response).await;
        let body = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap_or(Value::String(text))
        };
        (status, body)
    }

    /// A tool call as a personal access token.
    async fn pat(&self, token: &str, name: &str, args: Value) -> Value {
        let response = send(&self.app, call(HOST, Some(token), name, args), None).await;
        assert_eq!(response.status(), StatusCode::OK);
        body_json(response).await
    }

    async fn agent(
        &self,
        sandbox: &str,
        toolsets: &[&str],
        scopes: &[&str],
        policies: Value,
    ) -> AgentCreds {
        mcp::agent_with_subject(
            &self.t,
            TOM,
            sandbox,
            "TH-1",
            AgentProfile {
                toolsets,
                scopes,
                data_classes: &[],
                resource_limit: None,
                policies,
            },
        )
        .await
    }

    async fn full_agent(&self, sandbox: &str, policies: Value) -> AgentCreds {
        self.agent(sandbox, &["ab", "ab-write", "review"], SCOPES, policies)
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

    async fn task(&self) -> String {
        let (s, b) = self
            .rest(
                &self.maya,
                "POST",
                "/api/v1/tasks",
                &[],
                Some(json!({"title": "Test the pricing page"})),
            )
            .await;
        assert_eq!(s, 201, "{b}");
        b["key"].as_str().unwrap().to_owned()
    }

    /// A draft through the tool as a person (no `ai_drafted`), with the plan fields the checklist
    /// asks for but not the end date, the flag and the QA marks.
    async fn draft(&self, task: &str, title: &str) -> Value {
        let body = self
            .pat(
                &self.tom,
                "ab_propose_experiment",
                json!({
                    "title": title,
                    "hypothesis": "If the annual plan is shown first then more teams upgrade because it is cheaper per month.",
                    "origin_task": task,
                    "surface": "web",
                    "results_mode": "manual",
                    "variants": [
                        {"key": "A", "name": "Monthly first", "description": "Today's pricing page", "weight": 0.5},
                        {"key": "B", "name": "Annual first", "description": "Annual plan on top", "weight": 0.5}
                    ],
                    "metrics": [
                        {"name": "Upgrade rate", "role": "primary"},
                        {"name": "Refund rate", "role": "guardrail"}
                    ],
                    "planned_units_per_arm": 5000,
                    "idempotency_key": format!("seed-{}", title.chars().take(30).collect::<String>()),
                }),
            )
            .await;
        ok_content(&body).clone()
    }

    /// Fills the gaps of a draft as its owner (a person): the end date, a flag and QA.
    async fn ready(&self, key: &str, flag: &str) {
        let uri = format!("/api/v1/ab/{key}");
        let (s, b) = self
            .rest(
                &self.tom,
                "PATCH",
                &uri,
                &[],
                Some(json!({
                    "end_at": "2026-12-01T00:00:00Z",
                    "new_flag": {"key": flag, "flag_type": "boolean", "default_value": false},
                    "flag_values": {"A": false, "B": true}
                })),
            )
            .await;
        assert_eq!(s, 200, "{b}");
        for arm in ["A", "B"] {
            let (s, b) = self
                .rest(
                    &self.tom,
                    "POST",
                    &format!("/api/v1/ab/{key}:qa"),
                    &[],
                    Some(json!({"variant_key": arm, "checked": true})),
                )
                .await;
            assert_eq!(s, 200, "{b}");
        }
    }

    /// A running experiment: a ready draft, submitted, approved by the admin and started.
    async fn running(&self, title: &str, flag: &str) -> String {
        let task = self.task().await;
        let key = self.draft(&task, title).await["ref"]
            .as_str()
            .unwrap()
            .to_owned();
        self.ready(&key, flag).await;
        for (who, step) in [
            (&self.tom, "submit"),
            (&self.maya, "approve"),
            (&self.tom, "start"),
        ] {
            let (s, b) = self
                .rest(who, "POST", &format!("/api/v1/ab/{key}:{step}"), &[], None)
                .await;
            assert_eq!(s, 200, "{step}: {b}");
        }
        key
    }

    async fn experiment(&self, key: &str) -> Value {
        let body = self
            .pat(&self.maya, "ab_get_experiment", json!({"experiment": key}))
            .await;
        ok_content(&body).clone()
    }

    async fn flag(&self, key: &str, environment: &str) -> Value {
        let body = self
            .pat(
                &self.maya,
                "ab_get_flags",
                json!({"flag": key, "environment": environment}),
            )
            .await;
        ok_content(&body).clone()
    }

    async fn proposal(&self, key: &str) -> Value {
        let (s, b) = self
            .rest(
                &self.maya,
                "GET",
                &format!("/api/v1/review/proposals/{key}"),
                &[],
                None,
            )
            .await;
        assert_eq!(s, 200, "{b}");
        b
    }

    /// Approves (or reverts) a proposal as the admin.
    async fn decide(&self, key: &str, action: &str) -> (u16, Value) {
        let p = self.proposal(key).await;
        let version = p["version"].as_u64().unwrap();
        self.rest(
            &self.maya,
            "POST",
            &format!("/api/v1/review/proposals/{key}:{action}"),
            &[
                ("if-match", &format!("\"{version}\"")),
                ("idempotency-key", &uuid::Uuid::now_v7().to_string()),
            ],
            Some(json!({})),
        )
        .await
    }
}

fn error_code(body: &Value) -> String {
    assert_eq!(body["result"]["isError"], true, "{body}");
    let value: Value =
        serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    value["code"].as_str().unwrap().to_owned()
}

fn error_text(body: &Value) -> String {
    body["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

fn chars(value: &Value) -> usize {
    serde_json::to_string(value).unwrap().chars().count()
}

fn ab_tools(body: &Value) -> Value {
    Value::Array(
        body["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["name"].as_str().unwrap().starts_with("ab_"))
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

fn ab_names(body: &Value) -> Vec<String> {
    tool_names(body)
        .into_iter()
        .filter(|n| n.starts_with("ab_"))
        .collect()
}

#[tokio::test]
async fn the_toolsets_have_five_and_three_tools_behind_the_ab_scopes() {
    let w = World::new().await;
    let review = json!({"*": {"mode": "review"}});

    let both = w.full_agent("sbx-both", review.clone()).await;
    let body = w.tools(&both).await;
    assert_eq!(ab_names(&body), AB_TOOLS);
    snapshot!("mcp_ab__ab_agent", ab_tools(&body));

    let read = w.agent("sbx-read", &["ab"], SCOPES, review.clone()).await;
    assert_eq!(
        ab_names(&w.tools(&read).await),
        [
            "ab_get_experiment",
            "ab_get_flags",
            "ab_get_results",
            "ab_plan_sample",
            "ab_search_experiments"
        ]
    );
    let write = w
        .agent("sbx-write", &["ab-write"], SCOPES, review.clone())
        .await;
    assert_eq!(
        ab_names(&w.tools(&write).await),
        [
            "ab_propose_change",
            "ab_propose_experiment",
            "ab_submit_review"
        ]
    );

    // Without ab:write only the read tools are offered; without ab:read none are.
    let narrow = w
        .agent(
            "sbx-narrow",
            &["ab", "ab-write"],
            &["ab:read"],
            review.clone(),
        )
        .await;
    assert_eq!(ab_names(&w.tools(&narrow).await).len(), 5);
    let none = w
        .agent("sbx-none", &["ab", "ab-write"], &["tasks:read"], review)
        .await;
    assert!(ab_names(&w.tools(&none).await).is_empty());

    // A personal access token with every scope sees both toolsets.
    let body = body_json(send(&w.app, list(HOST, Some(&w.maya)), None).await).await;
    assert_eq!(ab_names(&body), AB_TOOLS);
}

#[tokio::test]
async fn an_agent_drafts_with_an_origin_task_and_a_persons_edit_clears_ai_drafted() {
    let w = World::new().await;
    let agent = w
        .full_agent("sbx-draft", json!({"*": {"mode": "direct"}}))
        .await;
    let task = w.task().await;

    // The task is required.
    let body = w
        .call_as(
            &agent,
            "ab_propose_experiment",
            json!({"title": "Annual plan first", "surface": "web", "idempotency_key": "d-0"}),
        )
        .await;
    assert_eq!(error_code(&body), "validation_failed", "{body}");
    assert!(error_text(&body).contains("/origin_task"), "{body}");

    let args = json!({"title": "Annual plan first", "hypothesis": "If the annual plan is first then more teams upgrade because it is cheaper.", "origin_task": task, "surface": "web", "idempotency_key": "d-1"});
    let body = w
        .call_as(&agent, "ab_propose_experiment", args.clone())
        .await;
    let made = ok_content(&body).clone();
    assert_eq!(made["status"], "applied", "{body}");
    assert_eq!(made["experiment_status"], "draft");
    assert_eq!(made["ai_drafted"], true);
    let key = made["ref"].as_str().unwrap().to_owned();
    assert_eq!(w.experiment(&key).await["ai_drafted"], true);

    // Replay: the same call returns the same draft; another request under the key is refused.
    let again = w.call_as(&agent, "ab_propose_experiment", args).await;
    assert_eq!(ok_content(&again), &made);
    let reused = w
        .call_as(
            &agent,
            "ab_propose_experiment",
            json!({"title": "Something else", "origin_task": task, "idempotency_key": "d-1"}),
        )
        .await;
    assert_eq!(error_code(&reused), "idempotency_key_reused");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM experiments.experiment")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 1);

    // The agent updates its own draft, naming the version it read; it stays ai_drafted.
    let body = w
        .call_as(
            &agent,
            "ab_propose_experiment",
            json!({"experiment": key, "expected_version": made["version"], "title": "Annual plan first (v2)", "idempotency_key": "d-2"}),
        )
        .await;
    let updated = ok_content(&body).clone();
    assert_eq!(updated["ai_drafted"], true, "{body}");
    let body = w
        .call_as(
            &agent,
            "ab_propose_experiment",
            json!({"experiment": key, "title": "no version", "idempotency_key": "d-3"}),
        )
        .await;
    assert_eq!(error_code(&body), "precondition_required", "{body}");

    // A person's edit clears the mark.
    let body = w
        .pat(
            &w.tom,
            "ab_propose_experiment",
            json!({"experiment": key, "expected_version": updated["version"], "hypothesis": "If the annual plan is first then upgrades rise because it is cheaper.", "idempotency_key": "p-1"}),
        )
        .await;
    assert_eq!(ok_content(&body)["ai_drafted"], false, "{body}");
    assert_eq!(w.experiment(&key).await["ai_drafted"], false);
}

/// An agent changes a live experiment only through a proposal.
#[tokio::test]
async fn an_agent_cannot_edit_a_running_experiment_directly() {
    let w = World::new().await;
    let key = w.running("Annual plan first", "annual-first").await;
    let agent = w
        .full_agent("sbx-live", json!({"*": {"mode": "direct"}}))
        .await;
    let before = w.experiment(&key).await;
    let payloads = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM experiments.payload")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap()
    };
    let payloads_before = payloads().await;

    let body = w
        .call_as(
            &agent,
            "ab_propose_experiment",
            json!({"experiment": key, "expected_version": before["version"], "hypothesis": "If we lead with the annual plan then more people pay yearly because it is cheaper", "idempotency_key": "live-1"}),
        )
        .await;
    assert_eq!(error_code(&body), "conflict", "{body}");
    assert!(error_text(&body).contains("ab.propose_change"), "{body}");
    let after = w.experiment(&key).await;
    assert_eq!(after["version"], before["version"]);
    assert_eq!(after["hypothesis"], before["hypothesis"]);
    assert_eq!(payloads().await, payloads_before);

    // A person keeps the right to adjust it.
    let body = w
        .pat(
            &w.tom,
            "ab_propose_experiment",
            json!({"experiment": key, "expected_version": before["version"], "hypothesis": "If we lead with the annual plan then more people pay yearly because it is cheaper", "idempotency_key": "live-2"}),
        )
        .await;
    assert_eq!(ok_content(&body)["status"], "applied", "{body}");
}

#[tokio::test]
async fn submit_review_moves_to_review_and_never_approves() {
    let w = World::new().await;
    let task = w.task().await;
    let key = w.draft(&task, "Annual plan first").await["ref"]
        .as_str()
        .unwrap()
        .to_owned();
    let agent = w
        .full_agent("sbx-submit", json!({"*": {"mode": "direct"}}))
        .await;
    let version = w.experiment(&key).await["version"].clone();

    // The checklist is not done yet: the submission names what is missing.
    let body = w
        .call_as(
            &agent,
            "ab_submit_review",
            json!({"experiment": key, "expected_version": version, "idempotency_key": "s-0"}),
        )
        .await;
    assert_eq!(error_code(&body), "validation_failed", "{body}");
    assert!(error_text(&body).contains("/checklist/"), "{body}");

    w.ready(&key, "annual-first").await;
    // Even where a person's submission would be the approval, an agent's is not.
    w.setting("ab.self_approval", json!("no_review")).await;
    let version = w.experiment(&key).await["version"].clone();
    let body = w
        .call_as(
            &agent,
            "ab_submit_review",
            json!({"experiment": key, "expected_version": version, "idempotency_key": "s-1", "reason": "Ready for review"}),
        )
        .await;
    let sent = ok_content(&body).clone();
    assert_eq!(sent["experiment_status"], "review", "{body}");
    assert_eq!(sent["review_state"], "pending");
    let e = w.experiment(&key).await;
    assert_eq!(e["status"], "review");
    assert_eq!(e["review_state"], "pending");
    assert!(e["approved_by"].is_null(), "{e}");
    // Replay returns the first result.
    let again = w
        .call_as(
            &agent,
            "ab_submit_review",
            json!({"experiment": key, "expected_version": version, "idempotency_key": "s-1", "reason": "Ready for review"}),
        )
        .await;
    assert_eq!(ok_content(&again), &sent);
    // And the agent has no way to start it.
    let started = w
        .call_as(
            &agent,
            "ab_propose_change",
            json!({"op": "start", "expected_version": 1, "idempotency_key": "s-2"}),
        )
        .await;
    assert!(
        started["error"].is_object() || started["result"]["isError"] == true,
        "{started}"
    );
}

#[tokio::test]
async fn the_read_tools_answer_by_name_and_within_the_budget() {
    let w = World::new().await;
    let key = w.running("Annual plan first", "annual-first").await;
    let agent = w
        .agent(
            "sbx-read",
            &["ab"],
            SCOPES,
            json!({"*": {"mode": "review"}}),
        )
        .await;

    let body = w
        .call_as(
            &agent,
            "ab_search_experiments",
            json!({"status": ["running"], "owner": "@me"}),
        )
        .await;
    let page = ok_content(&body);
    // @me is the agent's accountable user (Tom), who owns it.
    assert_eq!(page["items"][0]["key"], key, "{body}");
    assert!(page["items"][0]["owner"]["name"].is_string());
    assert!(page["items"][0]["owner"].get("id").is_none());
    for q in [
        json!({"view": "running"}),
        json!({"text": "Annual"}),
        json!({"surface": "web", "has_alert": false}),
        json!({"origin_task": "T-1"}),
        json!({"metric": "Upgrade rate"}),
    ] {
        let body = w.call_as(&agent, "ab_search_experiments", q.clone()).await;
        assert!(body["result"]["isError"] != true, "{q}: {body}");
    }
    let body = w
        .call_as(&agent, "ab_search_experiments", json!({"view": "past"}))
        .await;
    assert!(ok_content(&body)["items"].as_array().unwrap().is_empty());

    let body = w
        .call_as(&agent, "ab_get_experiment", json!({"experiment": key}))
        .await;
    let e = ok_content(&body);
    assert_eq!(e["status"], "running");
    assert_eq!(e["variants"].as_array().unwrap().len(), 2);
    assert!(e["approved_by"]["name"].is_string(), "{e}");
    assert!(e.get("id").is_none());

    let body = w
        .call_as(&agent, "ab_get_results", json!({"experiment": key}))
        .await;
    let r = ok_content(&body);
    assert_eq!(r["experiment"], key);
    assert!(r["snapshots"].is_array() && r["alerts"].is_array(), "{r}");

    // The PRD's example: `wrapt ab plan --baseline 0.0407 --mde 0.13`.
    let body = w
        .call_as(
            &agent,
            "ab_plan_sample",
            json!({"baseline": 0.0407, "mde_rel": 0.13, "metric_type": "conversion", "eligible_units_per_day": 1500}),
        )
        .await;
    let plan = ok_content(&body);
    assert!(plan["units_per_arm"][0].as_u64().unwrap() > 1000, "{plan}");
    assert!(plan["applied_to"].is_null());
    // Without eligible_units_per_day: sizes, no duration.
    let body = w
        .call_as(
            &agent,
            "ab_plan_sample",
            json!({"baseline": 0.0407, "mde_rel": 0.13, "metric_type": "conversion"}),
        )
        .await;
    let plan = ok_content(&body);
    assert!(plan["units_per_arm"][0].as_u64().unwrap() > 1000, "{plan}");
    assert!(
        plan["duration_days"].is_null() && plan["weeks"].is_null(),
        "{plan}"
    );
    assert!(
        plan["warning"]
            .as_str()
            .unwrap()
            .contains("eligible units per day"),
        "{plan}"
    );
    // The planner never writes: naming an experiment is refused.
    let body = w
        .call_as(
            &agent,
            "ab_plan_sample",
            json!({"baseline": 0.04, "mde_rel": 0.1, "experiment": key}),
        )
        .await;
    assert!(
        body["error"].is_object() || body["result"]["isError"] == true,
        "{body}"
    );

    let body = w
        .call_as(
            &agent,
            "ab_get_flags",
            json!({"flag": "annual-first", "environment": "production"}),
        )
        .await;
    let f = ok_content(&body);
    assert_eq!(f["slug"], "annual-first");
    assert_eq!(f["environments"].as_array().unwrap().len(), 1);
    assert_eq!(f["environments"][0]["environment"], "production");
    assert!(f["owner"]["name"].is_string());
    let body = w.call_as(&agent, "ab_get_flags", json!({})).await;
    let list = ok_content(&body);
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    assert!(list["items"][0].get("environments").is_none());

    // A write tool is not offered to a read-only grant.
    let body = w
        .call_as(
            &agent,
            "ab_submit_review",
            json!({"experiment": key, "idempotency_key": "x"}),
        )
        .await;
    assert!(
        body["error"].is_object() || body["result"]["isError"] == true,
        "{body}"
    );
}

#[tokio::test]
async fn long_results_stay_within_the_budget_and_continue() {
    let w = World::new().await;
    let task = w.task().await;
    let long = "A long experiment title for the registry ".repeat(4);
    for n in 0..60 {
        w.draft(&task, &format!("{n:02} {long}")).await;
    }
    let mut seen = 0;
    let mut cursor = Value::Null;
    let mut pages = 0;
    loop {
        let body = w
            .pat(
                &w.maya,
                "ab_search_experiments",
                json!({"limit": 100, "cursor": cursor}),
            )
            .await;
        let page = ok_content(&body);
        assert!(chars(page) <= BUDGET, "{}", chars(page));
        seen += page["items"].as_array().unwrap().len();
        pages += 1;
        if page["next_cursor"].is_null() {
            break;
        }
        cursor = page["next_cursor"].clone();
        assert!(pages < 20);
    }
    assert!(pages > 1);
    assert_eq!(seen, 60);
}

/// The proposal an `ab_propose_change` call made, or a failure.
fn proposed(body: &Value) -> String {
    let held = ok_content(body);
    assert_eq!(held["status"], "proposed", "{body}");
    let key = held["proposal"].as_str().unwrap().to_owned();
    assert!(key.starts_with("PC-"), "{body}");
    assert_eq!(held["review_url"], format!("/review/{key}"));
    key
}

#[tokio::test]
async fn an_agents_changes_become_proposals_that_a_person_applies_and_the_flag_ones_revert() {
    let w = World::new().await;
    let key = w.running("Annual plan first", "annual-first").await;
    let agent = w
        .full_agent("sbx-review", json!({"*": {"mode": "review"}}))
        .await;
    let before = w.experiment(&key).await;
    let version = before["version"].clone();

    // An extension: a PC- proposal whose diff shows the change and the current result.
    let extend = json!({"op": "extend", "experiment": key, "end_at": "2026-12-20T00:00:00Z", "reason": "Traffic is lower than planned.", "expected_version": version, "idempotency_key": "c-extend"});
    let body = w.call_as(&agent, "ab_propose_change", extend.clone()).await;
    let extend_pc = proposed(&body);
    assert_eq!(w.experiment(&key).await["end_at"], before["end_at"]);
    let p = w.proposal(&extend_pc).await;
    assert_eq!(p["kind"], "ab.change");
    assert_eq!(p["state"], "pending");
    let rows = p["diff"]["rows"].as_array().unwrap();
    let end = rows.iter().find(|r| r["field"] == "end_at").unwrap();
    assert_eq!(end["after"], "2026-12-20T00:00:00Z");
    assert!(rows.iter().any(|r| r["field"] == "primary_result"), "{p}");
    // Replay returns the same proposal.
    let replay = w.call_as(&agent, "ab_propose_change", extend).await;
    assert_eq!(ok_content(&replay)["proposal"], extend_pc);

    // A re-plan, a stop and a decision are proposals too.
    let replan = proposed(
        &w.call_as(&agent, "ab_propose_change", json!({"op": "replan", "experiment": key, "planned_units_per_arm": 9000, "reason": "Lower baseline.", "expected_version": version, "idempotency_key": "c-replan"})).await,
    );
    let stop = proposed(
        &w.call_as(&agent, "ab_propose_change", json!({"op": "stop", "experiment": key, "stop_reason": "business", "text": "Pricing page redesign", "reason": "Priorities changed.", "expected_version": version, "idempotency_key": "c-stop"})).await,
    );
    let decide = proposed(
        &w.call_as(&agent, "ab_propose_change", json!({"op": "decide", "experiment": key, "outcome": "rollback", "reason": "Guardrail trend.", "early_decision_reason": "Board deadline.", "expected_version": version, "idempotency_key": "c-decide"})).await,
    );
    let after = w.experiment(&key).await;
    assert_eq!(after["status"], "running");
    assert_eq!(after["version"], version);

    // A missing version is refused before anything is stored.
    let body = w
        .call_as(&agent, "ab_propose_change", json!({"op": "stop", "experiment": key, "stop_reason": "business", "idempotency_key": "c-nover"}))
        .await;
    assert!(
        body["error"].is_object() || body["result"]["isError"] == true,
        "{body}"
    );

    // Applying runs the same service path as the approving person.
    let (s, b) = w.decide(&extend_pc, "approve").await;
    assert_eq!((s, b["state"].as_str()), (200, Some("applied")), "{b}");
    let e = w.experiment(&key).await;
    assert_eq!(e["end_at"], "2026-12-20T00:00:00Z");
    // The re-plan was written against the version before the extension: it is stale.
    let (s, b) = w.decide(&replan, "approve").await;
    assert_ne!(s, 200, "{b}");
    assert_eq!(
        w.experiment(&key).await["planned_units_per_arm"],
        before["planned_units_per_arm"]
    );
    // The stop was too, so propose it again against the current version, and approve it.
    let fresh = w.experiment(&key).await;
    let stop2 = proposed(
        &w.call_as(&agent, "ab_propose_change", json!({"op": "stop", "experiment": key, "stop_reason": "business", "reason": "Priorities changed.", "expected_version": fresh["version"], "idempotency_key": "c-stop2"})).await,
    );
    let _ = (stop, decide);
    let (s, b) = w.decide(&stop2, "approve").await;
    assert_eq!((s, b["state"].as_str()), (200, Some("applied")), "{b}");
    assert_eq!(w.experiment(&key).await["status"], "stopped");
    // A stop does not revert.
    let (s, b) = w.decide(&stop2, "revert").await;
    assert_eq!(s, 409, "{b}");
    assert_eq!(w.experiment(&key).await["status"], "stopped");

    // Flags: rules and the kill switch, applied and reverted.
    let flag = w.flag("annual-first", "staging").await;
    let rules = proposed(
        &w.call_as(&agent, "ab_propose_change", json!({"op": "flag_rules", "flag": "annual-first", "environment": "staging", "rules": [{"kind": "rollout", "value": true, "coverage": 0.25}], "reason": "Try it on staging.", "expected_version": flag["version"], "idempotency_key": "c-rules"})).await,
    );
    let hand = |flag: &Value| flag["environments"][0]["rules"].as_array().unwrap().len();
    assert_eq!(hand(&w.flag("annual-first", "staging").await), 0);
    let (s, b) = w.decide(&rules, "approve").await;
    assert_eq!((s, b["state"].as_str()), (200, Some("applied")), "{b}");
    assert_eq!(hand(&w.flag("annual-first", "staging").await), 1);
    let (s, b) = w.decide(&rules, "revert").await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(hand(&w.flag("annual-first", "staging").await), 0);

    let flag = w.flag("annual-first", "staging").await;
    let kill = proposed(
        &w.call_as(&agent, "ab_propose_change", json!({"op": "flag_state", "flag": "annual-first", "environment": "staging", "action": "kill", "reason": "Incident on staging.", "expected_version": flag["version"], "idempotency_key": "c-kill"})).await,
    );
    assert_eq!(w.flag("annual-first", "staging").await["killed"], false);
    let (s, b) = w.decide(&kill, "approve").await;
    assert_eq!((s, b["state"].as_str()), (200, Some("applied")), "{b}");
    assert_eq!(w.flag("annual-first", "staging").await["killed"], true);
    let (s, b) = w.decide(&kill, "revert").await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(w.flag("annual-first", "staging").await["killed"], false);
}

#[tokio::test]
async fn every_change_is_held_for_review_whatever_the_grant_policy_or_the_route() {
    let w = World::new().await;
    let key = w.running("Annual plan first", "annual-first").await;
    let before = w.experiment(&key).await;
    let flag = w.flag("annual-first", "staging").await;
    let version = before["version"].clone();

    let changes = |tag: &str| {
        vec![
            json!({"op": "extend", "experiment": key, "end_at": "2026-12-20T00:00:00Z", "reason": "Slow traffic.", "expected_version": version, "idempotency_key": format!("{tag}-extend")}),
            json!({"op": "replan", "experiment": key, "planned_units_per_arm": 9000, "reason": "Lower baseline.", "expected_version": version, "idempotency_key": format!("{tag}-replan")}),
            json!({"op": "stop", "experiment": key, "stop_reason": "business", "reason": "Priorities.", "expected_version": version, "idempotency_key": format!("{tag}-stop")}),
            json!({"op": "decide", "experiment": key, "outcome": "iterate", "reason": "Another round.", "early_decision_reason": "Board deadline.", "expected_version": version, "idempotency_key": format!("{tag}-decide")}),
            json!({"op": "flag_rules", "flag": "annual-first", "environment": "staging", "rules": [{"kind": "force", "value": true}], "reason": "Ship on staging.", "expected_version": flag["version"], "idempotency_key": format!("{tag}-rules")}),
            json!({"op": "flag_state", "flag": "annual-first", "environment": "staging", "action": "kill", "reason": "Incident.", "expected_version": flag["version"], "idempotency_key": format!("{tag}-kill")}),
        ]
    };
    for (tag, policies) in [
        ("direct", json!({"*": {"mode": "direct"}})),
        (
            "above",
            json!({"*": {"mode": "direct_above", "min_confidence": 0.1}}),
        ),
        ("ab", json!({"ab:write": {"mode": "direct"}})),
    ] {
        let agent = w.full_agent(&format!("sbx-{tag}"), policies).await;
        for args in changes(tag) {
            let op = args["op"].as_str().unwrap().to_owned();
            let body = w.call_as(&agent, "ab_propose_change", args).await;
            let held = ok_content(&body);
            assert_eq!(held["status"], "proposed", "{tag} {op}: {body}");
            let proposal = w.proposal(held["proposal"].as_str().unwrap()).await;
            assert_eq!(proposal["state"], "pending", "{tag} {op}: {proposal}");
        }
        // Nothing changed.
        let now = w.experiment(&key).await;
        assert_eq!(now["version"], version, "{tag}");
        assert_eq!(now["status"], "running");
        assert_eq!(w.flag("annual-first", "staging").await["killed"], false);
        assert_eq!(
            w.flag("annual-first", "staging").await["version"],
            flag["version"]
        );
    }

    // The generic review API cannot be used to get around the floor either.
    let agent = w
        .full_agent("sbx-generic", json!({"*": {"mode": "direct"}}))
        .await;
    for (n, payload) in [
        json!({"op": "stop", "input": {"reason": "business"}}),
        json!({"op": "extend", "input": {"end_at": "2026-12-20T00:00:00Z", "reason": "Slow traffic."}}),
    ]
    .into_iter()
    .enumerate()
    {
        let body = w
            .call_as(
                &agent,
                "review_propose",
                json!({"kind": "ab.change", "target": key, "base_version": version, "payload": payload, "idempotency_key": format!("generic-{n}")}),
            )
            .await;
        let held = ok_content(&body);
        assert_eq!(held["state"], "pending", "{body}");
        assert_ne!(held["state"], "applied");
    }
    let (s, b) = w
        .rest(
            &w.tom,
            "POST",
            "/api/v1/review/proposals",
            &[],
            Some(json!({"kind": "ab.change", "target_ref": key, "payload": {"op": "stop", "base_version": version, "input": {"reason": "business"}}, "idempotency_key": "generic-rest"})),
        )
        .await;
    assert_eq!(s, 201, "{b}");
    assert_eq!(b["state"], "pending", "{b}");
    let now = w.experiment(&key).await;
    assert_eq!(
        (now["status"].as_str(), &now["version"]),
        (Some("running"), &version)
    );
}
