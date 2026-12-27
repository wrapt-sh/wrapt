//! The producers of mail drafts (ML1b T6): a Thread's grant and a Loop run's grant, issued with
//! exactly the parts production issues them, reach `outreach.draft` and `outreach.drafts` and no
//! send tool; the draft each one files is a pending proposal and nothing leaves through the fake
//! Gmail until a person approves it.

use serde_json::json;
use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
use wrapt_core::principal::{
    AgentScope, PolicyKey, PolicyMode, Principal, PrincipalKind, Role, WritePolicies,
};
use wrapt_http::HttpApp;
use wrapt_loops_api::{LoopClass, LoopDefinition, OutputPolicyMode, RunMode};
use wrapt_threads_api::DataSource;

use crate::api_outreach::client::{World, world};
use crate::api_outreach::drafts::{call, draft_args, proposal};
use crate::support::mcp::{self, AgentCreds, AgentProfile, ok_content, tool_names};
use crate::support::{TOM, body_json, send};

const SANDBOX_HOST: &str = "localhost:8081";

fn strs(v: &[String]) -> Vec<&str> {
    v.iter().map(String::as_str).collect()
}

/// A Thread's grant: `access_for` over the installed modules, Outreach among them.
async fn thread_agent(
    w: &World,
    sandbox: &str,
) -> (AgentCreds, wrapt_threads::grants::GrantAccess) {
    let access = wrapt_threads::grants::access_for(
        &[
            DataSource::Tasks,
            DataSource::Notes,
            DataSource::Boards,
            DataSource::Campaigns,
            DataSource::Outreach,
        ],
        &[],
    );
    let a = mcp::agent_with_subject(
        &w.api.t,
        TOM,
        sandbox,
        "TH-7",
        AgentProfile {
            toolsets: &strs(&access.toolsets),
            scopes: &strs(&access.scopes),
            data_classes: &[],
            resource_limit: None,
            policies: access.policies.clone(),
        },
    )
    .await;
    (a, access)
}

/// The pipeline template's definition as the engine freezes it, and the context of the run the
/// engine's `prepare` grants (an `agent` loop calls the platform's tool registry in process, with
/// its grant's scopes, toolsets and policies).
async fn pipeline_run(w: &World) -> (wrapt_core::Ctx, Vec<String>) {
    let (_, _, templates) = w
        .api
        .call(Some(&w.api.tom), "GET", "/api/v1/loop-templates", None)
        .await;
    let pipeline = templates["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "campaigns_partner_pipeline")
        .unwrap_or_else(|| panic!("{templates}"));
    let writes: Vec<String> = pipeline["writes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    assert!(writes.contains(&"outreach.draft".to_owned()), "{pipeline}");
    assert!(
        !pipeline["missing"].to_string().contains("outreach"),
        "{pipeline}"
    );
    let mut def = LoopDefinition {
        class: Some(LoopClass::Agent),
        instructions: "Follow up with partners.".to_owned(),
        writes,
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
    assert!(
        toolsets.contains(&"outreach-write".to_owned()),
        "{toolsets:?}"
    );
    assert_eq!(policies["outreach:write"], json!({"mode": "review"}));
    let creds = mcp::agent_with_subject(
        &w.api.t,
        TOM,
        "sandbox-loop",
        "L-3/run-1",
        AgentProfile {
            toolsets: &strs(&toolsets),
            scopes: &strs(&scopes),
            data_classes: &[],
            resource_limit: None,
            policies,
        },
    )
    .await;
    let info = AgentInfo {
        kind: AgentKind::LoopRun,
        reference: "L-3/run-1".parse().unwrap(),
        grant_id: creds.grant_id,
        provider: "loops".to_owned(),
    };
    let agent_scope = AgentScope::new(
        info.grant_id,
        info.reference.clone(),
        "2030-01-01T00:00:00Z".parse().unwrap(),
    )
    .with_policies(WritePolicies::new().with(PolicyKey::Any, PolicyMode::Review))
    .with_toolsets(toolsets.iter().map(String::as_str));
    let mut principal =
        Principal::new(TOM, Role::Member, PrincipalKind::Agent).with_agent(agent_scope);
    principal.scopes = Some(
        scopes
            .iter()
            .chain(["review:read".to_owned(), "review:write".to_owned()].iter())
            .map(|s| s.parse().unwrap())
            .collect(),
    );
    let cx = wrapt_core::Ctx::builder(
        Actor::Agent {
            user_id: TOM,
            agent: info,
        },
        principal,
        w.api.t.clock.clone(),
    )
    .build()
    .unwrap();
    (cx, toolsets)
}

fn sandbox(w: &World) -> HttpApp {
    wrapt_app::http::sandbox_app(&w.api.t.app).unwrap()
}

async fn listed(w: &World, a: &AgentCreds) -> Vec<String> {
    let response = send(
        &sandbox(w),
        mcp::request(
            SANDBOX_HOST,
            Some(&a.token),
            Some(&a.sandbox),
            "tools/list",
            None,
            json!({}),
        ),
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
    tool_names(&body_json(response).await)
}

fn assert_drafts_only(names: &[String]) {
    assert!(names.contains(&"outreach_draft".to_owned()), "{names:?}");
    assert!(names.contains(&"outreach_drafts".to_owned()), "{names:?}");
    assert!(
        !names
            .iter()
            .any(|n| n.starts_with("outreach_") && n.contains("send")),
        "{names:?}"
    );
}

#[tokio::test]
async fn a_threads_grant_drafts_mail_with_a_review_policy_and_cannot_send() {
    let w = world().await;
    let (a, access) = thread_agent(&w, "sandbox-prod-1").await;
    assert_eq!(access.policies["outreach:write"], json!({"mode": "review"}));
    assert_drafts_only(&listed(&w, &a).await);
    let sent = call(&w, &a, "outreach_send", draft_args("x")).await;
    assert!(
        sent["error"].is_object() || sent["result"]["isError"] == true,
        "{sent}"
    );
    let out = call(&w, &a, "outreach_draft", draft_args("thread-1")).await;
    assert_eq!(ok_content(&out)["status"], "proposed", "{out}");
    assert!(w.fake.sent_messages().is_empty());
}

#[tokio::test]
async fn the_partner_pipeline_run_files_a_pending_draft_and_sends_nothing() {
    let w = world().await;
    let (run, toolsets) = pipeline_run(&w).await;
    // Both draft tools are in the run's toolsets; no toolset it holds lists a send tool.
    assert!(toolsets.contains(&"outreach".to_owned()), "{toolsets:?}");
    let tools = &w.api.t.app.platform.tools;
    assert!(
        tools
            .call(&run, "outreach_send", draft_args("x"))
            .await
            .is_err()
    );
    let filed = tools
        .call(&run, "outreach_draft", draft_args("loop-1"))
        .await
        .unwrap();
    assert_eq!(filed.outcome, wrapt_mcp_api::Outcome::Proposed);
    let key = filed.value["proposal"].as_str().unwrap();
    let p = proposal(&w, &w.api.tom, key).await;
    assert_eq!(p["state"], "pending", "{p}");
    assert_eq!(p["kind"], "outreach.send");
    assert_eq!(p["source_ref"], "L-3/run-1");
    assert!(
        w.fake.sent_messages().is_empty(),
        "nothing is sent until a person approves"
    );
    let listed = tools
        .call(&run, "outreach_drafts", json!({}))
        .await
        .unwrap();
    assert_eq!(listed.value["items"][0]["status"], "proposed");
}
