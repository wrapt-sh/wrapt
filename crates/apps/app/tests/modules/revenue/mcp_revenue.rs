//! The Revenue agent surface through the assembled gateway and the real review gate (DT7c J1,
//! D18): which tools a caller sees, `revenue_propose_change` always held for review, and approval
//! applying the mapping or the MRR override as the approving revenue admin. Needs
//! `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CLICKHOUSE_*` (the tests skip without them, and
//! fail under `CI`): the subscription an override names is read from `revenue_raw`.
//!
//! Fictional data only: source `toucan`, ids with the `DT7cJ1` infix.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::http::StatusCode;
use serde_json::{Value, json};
use support::mcp::{self, AgentCreds, AgentProfile, call, list, ok_content, tool_names};
use support::people::Person;
use support::{MAYA, TOM, TestApp, body_json, send, session_cx, sign_in};
use uuid::Uuid;
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_clickhouse::ClickHouse;
use wrapt_clickhouse::migrate::run;
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_core::principal::DataClass;
use wrapt_http::{HttpApp, ratelimit::RateQuota};
use wrapt_identity::GrantTarget;
use wrapt_revenue_clickhouse::SCHEMA;
use wrapt_testkit::TestDb;

const HOST: &str = "localhost:5173";
const SANDBOX_HOST: &str = "localhost:8081";
const READ_TOOLS: [&str; 6] = [
    "revenue_get_summary",
    "revenue_list_movements",
    "revenue_get_cohorts",
    "revenue_get_cashflow",
    "revenue_search_customers",
    "revenue_get_customer",
];
const SCOPES: &[&str] = &[
    "revenue:read",
    "revenue:write",
    "review:read",
    "review:write",
];
const SUB: &str = "sub_DT7cJ1Sub01";
const CUS: &str = "cus_DT7cJ1Cus01";

struct World {
    t: TestApp,
    app: HttpApp,
    sandbox: HttpApp,
    handle: ClickHouse,
    maya: Person,
    tom: Person,
    source: Uuid,
    _ch: TestClickHouse,
}

impl World {
    async fn new(name: &str) -> Option<Self> {
        let ch = TestClickHouse::require(name)?;
        ch.ensure_dict_user().await;
        let dbs = ch.databases(&["revenue_raw", "revenue_dict", "revenue_api"]);
        let handle = ch.handle(dbs);
        let test = TestDb::new().await.unwrap();
        support::grant_platform_roles(&test).await;
        let mut cfg = support::config(
            &test,
            &[("WRAPT__SERVER__SANDBOX_LISTEN", "127.0.0.1:8081")],
        );
        cfg.http.rate_limits.token = RateQuota::new(1000, 1, 1000);
        cfg.http.rate_limits.agent_write = RateQuota::new(1000, 1, 1000);
        cfg.http.rate_limits.agent = RateQuota::new(1000, 1, 1000);
        let clock = wrapt_testkit::manual_clock();
        let app = Box::pin(build_with(
            cfg,
            ProcessRole::Server,
            Overrides {
                db: Some(support::app_pool(&test).await),
                clickhouse: Some(handle.clone()),
                clock: Some(clock.clone()),
                ..Overrides::default()
            },
        ))
        .await
        .unwrap();
        let handle = app.platform.clickhouse.clone().expect("the handle");
        let spec = app
            .clickhouse_schemas
            .iter()
            .copied()
            .find(|s| s.owner == SCHEMA.owner)
            .expect("the revenue schema is registered");
        run(&handle, &spec, handle.databases(), &ch.lock())
            .await
            .unwrap();
        let t = TestApp { test, app, clock };
        let cx = wrapt_core::Ctx::system("mcp.revenue.tests", t.clock.clone());
        t.app
            .platform
            .graph
            .sync_registry(&t.app.platform.db, &cx)
            .await
            .unwrap();
        support::sync_jobs(&t).await;
        support::load_fixture_people(&t).await;
        let http = support::http_app(&t);
        let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
        // Both people hold the revenue class; Maya is the admin who approves.
        for user in [MAYA, TOM] {
            t.app
                .platform
                .identity
                .grant_data_class(
                    &session_cx(&t, MAYA, wrapt_core::principal::Role::Admin, 60),
                    GrantTarget::User(user),
                    DataClass::Revenue,
                    "fixture",
                    None,
                )
                .await
                .unwrap();
        }
        let maya = person(&t, &http, MAYA).await;
        let tom = person(&t, &http, TOM).await;
        let source = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, currency, reporting_timezone, project_id)
             VALUES ($1, 'toucan', 'toucan', $2, 'acct_DT7cJ1', '2026-01-28', 'usd', 'UTC', '01930000-0000-7000-8000-00000000de01')",
        )
        .bind(source)
        .bind(Uuid::now_v7())
        .execute(t.test.admin())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO revenue.customer_state (source_id, stripe_customer_id, mrr_cents, status, currency, revision_at)
             VALUES ($1, $2, 5000, 'paying', 'usd', now())",
        )
        .bind(source)
        .bind(CUS)
        .execute(t.test.admin())
        .await
        .unwrap();
        let raw = handle.databases().get("revenue_raw").unwrap().to_owned();
        handle
            .execute(&format!(
                "INSERT INTO {raw}.stripe_subscriptions (source_id, id, customer_id, payload, _fetched_at, _fetch_reason, _api_version)
                 VALUES ('toucan', '{SUB}', '{CUS}', '{{}}', now64(3), 'webhook', '2024-11-20.acacia')"
            ))
            .await
            .unwrap();
        // Stripe knows the customer too, so a link can be made.
        handle
            .execute(&format!(
                "INSERT INTO {raw}.stripe_customers (source_id, id, payload, _fetched_at, _fetch_reason, _api_version)
                 VALUES ('toucan', '{CUS}', '{{\"id\":\"{CUS}\",\"object\":\"customer\",\"name\":\"Kestrel Robotics\",\"metadata\":{{}}}}', now64(3), 'webhook', '2024-11-20.acacia')"
            ))
            .await
            .unwrap();
        Some(Self {
            t,
            app: http,
            sandbox,
            handle,
            maya,
            tom,
            source,
            _ch: ch,
        })
    }

    async fn agent(&self, name: &str, toolsets: &[&str], classes: &[&str]) -> AgentCreds {
        mcp::agent_with_subject(
            &self.t,
            TOM,
            name,
            "TH-1",
            AgentProfile {
                toolsets,
                scopes: SCOPES,
                data_classes: classes,
                resource_limit: None,
                // Even a direct grant is held for review.
                policies: json!({"*": {"mode": "direct"}}),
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

    /// A review request as `who`, with the version and idempotency key the review routes need.
    async fn review(&self, who: &Person, key: &str, action: &str, body: Value) -> (u16, Value) {
        let (status, proposal) = support::people::call(
            &self.app,
            who,
            "GET",
            &format!("/api/v1/review/proposals/{key}"),
            None,
        )
        .await;
        assert_eq!(status, 200, "{proposal}");
        let version = proposal["version"].as_u64().unwrap();
        let mut request = support::people::request(
            &who.cookie,
            &who.csrf,
            "POST",
            &format!("/api/v1/review/proposals/{key}:{action}"),
            Some(&body),
        );
        request
            .headers_mut()
            .insert("if-match", format!("\"{version}\"").parse().unwrap());
        request.headers_mut().insert(
            "idempotency-key",
            Uuid::now_v7().to_string().parse().unwrap(),
        );
        let response = send(&self.app, request, None).await;
        let status = response.status().as_u16();
        let bytes = http_body_util::BodyExt::collect(response.into_body())
            .await
            .unwrap()
            .to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn count(&self, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql)
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    async fn links(&self) -> i64 {
        self.count("SELECT count(*) FROM revenue.customer_link")
            .await
    }

    async fn overrides(&self) -> i64 {
        self.count("SELECT count(*) FROM revenue.mrr_override WHERE deleted_at IS NULL")
            .await
    }
}

async fn person(t: &TestApp, app: &HttpApp, user: wrapt_core::id::UserId) -> Person {
    let cookie = sign_in(app, user).await;
    let csrf = support::authenticate(t, &cookie).await.csrf_token.unwrap();
    Person {
        id: user,
        cookie,
        csrf,
    }
}

/// Maya's token for the revenue and CRM tools, with the revenue class.
async fn class_pat(w: &World) -> String {
    let scopes = [
        "revenue:read",
        "revenue:write",
        "crm:read",
        "crm:write",
        "review:read",
        "review:write",
        "dc:revenue",
    ];
    w.t.app
        .platform
        .identity
        .tokens()
        .create(
            &session_cx(&w.t, MAYA, wrapt_core::principal::Role::Admin, 60),
            wrapt_identity::CreatePat {
                name: "revenue tools".to_owned(),
                scopes: Some(scopes.map(|s| s.parse().unwrap()).to_vec()),
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
        .token
}

fn error_text(body: &Value) -> String {
    assert_eq!(body["result"]["isError"], true, "{body}");
    body["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn mapping(key: &str, company: &str) -> Value {
    json!({
        "kind": "mapping", "idempotency_key": key, "reason": "The invoice names the company",
        "source": "toucan", "customer_id": CUS, "company_key": company,
        "evidence": "Invoice in-DT7cJ1 is addressed to this company."
    })
}

fn override_of(key: &str, from: &str, to: Option<&str>, cents: i64) -> Value {
    json!({
        "kind": "mrr_override", "idempotency_key": key, "reason": "Invoiced by hand",
        "source": "toucan", "subscription_id": SUB, "mrr_cents": cents,
        "effective_from": from, "effective_to": to, "evidence": "Contract note"
    })
}

#[tokio::test]
async fn the_tools_follow_the_class_and_the_toolsets() {
    let Some(w) = World::new("mcp_rev_tools").await else {
        return;
    };
    let full = w
        .agent("sbx-full", &["revenue", "revenue-write"], &["revenue"])
        .await;
    let names = tool_names(&w.tools(&full).await);
    for tool in READ_TOOLS.iter().chain(&["revenue_propose_change"]) {
        assert!(names.contains(&(*tool).to_owned()), "{tool}: {names:?}");
    }

    // Read toolset only: no write tool. A missing class never hides a tool (the platform's rule);
    // the call fails with the class named.
    let reader = w.agent("sbx-read", &["revenue"], &["revenue"]).await;
    let names = tool_names(&w.tools(&reader).await);
    assert!(names.contains(&"revenue_get_summary".to_owned()));
    assert!(!names.contains(&"revenue_propose_change".to_owned()));
    let no_class = w
        .agent("sbx-noclass", &["revenue", "revenue-write"], &[])
        .await;
    let names = tool_names(&w.tools(&no_class).await);
    assert!(
        names.contains(&"revenue_get_summary".to_owned()),
        "{names:?}"
    );
    let refused = w.call_as(&no_class, "revenue_get_summary", json!({})).await;
    let text = error_text(&refused);
    assert!(
        text.contains("forbidden") && text.contains("dc:revenue"),
        "{text}"
    );
    let refused = w
        .call_as(&no_class, "revenue_propose_change", mapping("x", "C-1"))
        .await;
    assert!(error_text(&refused).contains("dc:revenue"), "{refused}");
    assert_eq!(w.links().await, 0);

    // A personal access token sees the tools; the class decides the call.
    let pat = mcp::pat(&w.t, MAYA).await;
    let body = body_json(send(&w.app, list(HOST, Some(&pat)), None).await).await;
    let names = tool_names(&body);
    for tool in READ_TOOLS.iter().chain(&["revenue_propose_change"]) {
        assert!(names.contains(&(*tool).to_owned()), "{tool}");
    }
    let refused = body_json(
        send(
            &w.app,
            call(HOST, Some(&pat), "revenue_get_summary", json!({})),
            None,
        )
        .await,
    )
    .await;
    assert!(error_text(&refused).contains("dc:revenue"), "{refused}");
    w.t.test.close().await.unwrap();
}

#[tokio::test]
async fn before_the_first_build_a_read_answers_revenue_unavailable() {
    let Some(w) = World::new("mcp_rev_reads").await else {
        return;
    };
    let agent = w.agent("sbx-reads", &["revenue"], &["revenue"]).await;
    let body = w.call_as(&agent, "revenue_get_summary", json!({})).await;
    let text = error_text(&body);
    assert!(text.contains("revenue_unavailable"), "{text}");
    let pat = class_pat(&w).await;
    let body = body_json(
        send(
            &w.app,
            call(HOST, Some(&pat), "revenue_search_customers", json!({})),
            None,
        )
        .await,
    )
    .await;
    assert!(error_text(&body).contains("revenue_unavailable"), "{body}");
    w.t.test.close().await.unwrap();
}

#[tokio::test]
async fn a_mapping_proposal_is_held_and_an_approving_admin_links_the_customer() {
    let Some(w) = World::new("mcp_rev_mapping").await else {
        return;
    };
    let pat = mcp::pat(&w.t, MAYA).await;
    let made = body_json(
        send(
            &w.app,
            call(
                HOST,
                Some(&pat),
                "crm_upsert_company",
                json!({"name": "Kestrel Robotics", "idempotency_key": "co-1"}),
            ),
            None,
        )
        .await,
    )
    .await;
    let company = ok_content(&made)["ref"].as_str().unwrap().to_owned();
    let agent = w
        .agent("sbx-map", &["revenue", "revenue-write"], &["revenue"])
        .await;

    // Held for review although the grant says direct; nothing is written.
    let body = w
        .call_as(&agent, "revenue_propose_change", mapping("map-1", &company))
        .await;
    let held = ok_content(&body);
    assert_eq!(held["status"], "proposed", "{body}");
    let first = held["proposal"].as_str().unwrap().to_owned();
    assert_eq!(held["review_url"], format!("/review/{first}"));
    assert_eq!(w.links().await, 0);
    // The same key replays the same proposal.
    let again = w
        .call_as(&agent, "revenue_propose_change", mapping("map-1", &company))
        .await;
    assert_eq!(ok_content(&again)["proposal"], first.as_str());

    // Rejecting writes nothing.
    let (status, body) = w
        .review(&w.maya, &first, "reject", json!({"reason_code": "wrong"}))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(w.links().await, 0);

    // A member who is the reviewer but not a revenue admin cannot approve.
    let body = w
        .call_as(&agent, "revenue_propose_change", mapping("map-2", &company))
        .await;
    let second = ok_content(&body)["proposal"].as_str().unwrap().to_owned();
    let (status, body) = w.review(&w.tom, &second, "approve", json!({})).await;
    assert_eq!(status, 403, "{body}");
    assert_eq!(w.links().await, 0);

    // The revenue admin approves: the link is manual and names the proposal.
    let (status, body) = w.review(&w.maya, &second, "approve", json!({})).await;
    assert_eq!(status, 200, "{body}");
    let row: (String, String, String) = sqlx::query_as(
        "SELECT company_key, company_method, created_via FROM revenue.customer_link
         WHERE stripe_customer_id = $1 AND valid_to IS NULL",
    )
    .bind(CUS)
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(
        row,
        (company.clone(), "manual".to_owned(), "manual".to_owned())
    );
    let evidence: Value = sqlx::query_scalar(
        "SELECT evidence FROM revenue.customer_link WHERE stripe_customer_id = $1 AND valid_to IS NULL",
    )
    .bind(CUS)
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(evidence["proposal"], second.as_str());
    // The agent cannot approve its own proposal, nor read the link away: only people decide.
    let _ = w.source;
    w.t.test.close().await.unwrap();
}

#[tokio::test]
async fn an_mrr_override_proposal_is_applied_on_approval_and_an_overlap_writes_nothing() {
    let Some(w) = World::new("mcp_rev_override").await else {
        return;
    };
    let agent = w
        .agent("sbx-ovr", &["revenue", "revenue-write"], &["revenue"])
        .await;
    let propose = |key: &'static str, from: &'static str, to: Option<&'static str>, cents: i64| {
        let agent = &agent;
        let w = &w;
        async move {
            w.call_as(
                agent,
                "revenue_propose_change",
                override_of(key, from, to, cents),
            )
            .await
        }
    };

    let body = propose(
        "o-1",
        "2026-11-01T00:00:00Z",
        Some("2026-12-01T00:00:00Z"),
        4200,
    )
    .await;
    assert_eq!(ok_content(&body)["status"], "proposed", "{body}");
    let first = ok_content(&body)["proposal"].as_str().unwrap().to_owned();
    // An overlapping range proposed before the first is approved is still valid on its own.
    let body = propose("o-2", "2026-11-15T00:00:00Z", None, 100).await;
    let clash = ok_content(&body)["proposal"].as_str().unwrap().to_owned();
    assert_eq!(w.overrides().await, 0);

    // Rejection writes nothing.
    let body = propose("o-3", "2027-01-01T00:00:00Z", None, 900).await;
    let rejected = ok_content(&body)["proposal"].as_str().unwrap().to_owned();
    let (status, body) = w
        .review(
            &w.maya,
            &rejected,
            "reject",
            json!({"reason_code": "wrong"}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(w.overrides().await, 0);

    // The member reviewer is refused; the revenue admin approves.
    let (status, body) = w.review(&w.tom, &first, "approve", json!({})).await;
    assert_eq!(status, 403, "{body}");
    assert_eq!(w.overrides().await, 0);
    let pushes = w
        .count("SELECT count(*) FROM jobs.job WHERE kind = 'revenue.dict_push'")
        .await;
    let (status, body) = w.review(&w.maya, &first, "approve", json!({})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(w.overrides().await, 1);
    let row: (i64, String, String) = sqlx::query_as(
        "SELECT mrr_cents, stripe_customer_id, created_via FROM revenue.mrr_override WHERE deleted_at IS NULL",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(row, (4200, CUS.to_owned(), "proposal".to_owned()));
    assert!(
        w.count("SELECT count(*) FROM jobs.job WHERE kind = 'revenue.dict_push'")
            .await
            >= pushes.max(1)
    );

    // The overlapping proposal now fails with the reason, and nothing more is written.
    let (status, body) = w.review(&w.maya, &clash, "approve", json!({})).await;
    assert_eq!(status, 409, "{body}");
    assert!(body.to_string().contains("overlapping_override"), "{body}");
    assert_eq!(w.overrides().await, 1);
    let _ = &w.handle;
    w.t.test.close().await.unwrap();
}
