//! The Campaigns read tools through the assembled gateway (CM5 group B): exact tool lists per
//! profile, wire-name and description limits, ACL for a restricted campaign, the real
//! measurement service (CM3a), and the grants Threads and Loops issue in production (plan amendment A3). Needs
//! `WRAPT_TEST_DATABASE_URL`.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::documents;
use crate::support;

use std::sync::Arc;

use documents::{World, error_code};
use serde_json::{Value, json};
use support::{MAYA, mcp::ok_content};
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_plugins_api::PluginsService;

const READ_SCOPES: &[&str] = &[
    "campaigns:read",
    "search:read",
    "links:read",
    "threads:read",
];
const WRITE_SCOPES: &[&str] = &[
    "campaigns:read",
    "campaigns:write",
    "search:read",
    "review:read",
    "review:write",
    "links:read",
    "threads:read",
];
const WRITES: [&str; 14] = [
    "campaigns_add_task",
    "campaigns_create",
    "campaigns_create_link",
    "campaigns_import_attendees",
    "campaigns_launch",
    "campaigns_link_lead",
    "campaigns_log_feedback",
    "campaigns_propose_access",
    "campaigns_record_readout",
    "campaigns_record_spend",
    "campaigns_stop",
    "campaigns_unlink_lead",
    "campaigns_update",
    "campaigns_upsert_partner",
];
const READS: [&str; 6] = [
    "campaigns_get",
    "campaigns_leads",
    "campaigns_list",
    "campaigns_partners",
    "campaigns_performance",
    "campaigns_spend",
];

fn campaign_tools(body: &Value) -> Vec<String> {
    body["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .filter(|n| n.starts_with("campaigns_"))
        .collect()
}

async fn campaign(w: &World, body: Value) -> Value {
    w.rest("POST", "/api/v1/campaigns", Some(body)).await
}

#[tokio::test]
async fn tools_list_follows_the_toolsets() {
    let w = World::new().await;
    // The reads, the eight write tools of `campaigns-write` and the five partner-pipeline
    // tools of `campaigns-partners`.
    let all: Vec<&str> = {
        let mut v: Vec<&str> = READS.iter().chain(WRITES.iter()).copied().collect();
        v.sort_unstable();
        v
    };
    for (profile, sets, scopes, expected) in [
        (
            "campaigns_reader",
            vec!["campaigns"],
            READ_SCOPES.to_vec(),
            READS.to_vec(),
        ),
        (
            "campaigns_writer",
            vec!["campaigns", "campaigns-write", "campaigns-partners"],
            WRITE_SCOPES.to_vec(),
            all.clone(),
        ),
        (
            "campaigns_write_only",
            vec!["campaigns-write", "campaigns-partners"],
            WRITE_SCOPES.to_vec(),
            WRITES.to_vec(),
        ),
        (
            "without_campaigns",
            vec!["core"],
            READ_SCOPES.to_vec(),
            vec![],
        ),
    ] {
        let a = w.agent(profile, &sets, &scopes, "review", None).await;
        let body = w.agent_request(&a, "tools/list", None, json!({})).await;
        let mut names = campaign_tools(&body);
        names.sort();
        assert_eq!(names, expected, "{profile}");
    }
    // A person token lists the same six.
    let listed = w
        .agent_request(
            &w.agent(
                "campaigns_limits",
                &["campaigns"],
                READ_SCOPES,
                "review",
                None,
            )
            .await,
            "tools/list",
            None,
            json!({}),
        )
        .await;
    for tool in listed["result"]["tools"].as_array().unwrap() {
        let name = tool["name"].as_str().unwrap();
        if name.starts_with("campaigns_") {
            assert!(name.len() <= 48, "{name}");
            let description = tool["description"].as_str().unwrap();
            assert!(description.chars().count() <= 1000, "{name}");
            assert!(description.contains("product:read"), "{name}");
        }
    }
}

#[tokio::test]
async fn an_agent_reads_campaigns_and_a_restricted_one_is_invisible_to_a_non_member() {
    let w = World::new().await;
    let open = campaign(&w, json!({"name": "Fictional launch"})).await;
    let secret = campaign(
        &w,
        json!({"name": "Fictional secret", "visibility": "restricted"}),
    )
    .await;
    // The agent acts for Tom, who is not on the restricted campaign.
    let a = w
        .agent("campaigns_tom", &["campaigns"], READ_SCOPES, "review", None)
        .await;
    let listed = w.agent_call(&a, "campaigns_list", json!({})).await;
    let names: Vec<&str> = ok_content(&listed)["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Fictional launch"]);
    let got = w
        .agent_call(&a, "campaigns_get", json!({"key": open["key"]}))
        .await;
    assert_eq!(ok_content(&got)["campaign"]["name"], "Fictional launch");
    for tool in READS.iter().filter(|t| **t != "campaigns_list") {
        let hidden = w.agent_call(&a, tool, json!({"key": secret["key"]})).await;
        assert_eq!(error_code(&hidden), "not_found", "{tool}");
    }
    let spend = w
        .agent_call(&a, "campaigns_spend", json!({"key": open["key"]}))
        .await;
    assert_eq!(ok_content(&spend)["items"], json!([]));
}

#[tokio::test]
async fn performance_and_leads_answer_from_the_real_measurement_service() {
    let w = World::new().await;
    let open = campaign(&w, json!({"name": "Fictional launch"})).await;
    let a = w
        .agent("campaigns_nm", &["campaigns"], READ_SCOPES, "review", None)
        .await;
    let performance = w
        .agent_call(&a, "campaigns_performance", json!({"key": open["key"]}))
        .await;
    let performance = ok_content(&performance);
    assert_eq!(performance["revenue_hidden"], true);
    assert!(performance["measurement"].is_object(), "{performance}");
    assert!(performance["funnel"]["stages"].is_array(), "{performance}");
    let leads = w
        .agent_call(&a, "campaigns_leads", json!({"key": open["key"]}))
        .await;
    assert_eq!(ok_content(&leads)["items"], json!([]));
}

// ---- grants issued as production issues them (amendment A3) ----

/// The context of a loop run's grant issued with exactly what the engine's `prepare` puts in it
/// (`grant_parts` over the frozen tool list), resolved from its token as the sandbox listener does.
async fn loop_run_cx(t: &support::TestApp, subject: &str, sandbox: &str) -> Ctx {
    use wrapt_loops_api::{LoopClass, LoopDefinition, RunMode};

    let def = LoopDefinition {
        class: Some(LoopClass::Sandbox),
        instructions: "Look at the campaigns.".to_owned(),
        ..LoopDefinition::default()
    };
    let allowed = wrapt_loops::frozen_allowed_tools(&def);
    let (scopes, toolsets, policies) = wrapt_loops::grant_parts(
        &def,
        &allowed,
        RunMode::Normal,
        &json!({"*": {"mode": "deny"}}),
    );
    assert!(scopes.contains(&"campaigns:read".to_owned()), "{scopes:?}");
    assert!(toolsets.contains(&"campaigns".to_owned()), "{toolsets:?}");
    grant_cx(t, subject, sandbox, scopes, toolsets, policies).await
}

/// The context of a grant with these parts, issued by identity and resolved from its token as the
/// sandbox listener does.
async fn grant_cx(
    t: &support::TestApp,
    subject: &str,
    sandbox: &str,
    scopes: Vec<String>,
    toolsets: Vec<String>,
    policies: Value,
) -> Ctx {
    grant_cx_with(t, subject, sandbox, scopes, toolsets, policies, &[]).await
}

async fn grant_cx_with(
    t: &support::TestApp,
    subject: &str,
    sandbox: &str,
    scopes: Vec<String>,
    toolsets: Vec<String>,
    policies: Value,
    classes: &[&str],
) -> Ctx {
    use wrapt_core::auth::{Authenticator, Authorization, Credentials, Listener};
    use wrapt_db::Tx;
    use wrapt_identity::{Binding, NewAgentGrant};

    let cx = support::session_cx(t, MAYA, Role::Admin, 60);
    let expires_at = Timestamp::from_jiff(
        t.clock
            .now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(3600))
            .unwrap(),
    );
    let identity = &t.app.platform.identity;
    let mut tx = Tx::begin(&t.app.platform.db, wrapt_identity::SCHEMA, &cx)
        .await
        .unwrap();
    let grant = identity
        .agent_grants()
        .issue(
            &mut tx,
            &cx,
            NewAgentGrant {
                tools: None,
                on_behalf_of: MAYA,
                subject: subject.parse().unwrap(),
                scopes: scopes.iter().map(|s| s.parse().unwrap()).collect(),
                data_classes: classes.iter().map(|c| c.parse().unwrap()).collect(),
                resource_limit: None,
                toolsets,
                policies,
                binding: Binding::Sandbox,
                sandbox_id: Some(sandbox.to_owned()),
                expires_at,
                project_id: None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let system = Ctx::system("test", t.clock.clone());
    let token = identity
        .agent_grants()
        .mint_token(&system, grant.id)
        .await
        .unwrap()
        .token;
    let who = Authenticator::authenticate(
        identity,
        &Credentials {
            listener: Listener::Sandbox,
            session: None,
            authorization: Some(Authorization::Bearer(token)),
            client_ip: None,
            sandbox: Some(sandbox.to_owned()),
        },
    )
    .await
    .unwrap();
    let clock: Arc<dyn Clock> = t.clock.clone();
    Ctx::builder(who.actor(), (*who.principal).clone(), clock)
        .build()
        .unwrap()
}

#[tokio::test]
async fn a_loop_run_grant_as_the_engine_issues_it_lists_and_calls_campaigns_get() {
    let w = World::new().await;
    let open = campaign(&w, json!({"name": "Fictional launch"})).await;
    let key = open["key"].as_str().unwrap().to_owned();
    let own = loop_run_cx(&w.t, "L-1/run-1", "sbx-campaigns").await;
    let tools = &w.t.app.platform.tools;
    let names: Vec<String> = tools
        .tools(&own)
        .await
        .into_iter()
        .map(|i| i.wire_name)
        .collect();
    for read in READS {
        assert!(names.contains(&read.to_owned()), "{read} in {names:?}");
    }
    let got = tools
        .call(&own, "campaigns_get", json!({"key": key}))
        .await
        .unwrap();
    assert_eq!(got.value["campaign"]["name"], "Fictional launch");
    let listed = tools.call(&own, "campaigns_list", json!({})).await.unwrap();
    assert_eq!(listed.value["items"][0]["key"], key.as_str());
}

// ---- the Loop templates of CM5 (D4) ----

#[tokio::test]
async fn every_tool_a_campaigns_template_writes_exists_in_its_toolset_and_is_a_direct_class() {
    let w = World::new().await;
    let (status, templates) = w
        .rest_as(&w.token, "GET", "/api/v1/loop-templates", None, &[])
        .await;
    assert_eq!(status, 200, "{templates}");
    let ours: Vec<&Value> = templates["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["id"].as_str().unwrap().starts_with("campaigns_"))
        .collect();
    let ids: Vec<&str> = ours.iter().map(|t| t["id"].as_str().unwrap()).collect();
    assert_eq!(
        ids,
        [
            "campaigns_lead_routing",
            "campaigns_pacing_digest",
            "campaigns_partner_pipeline",
            "campaigns_readout_draft"
        ]
    );
    // The module is live, so no template misses it.
    for t in &ours {
        assert!(
            !t["missing"].to_string().contains("module campaigns"),
            "{t}"
        );
    }
    // The tools each toolset lists.
    let mut by_set: Vec<(&str, Vec<String>)> = Vec::new();
    for set in ["campaigns-write", "campaigns-partners"] {
        let a = w
            .agent(&format!("tpl_{set}"), &[set], WRITE_SCOPES, "review", None)
            .await;
        let body = w.agent_request(&a, "tools/list", None, json!({})).await;
        by_set.push((set, campaign_tools(&body)));
    }
    // Owner policy: direct classes only, so never launch, stop, spend, or a commitment tool.
    let direct = [
        "campaigns_add_task",
        "campaigns_create_link",
        "campaigns_link_lead",
        "campaigns_unlink_lead",
        "campaigns_upsert_partner",
        "campaigns_log_feedback",
        "campaigns_record_readout",
    ];
    for t in ours {
        for tool in t["writes"].as_array().unwrap() {
            let tool = tool.as_str().unwrap();
            let Some(name) = tool.strip_prefix("campaigns.") else {
                continue;
            };
            let wire = format!("campaigns_{name}");
            assert!(
                by_set.iter().any(|(_, tools)| tools.contains(&wire)),
                "{tool} is in no campaigns toolset"
            );
            assert!(
                direct.contains(&wire.as_str()),
                "{tool} is not a direct class"
            );
        }
    }
    // The partner-pipeline tools live in campaigns-partners, the rest in campaigns-write.
    let mut partner_tools = by_set[1].1.clone();
    partner_tools.sort();
    assert_eq!(
        partner_tools,
        [
            "campaigns_import_attendees",
            "campaigns_link_lead",
            "campaigns_log_feedback",
            "campaigns_propose_access",
            "campaigns_unlink_lead",
            "campaigns_upsert_partner"
        ]
    );
    assert!(by_set[0].1.contains(&"campaigns_record_readout".to_owned()));
}

// ---- review findings 8 and 9 of the CM5 pull request ----

/// A Thread's grant issued from the access Threads gives in production (`access_for` over the
/// company modules the app configures).
async fn thread_cx(t: &support::TestApp, subject: &str, sandbox: &str) -> Ctx {
    use wrapt_threads_api::DataSource;

    let access = wrapt_threads::grants::access_for(
        &[
            DataSource::Tasks,
            DataSource::Notes,
            DataSource::Boards,
            DataSource::Campaigns,
        ],
        &[],
    );
    grant_cx(
        t,
        subject,
        sandbox,
        access.scopes,
        access.toolsets,
        access.policies,
    )
    .await
}

#[tokio::test]
async fn a_production_thread_grant_validates_a_goal_through_the_catalog() {
    let w = World::new().await;
    let (status, metric) = w
        .rest_as(
            &w.token,
            "POST",
            "/api/v1/analytics/catalog/metrics",
            Some(json!({"spec": {
                "slug": "visitors_who_sign_up", "name": "Fictional signups", "source": "product",
                "namespace": "toucan", "type": "unique", "unit": "user",
                "event": "workspace_created",
                "experiment": {"window": {"from": "exposure", "length": "14d"}},
            }})),
            &[],
        )
        .await;
    assert_eq!(status, 201, "{metric}");
    let own = thread_cx(&w.t, "TH-1", "sbx-goal").await;
    let out =
        w.t.app
            .platform
            .tools
            .call(
                &own,
                "campaigns_create",
                json!({
                    "idempotency_key": "plan-goal-1",
                    "plan": {
                        "name": "Fictional launch plan",
                        "goal": {"metric_key": "MET-1", "target": 100.0, "due_date": "2027-03-31"},
                    },
                }),
            )
            .await
            .unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(out.value["status"], "proposed", "{}", out.value);
}

#[tokio::test]
async fn the_lead_routing_grant_adds_a_task_and_reaches_the_lead_tool() {
    use wrapt_loops_api::{LoopClass, LoopDefinition, OutputPolicyMode, RunMode};

    let w = World::new().await;
    let made = campaign(&w, json!({"name": "Fictional routing"})).await;
    let key = made["key"].as_str().unwrap().to_owned();
    let mut def = LoopDefinition {
        class: Some(LoopClass::Agent),
        instructions: "Route the lead.".to_owned(),
        writes: vec![
            "campaigns.add_task".to_owned(),
            "campaigns.link_lead".to_owned(),
        ],
        ..LoopDefinition::default()
    };
    def.output.policy = OutputPolicyMode::Direct;
    let allowed = wrapt_loops::frozen_allowed_tools(&def);
    let (scopes, toolsets, policies) = wrapt_loops::grant_parts(
        &def,
        &allowed,
        RunMode::Normal,
        &wrapt_loops::frozen_policies(&def),
    );
    let own = grant_cx(&w.t, "L-7/run-1", "sbx-routing", scopes, toolsets, policies).await;
    let tools = &w.t.app.platform.tools;
    let added = tools
        .call(
            &own,
            "campaigns_add_task",
            json!({"key": key, "idempotency_key": "route-1",
                "tasks": [{"title": "Follow up with the new lead"}]}),
        )
        .await
        .unwrap_or_else(|e| panic!("add_task: {e:?}"));
    assert_eq!(added.value["status"], "applied", "{}", added.value);
    // The lead tool is listed in `campaigns-partners` and reaches the measurement service: the
    // person is not in this world's CRM, so the write is refused on its merits, never because
    // the grant lacks the tool.
    let linked = tools
        .call(
            &own,
            "campaigns_link_lead",
            json!({"key": key, "idempotency_key": "route-2", "person_key": "P-1",
                "evidence_text": "Came from the webinar."}),
        )
        .await;
    let error = linked.expect_err("the person is unknown");
    assert_ne!(error.code, wrapt_core::ErrorCode::Forbidden, "{error:?}");
    assert_ne!(
        error.code,
        wrapt_core::ErrorCode::ServiceUnavailable,
        "{error:?}"
    );
}

// ---- the partner pipeline through production-derived grants (CM5b, amendments A6 and A7) ----

/// A Loop run's grant for a definition that declares `writes`, derived as the engine derives it.
async fn loop_grant(t: &support::TestApp, writes: &[&str], subject: &str, sandbox: &str) -> Ctx {
    loop_grant_with(t, writes, subject, sandbox, &[]).await
}

async fn loop_grant_with(
    t: &support::TestApp,
    writes: &[&str],
    subject: &str,
    sandbox: &str,
    classes: &[&str],
) -> Ctx {
    use wrapt_loops_api::{LoopClass, LoopDefinition, OutputPolicyMode, RunMode};

    let mut def = LoopDefinition {
        class: Some(LoopClass::Agent),
        instructions: "Work the partners.".to_owned(),
        writes: writes.iter().map(|w| (*w).to_owned()).collect(),
        ..LoopDefinition::default()
    };
    def.output.policy = OutputPolicyMode::Direct;
    let allowed = wrapt_loops::frozen_allowed_tools(&def);
    let (scopes, toolsets, policies) = wrapt_loops::grant_parts(
        &def,
        &allowed,
        RunMode::Normal,
        &wrapt_loops::frozen_policies(&def),
    );
    grant_cx_with(t, subject, sandbox, scopes, toolsets, policies, classes).await
}

#[tokio::test]
async fn a_loop_grant_upserts_a_partner_and_routes_feedback_to_a_task_and_to_product_notes() {
    let w = World::new().await;
    let made = campaign(&w, json!({"name": "Fictional partners"})).await;
    let key = made["key"].as_str().unwrap().to_owned();
    let person = w
        .rest(
            "POST",
            "/api/v1/people",
            Some(json!({"full_name": "Nia Fictional"})),
        )
        .await;
    w.rest(
        "POST",
        "/api/v1/notes/spaces",
        Some(json!({"name": "Product feedback", "kind": "workspace"})),
    )
    .await;
    let own = loop_grant(
        &w.t,
        &["campaigns.upsert_partner", "campaigns.log_feedback"],
        "L-9/run-1",
        "sbx-partners",
    )
    .await;
    let tools = &w.t.app.platform.tools;
    let out = tools
        .call(
            &own,
            "campaigns_upsert_partner",
            json!({"key": key, "idempotency_key": "up-1", "outlet": "Fictional Blog",
                "person_key": person["key"]}),
        )
        .await
        .unwrap_or_else(|e| panic!("upsert: {e:?}"));
    assert_eq!(out.value["status"], "applied", "{}", out.value);
    let id = out.value["partner_id"].as_str().unwrap().to_owned();
    // The CRM never lets a loop run write it (CRM decision D16), so a new person is refused.
    let error = tools
        .call(
            &own,
            "campaigns_upsert_partner",
            json!({"key": key, "idempotency_key": "up-1b", "outlet": "Other Blog",
                "new_person": {"full_name": "Omar Fictional"}}),
        )
        .await
        .expect_err("a loop run does not create CRM people");
    assert_eq!(error.code, wrapt_core::ErrorCode::Forbidden, "{error:?}");
    let listed = w
        .rest("GET", &format!("/api/v1/campaigns/{key}/partners"), None)
        .await;
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);
    assert_eq!(listed["items"][0]["person"]["name"], "Nia Fictional");
    let added = tools
        .call(
            &own,
            "campaigns_log_feedback",
            json!({"key": key, "partner_id": id, "idempotency_key": "fb-1",
                "quote": "The importer saved us a day.", "source": "call"}),
        )
        .await
        .unwrap_or_else(|e| panic!("feedback: {e:?}"));
    let feedback = added.value["feedback_id"].as_str().unwrap().to_owned();
    let task = tools
        .call(
            &own,
            "campaigns_log_feedback",
            json!({"key": key, "partner_id": id, "feedback_id": feedback, "route": "task",
                "idempotency_key": "fb-2"}),
        )
        .await
        .unwrap_or_else(|e| panic!("route task: {e:?}"));
    assert!(task.value["task_key"].as_str().unwrap().starts_with("T-"));
    let product = tools
        .call(
            &own,
            "campaigns_log_feedback",
            json!({"key": key, "partner_id": id, "feedback_id": feedback, "route": "product",
                "idempotency_key": "fb-3"}),
        )
        .await
        .unwrap_or_else(|e| panic!("route product: {e:?}"));
    assert!(
        product.value["product_note_key"]
            .as_str()
            .unwrap()
            .starts_with("N-"),
        "{}",
        product.value
    );
}

#[tokio::test]
async fn routing_feedback_to_product_notes_is_unavailable_while_the_notes_plugin_is_not_enabled() {
    let w = World::new().await;
    let made = campaign(&w, json!({"name": "Fictional partners"})).await;
    let key = made["key"].as_str().unwrap().to_owned();
    let person = w
        .rest(
            "POST",
            "/api/v1/people",
            Some(json!({"full_name": "Nia Fictional"})),
        )
        .await;
    w.rest(
        "POST",
        "/api/v1/notes/spaces",
        Some(json!({"name": "Product feedback", "kind": "workspace"})),
    )
    .await;
    let own = loop_grant(
        &w.t,
        &["campaigns.upsert_partner", "campaigns.log_feedback"],
        "L-9/run-2",
        "sbx-notes-off",
    )
    .await;
    let tools = &w.t.app.platform.tools;
    let out = tools
        .call(
            &own,
            "campaigns_upsert_partner",
            json!({"key": key, "idempotency_key": "up-n", "outlet": "Fictional Blog",
                "person_key": person["key"]}),
        )
        .await
        .unwrap_or_else(|e| panic!("upsert: {e:?}"));
    let id = out.value["partner_id"].as_str().unwrap().to_owned();
    let added = tools
        .call(
            &own,
            "campaigns_log_feedback",
            json!({"key": key, "partner_id": id, "idempotency_key": "fb-n1",
                "quote": "The importer saved us a day.", "source": "call"}),
        )
        .await
        .unwrap_or_else(|e| panic!("feedback: {e:?}"));
    let feedback = added.value["feedback_id"].as_str().unwrap().to_owned();
    let admin = support::session_cx(&w.t, MAYA, Role::Admin, 0);
    w.t.app
        .platform
        .plugins
        .disable(&admin, "notes")
        .await
        .unwrap();
    let error = tools
        .call(
            &own,
            "campaigns_log_feedback",
            json!({"key": key, "partner_id": id, "feedback_id": feedback, "route": "product",
                "idempotency_key": "fb-n2"}),
        )
        .await
        .expect_err("Notes is not enabled");
    assert_eq!(
        error.code,
        wrapt_core::ErrorCode::ServiceUnavailable,
        "{error:?}"
    );
    // The enabled state routes again (nothing was recorded by the refused call).
    w.t.app
        .platform
        .plugins
        .enable(&admin, "notes")
        .await
        .unwrap();
    // The gate opens once Notes' enable step has run on a spawned task: a bounded wait.
    for _ in 0..100 {
        if w.t.app.platform.plugin_gate.module_enabled("notes") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let product = tools
        .call(
            &own,
            "campaigns_log_feedback",
            json!({"key": key, "partner_id": id, "feedback_id": feedback, "route": "product",
                "idempotency_key": "fb-n3"}),
        )
        .await
        .unwrap_or_else(|e| panic!("route product: {e:?}"));
    assert!(
        product.value["product_note_key"]
            .as_str()
            .unwrap()
            .starts_with("N-"),
        "{}",
        product.value
    );
}

#[tokio::test]
async fn a_thread_grant_creates_a_new_person_only_when_it_declares_the_crm_write() {
    let w = World::new().await;
    let made = campaign(&w, json!({"name": "Fictional partners"})).await;
    let key = made["key"].as_str().unwrap().to_owned();
    let tools = &w.t.app.platform.tools;
    // The feedback tool alone gives Tasks and Notes writes, not the CRM's.
    let without = loop_grant(&w.t, &["campaigns.log_feedback"], "TH-3", "sbx-no-crm").await;
    let error = tools
        .call(
            &without,
            "campaigns_upsert_partner",
            json!({"key": key, "idempotency_key": "up-2", "outlet": "Fictional Blog",
                "new_person": {"full_name": "Nia Fictional"}}),
        )
        .await
        .expect_err("the grant has no CRM write");
    assert_eq!(error.code, wrapt_core::ErrorCode::Forbidden, "{error:?}");
    let listed = w
        .rest("GET", &format!("/api/v1/campaigns/{key}/partners"), None)
        .await;
    assert_eq!(listed["items"], json!([]));
    // Declaring the partner tool derives the CRM write, and the person is made as the owner's agent.
    let with = loop_grant(&w.t, &["campaigns.upsert_partner"], "TH-4", "sbx-crm").await;
    let out = tools
        .call(
            &with,
            "campaigns_upsert_partner",
            json!({"key": key, "idempotency_key": "up-3", "outlet": "Fictional Blog",
                "new_person": {"full_name": "Nia Fictional"}}),
        )
        .await
        .unwrap_or_else(|e| panic!("upsert: {e:?}"));
    assert_eq!(out.value["status"], "applied", "{}", out.value);
    let listed = w
        .rest("GET", &format!("/api/v1/campaigns/{key}/partners"), None)
        .await;
    assert_eq!(listed["items"][0]["person"]["name"], "Nia Fictional");
}

#[tokio::test]
async fn a_suggested_task_made_through_a_loop_grant_carries_the_complete_draft() {
    let w = World::new().await;
    let made = campaign(&w, json!({"name": "Fictional partners"})).await;
    let key = made["key"].as_str().unwrap().to_owned();
    let own = loop_grant(&w.t, &["campaigns.add_task"], "L-9/run-3", "sbx-draft").await;
    let draft = format!(
        "Hi Nia,\n\nThanks for trying Wrapt. Would you share a short review? {}\n\nBest,\nThe team",
        "Details. ".repeat(200)
    );
    let out =
        w.t.app
            .platform
            .tools
            .call(
                &own,
                "campaigns_add_task",
                json!({"key": key, "idempotency_key": "draft-1", "tasks": [
                    {"title": "Follow up with Nia", "mode": "suggest", "description": draft}
                ]}),
            )
            .await
            .unwrap_or_else(|e| panic!("add_task: {e:?}"));
    let task = out.value["tasks"][0].as_str().unwrap().to_owned();
    let stored = w.rest("GET", &format!("/api/v1/tasks/{task}"), None).await;
    assert_eq!(stored["description_md"], draft.trim(), "{stored}");
}

#[tokio::test]
async fn a_proposed_access_grant_is_recorded_only_after_a_person_approves_it() {
    let w = World::new().await;
    let made = campaign(&w, json!({"name": "Fictional partners"})).await;
    let key = made["key"].as_str().unwrap().to_owned();
    let partner = w
        .rest(
            "POST",
            &format!("/api/v1/campaigns/{key}/partners"),
            Some(
                json!({"new_person": {"full_name": "Omar Fictional"}, "outlet": "Fictional Blog"}),
            ),
        )
        .await;
    let id = partner["id"].as_str().unwrap().to_owned();
    let own = loop_grant(
        &w.t,
        &["campaigns.propose_access"],
        "L-9/run-4",
        "sbx-access",
    )
    .await;
    let out =
        w.t.app
            .platform
            .tools
            .call(
                &own,
                "campaigns_propose_access",
                json!({"key": key, "partner_id": id, "version": partner["version"],
                "idempotency_key": "pa-1",
                "access": {"kind": "trial", "length_days": 30, "workspace": "Fictional team",
                    "granted_at": "2026-11-02"}}),
            )
            .await
            .unwrap_or_else(|e| panic!("propose: {e:?}"));
    assert_eq!(out.value["status"], "proposed", "{}", out.value);
    let pc = out.value["proposal"].as_str().unwrap().to_owned();
    let read = || async {
        w.rest(
            "GET",
            &format!("/api/v1/campaigns/{key}/partners/{id}"),
            None,
        )
        .await
    };
    let before = read().await;
    assert!(before["partner"]["access"].is_null(), "{before}");
    assert_eq!(
        before["partner"]["access_proposal"]["proposal_key"],
        json!(pc)
    );
    // A person approves it in a browser session through the real review queue (a token is an
    // external agent to Campaigns and cannot apply an access grant).
    let session =
        w.t.app
            .platform
            .identity
            .start_session(wrapt_identity::StartSession::new(
                MAYA,
                wrapt_identity::SignInMethod::Dev,
            ))
            .await
            .unwrap();
    let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
    let csrf = support::authenticate(&w.t, &cookie)
        .await
        .csrf_token
        .unwrap();
    let proposal = w
        .rest("GET", &format!("/api/v1/review/proposals/{pc}"), None)
        .await;
    let version = proposal["version"].as_u64().unwrap();
    let request = axum::http::Request::builder()
        .method("POST")
        .uri(format!("/api/v1/review/proposals/{pc}:approve"))
        .header(axum::http::header::COOKIE, &cookie)
        .header(axum::http::header::ORIGIN, support::APP_ORIGIN)
        .header("x-csrf-token", &csrf)
        .header("if-match", format!("\"{version}\""))
        .header("idempotency-key", uuid::Uuid::now_v7().to_string())
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .header(axum::http::header::CONTENT_LENGTH, 2)
        .body(axum::body::Body::from("{}"))
        .unwrap();
    let response = support::send(&w.app, request, None).await;
    assert_eq!(response.status().as_u16(), 200);
    w.drain().await;
    let after = read().await;
    assert_eq!(after["partner"]["access"]["kind"], "trial", "{after}");
    assert_eq!(after["partner"]["stage"], "access_granted", "{after}");
    assert!(after["partner"]["access_proposal"].is_null(), "{after}");
}

#[tokio::test]
async fn a_loop_grant_imports_attendees_only_with_crm_pii_and_gets_counts_only() {
    let w = World::new().await;
    let made = campaign(&w, json!({"name": "Fictional summit"})).await;
    let key = made["key"].as_str().unwrap().to_owned();
    let csv = "name,email\nJane Fictional,jane.fictional@orchard.example\nNo One,no.one@nowhere.example\n";
    let args = |idem: &str| {
        json!({"key": key, "csv": csv, "source_label": "Fictional summit",
            "idempotency_key": idem})
    };
    // Without dc:crm.pii on the grant the import is refused.
    let plain = loop_grant(
        &w.t,
        &["campaigns.import_attendees"],
        "L-9/run-5",
        "sbx-imp0",
    )
    .await;
    let e =
        w.t.app
            .platform
            .tools
            .call(&plain, "campaigns_import_attendees", args("imp-0"))
            .await
            .unwrap_err();
    assert_eq!(e.code, wrapt_core::ErrorCode::Forbidden, "{e:?}");
    // Maya holds the class; a grant carries it only when it declares it (plain above does not).
    w.t.app
        .platform
        .identity
        .grant_data_class(
            &support::session_cx(&w.t, MAYA, Role::Admin, 60),
            wrapt_identity::GrantTarget::User(MAYA),
            wrapt_core::principal::DataClass::CrmPii,
            "fixture",
            None,
        )
        .await
        .unwrap();
    let own = loop_grant_with(
        &w.t,
        &["campaigns.import_attendees"],
        "L-9/run-6",
        "sbx-imp1",
        &["crm.pii"],
    )
    .await;
    let out =
        w.t.app
            .platform
            .tools
            .call(&own, "campaigns_import_attendees", args("imp-1"))
            .await
            .unwrap_or_else(|e| panic!("import: {e:?}"));
    assert_eq!(out.value["status"], "applied", "{}", out.value);
    assert_eq!(out.value["rows"], 2);
    assert_eq!(out.value["linked"], 0);
    assert_eq!(out.value["suggested"], 2);
    let text = out.value.to_string();
    assert!(!text.contains('@') && !text.contains("P-"), "{text}");
}
