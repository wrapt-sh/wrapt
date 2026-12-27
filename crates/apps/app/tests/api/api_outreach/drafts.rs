//! An agent's mail draft end to end (ML1b T4): the MCP tool through the real gateway files one
//! `outreach.send` proposal; the on-behalf-of person approves it through the real review
//! endpoint and exactly one mail leaves through the fake Gmail; the agent never sends; the agent
//! lists only its own drafts; a rejection closes the draft; the REST draft reads are checked
//! against the OpenAPI document; the kill switch refuses. Google is the fake on loopback.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
use wrapt_core::id::UserId;
use wrapt_core::principal::{
    AgentScope, PolicyKey, PolicyMode, Principal, PrincipalKind, Role, WritePolicies,
};
use wrapt_http::HttpApp;

use crate::api_outreach::client::{World, world};
use crate::support::integrations::Session;
use crate::support::mcp::{self, AgentCreds, AgentProfile, ok_content, tool_names};
use crate::support::{MAYA, TOM, body_json, send};

const DRAFTS: &str = "/api/v1/outreach/drafts";
const DRAFT: &str = "/api/v1/outreach/drafts/{key}";
const SANDBOX_HOST: &str = "localhost:8081";

/// An agent grant of Tom, bound to a fictional sandbox.
async fn agent(w: &World, sandbox: &str, subject: &str) -> AgentCreds {
    mcp::agent_with_subject(
        &w.api.t,
        TOM,
        sandbox,
        subject,
        AgentProfile {
            toolsets: &["outreach", "outreach-write"],
            scopes: &[
                "outreach:read",
                "outreach:write",
                "review:read",
                "review:write",
                "crm:read",
            ],
            data_classes: &[],
            resource_limit: None,
            policies: json!({"*": {"mode": "review"}}),
        },
    )
    .await
}

/// A loop run's context holding a real grant, with the same capabilities as `agent`.
async fn loop_cx(w: &World) -> wrapt_core::Ctx {
    let creds = agent(w, "sandbox-loop", "L-3/run-1").await;
    let info = AgentInfo {
        kind: AgentKind::LoopRun,
        reference: "L-3/run-1".parse().unwrap(),
        grant_id: creds.grant_id,
        provider: "loops".to_owned(),
    };
    let scope = AgentScope::new(
        info.grant_id,
        info.reference.clone(),
        "2030-01-01T00:00:00Z".parse().unwrap(),
    )
    .with_policies(WritePolicies::new().with(PolicyKey::Any, PolicyMode::Review))
    .with_toolsets(["outreach", "outreach-write"]);
    let mut principal = Principal::new(TOM, Role::Member, PrincipalKind::Agent).with_agent(scope);
    principal.scopes = Some(
        [
            "outreach:read",
            "outreach:write",
            "review:read",
            "review:write",
            "crm:read",
        ]
        .iter()
        .map(|s| s.parse().unwrap())
        .collect(),
    );
    wrapt_core::Ctx::builder(
        Actor::Agent {
            user_id: TOM,
            agent: info,
        },
        principal,
        w.api.t.clock.clone(),
    )
    .build()
    .unwrap()
}

fn sandbox(w: &World) -> HttpApp {
    wrapt_app::http::sandbox_app(&w.api.t.app).unwrap()
}

pub(crate) async fn call(w: &World, a: &AgentCreds, tool: &str, args: Value) -> Value {
    let response = send(
        &sandbox(w),
        mcp::request(
            SANDBOX_HOST,
            Some(&a.token),
            Some(&a.sandbox),
            "tools/call",
            Some(tool),
            json!({"name": tool, "arguments": args}),
        ),
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
    body_json(response).await
}

fn error_code(body: &Value) -> String {
    assert_eq!(body["result"]["isError"], true, "{body}");
    body["result"]["structuredContent"]["code"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

pub(crate) fn draft_args(key: &str) -> Value {
    json!({
        "to": ["ana@acme.example"],
        "subject": "Hello from the example team",
        "body_md": "Hi **Ana**, a short note.",
        "idempotency_key": key,
    })
}

pub(crate) async fn proposal(w: &World, who: &Session, key: &str) -> Value {
    let (status, _, value) = w
        .api
        .call(
            Some(who),
            "GET",
            &format!("/api/v1/review/proposals/{key}"),
            None,
        )
        .await;
    assert_eq!(status, 200, "{value}");
    value
}

/// A signed-in member who has no part in anything: person 9.
async fn stranger(w: &World) -> Session {
    let id = UserId::from_uuid(Uuid::from_u128(0x0192_f000_0000_7000_8000_0000_0000_e009));
    w.api
        .t
        .app
        .platform
        .identity
        .seed_users(&[wrapt_identity::SeedUser {
            id,
            email: "sam@wrapt.example",
            handle: "@sam",
            display_name: "Sam Fictional",
            role: Role::Member,
        }])
        .await
        .unwrap();
    let started = w
        .api
        .t
        .app
        .platform
        .identity
        .start_session(wrapt_identity::StartSession::new(
            id,
            wrapt_identity::SignInMethod::Dev,
        ))
        .await
        .unwrap();
    let cookie = started.set_cookie.split(';').next().unwrap().to_owned();
    let csrf = crate::support::authenticate(&w.api.t, &cookie)
        .await
        .csrf_token
        .unwrap();
    Session { cookie, csrf }
}

async fn drain(w: &World) {
    wrapt_testkit::events::drain(&w.api.t.app.platform.events, w.api.t.test.db())
        .await
        .unwrap();
}

#[tokio::test]
async fn an_agent_draft_is_approved_by_the_person_and_sent_exactly_once() {
    let w = world().await;
    let a = agent(&w, "sandbox-draft-1", "TH-1").await;
    let body = call(&w, &a, "outreach_draft", draft_args("flow-1")).await;
    let out = ok_content(&body);
    assert_eq!(out["status"], "proposed", "{body}");
    let (draft, key) = (
        out["draft"].as_str().unwrap().to_owned(),
        out["proposal"].as_str().unwrap().to_owned(),
    );
    assert!(draft.starts_with("MD-") && key.starts_with("PC-"), "{out}");
    assert!(w.fake.sent_messages().is_empty(), "drafting sends nothing");

    // The proposal: kind outreach.send, outbound action, held for Tom, source is the thread.
    let p = proposal(&w, &w.api.tom, &key).await;
    assert_eq!(p["kind"], "outreach.send");
    assert_eq!(p["class"], "outbound_action");
    assert_eq!(p["state"], "pending");
    assert_eq!(p["target_ref"], draft.as_str());
    assert_eq!(p["source_ref"], "TH-1");
    assert_eq!(p["diff"]["channel"], "email");
    let version = p["version"].as_i64().unwrap();

    // The draft through REST: body while proposed, the proposal key, the person by name.
    let open = w.get(&w.api.tom, &format!("{DRAFTS}/{draft}"), DRAFT).await;
    assert_eq!(open.status, 200, "{}", open.show());
    assert_eq!(open.body["status"], "proposed");
    assert_eq!(open.body["body_md"], "Hi **Ana**, a short note.");
    assert_eq!(open.body["proposal"], key.as_str());
    assert_eq!(open.body["on_behalf_of"]["name"], "Tom Becker");

    // Tom approves through the real review endpoint: one mail from his Gmail.
    let r = w
        .decide(&w.api.tom, &key, "approve", json!({}), version)
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    assert_eq!(r.body["state"], "applied");
    let sent = w.fake.sent_messages();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].raw.contains("Subject: Hello from the example team"));
    assert!(sent[0].raw.contains("ana@acme.example"));
    // The draft is sent and keeps no body; the agent sees the new status.
    let done = w.get(&w.api.tom, &format!("{DRAFTS}/{draft}"), DRAFT).await;
    assert_eq!(done.body["status"], "sent");
    assert!(done.body.get("body_md").is_none(), "{}", done.show());
    let listed = call(&w, &a, "outreach_drafts", json!({})).await;
    assert_eq!(ok_content(&listed)["items"][0]["status"], "sent");
    assert_eq!(w.fake.sent_messages().len(), 1);
}

#[tokio::test]
async fn a_replayed_tool_call_files_one_proposal_and_another_payload_is_idempotency_key_reused() {
    let w = world().await;
    let a = agent(&w, "sandbox-draft-2", "TH-1").await;
    let first = call(&w, &a, "outreach_draft", draft_args("same")).await;
    let again = call(&w, &a, "outreach_draft", draft_args("same")).await;
    assert_eq!(ok_content(&first), ok_content(&again));
    let n: i64 =
        sqlx::query_scalar("SELECT count(*) FROM shell.proposal WHERE kind = 'outreach.send'")
            .fetch_one(w.api.t.test.admin())
            .await
            .unwrap();
    assert_eq!(n, 1);
    let mut other = draft_args("same");
    other["body_md"] = json!("A different note.");
    let clash = call(&w, &a, "outreach_draft", other).await;
    assert_eq!(error_code(&clash), "idempotency_key_reused", "{clash}");
}

#[tokio::test]
async fn the_agent_has_a_draft_tool_and_a_list_tool_and_no_way_to_send() {
    let w = world().await;
    let a = agent(&w, "sandbox-draft-3", "TH-1").await;
    let response = send(
        &sandbox(&w),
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
    let names: Vec<String> = tool_names(&body_json(response).await)
        .into_iter()
        .filter(|n| n.starts_with("outreach_"))
        .collect();
    assert_eq!(names, ["outreach_draft", "outreach_drafts"]);
    // A person's send over REST is not an agent's: the agent's grant has no REST route at all,
    // and the tool for it does not exist.
    let missing = call(&w, &a, "outreach_send", json!({})).await;
    assert!(
        missing["error"].is_object() || missing["result"]["isError"] == true,
        "{missing}"
    );
    assert!(w.fake.sent_messages().is_empty());
}

#[tokio::test]
async fn an_agent_may_draft_only_for_its_own_person() {
    let w = world().await;
    let a = agent(&w, "sandbox-draft-4", "TH-1").await;
    let mut args = draft_args("other-person");
    args["on_behalf_of"] = json!(MAYA.as_uuid());
    let refused = call(&w, &a, "outreach_draft", args).await;
    assert_eq!(error_code(&refused), "forbidden", "{refused}");
    let mut args = draft_args("own-person");
    args["on_behalf_of"] = json!(TOM.as_uuid());
    ok_content(&call(&w, &a, "outreach_draft", args).await);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM outreach.draft")
        .fetch_one(w.api.t.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
async fn outreach_drafts_returns_only_the_callers_own_drafts() {
    let w = world().await;
    let one = agent(&w, "sandbox-draft-5a", "TH-1").await;
    let two = agent(&w, "sandbox-draft-5b", "TH-2").await;
    let d1 = ok_content(&call(&w, &one, "outreach_draft", draft_args("a")).await)["draft"]
        .as_str()
        .unwrap()
        .to_owned();
    let d2 = ok_content(&call(&w, &two, "outreach_draft", draft_args("b")).await)["draft"]
        .as_str()
        .unwrap()
        .to_owned();
    let keys = |body: &Value| -> Vec<String> {
        ok_content(body)["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["draft"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(
        keys(&call(&w, &one, "outreach_drafts", json!({})).await),
        [d1]
    );
    assert_eq!(
        keys(&call(&w, &two, "outreach_drafts", json!({})).await),
        [d2]
    );
    // Bodies are never in the list; the status filter works.
    let listed = call(&w, &one, "outreach_drafts", json!({"status": "proposed"})).await;
    assert!(ok_content(&listed)["items"][0].get("body_md").is_none());
    let none = call(&w, &one, "outreach_drafts", json!({"status": "sent"})).await;
    assert!(keys(&none).is_empty());
    // Tom himself reads both through REST.
    let all = w.get(&w.api.tom, DRAFTS, DRAFTS).await;
    assert_eq!(all.body["items"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn a_rejected_draft_proposal_under_the_purge_fence_is_deferred_not_lost() {
    let w = world().await;
    let a = agent(&w, "sandbox-draft-fence", "TH-1").await;
    let out = call(&w, &a, "outreach_draft", draft_args("fence")).await;
    let (draft, key) = (
        ok_content(&out)["draft"].as_str().unwrap().to_owned(),
        ok_content(&out)["proposal"].as_str().unwrap().to_owned(),
    );
    let version = proposal(&w, &w.api.tom, &key).await["version"]
        .as_i64()
        .unwrap();
    let fence = |on: bool| {
        let sql = if on {
            "UPDATE outreach.purge_fence SET purging_since = now()"
        } else {
            "UPDATE outreach.purge_fence SET purging_since = NULL"
        };
        let pool = w.api.t.test.admin().clone();
        async move { sqlx::query(sql).execute(&pool).await.unwrap() }
    };
    let r = w
        .decide(
            &w.api.tom,
            &key,
            "reject",
            json!({"reason_code": "other"}),
            version,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    fence(true).await;
    for _ in 0..4 {
        let report = wrapt_testkit::events::drain(&w.api.t.app.platform.events, w.api.t.test.db())
            .await
            .unwrap();
        assert!(
            report.parked.values().all(|n| *n == 0),
            "nothing is parked: {report:?}"
        );
    }
    let open: i64 =
        sqlx::query_scalar("SELECT count(*) FROM outreach.draft WHERE status <> 'rejected'")
            .fetch_one(w.api.t.test.admin())
            .await
            .unwrap();
    assert_eq!(open, 1, "the draft stays open under the fence");
    fence(false).await;
    drain(&w).await;
    let closed = w.get(&w.api.tom, &format!("{DRAFTS}/{draft}"), DRAFT).await;
    assert_eq!(closed.body["status"], "rejected", "applied after the fence");
}

#[tokio::test]
async fn a_rejected_draft_proposal_closes_the_draft() {
    let w = world().await;
    let a = agent(&w, "sandbox-draft-6", "TH-1").await;
    let out = call(&w, &a, "outreach_draft", draft_args("rej")).await;
    let (draft, key) = (
        ok_content(&out)["draft"].as_str().unwrap().to_owned(),
        ok_content(&out)["proposal"].as_str().unwrap().to_owned(),
    );
    let version = proposal(&w, &w.api.tom, &key).await["version"]
        .as_i64()
        .unwrap();
    let r = w
        .decide(
            &w.api.tom,
            &key,
            "reject",
            json!({"reason_code": "other"}),
            version,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    drain(&w).await;
    let closed = w.get(&w.api.tom, &format!("{DRAFTS}/{draft}"), DRAFT).await;
    assert_eq!(closed.body["status"], "rejected");
    assert!(closed.body.get("body_md").is_none());
    assert!(w.fake.sent_messages().is_empty());
    let listed = call(&w, &a, "outreach_drafts", json!({})).await;
    assert_eq!(ok_content(&listed)["items"][0]["status"], "rejected");
}

#[tokio::test]
async fn rest_reads_follow_the_acl_and_match_the_document() {
    let w = world().await;
    let a = agent(&w, "sandbox-draft-7", "TH-1").await;
    let out = call(&w, &a, "outreach_draft", draft_args("rest")).await;
    let draft = ok_content(&out)["draft"].as_str().unwrap().to_owned();
    // The list, spec-validated: Tom (the person) and Maya (an administrator) see it.
    for who in [&w.api.tom, &w.api.maya] {
        let list = w.get(who, DRAFTS, DRAFTS).await;
        assert_eq!(list.status, 200, "{}", list.show());
        assert_eq!(list.body["items"][0]["key"], draft.as_str());
        assert_eq!(list.body["next_cursor"], Value::Null);
        let one = w.get(who, &format!("{DRAFTS}/{draft}"), DRAFT).await;
        assert_eq!(one.status, 200, "{}", one.show());
        assert_eq!(one.body["body_md"], "Hi **Ana**, a short note.");
    }
    // By id as well, and the filters.
    let id = w
        .get(&w.api.tom, &format!("{DRAFTS}/{draft}"), DRAFT)
        .await
        .body["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        w.get(&w.api.tom, &format!("{DRAFTS}/{id}"), DRAFT)
            .await
            .status,
        200
    );
    let sent = w
        .get(&w.api.tom, &format!("{DRAFTS}?status=sent"), DRAFTS)
        .await;
    assert_eq!(sent.body["items"], json!([]));
    let paged = w
        .get(&w.api.tom, &format!("{DRAFTS}?limit=1"), DRAFTS)
        .await;
    assert_eq!(paged.body["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        w.get(&w.api.tom, &format!("{DRAFTS}?limit=0"), DRAFTS)
            .await
            .status,
        400
    );
    assert_eq!(
        w.get(&w.api.tom, &format!("{DRAFTS}?status=nope"), DRAFTS)
            .await
            .status,
        400
    );
    // A stranger gets an empty list and a 404 for the draft, as for one that does not exist.
    let sam = stranger(&w).await;
    assert_eq!(w.get(&sam, DRAFTS, DRAFTS).await.body["items"], json!([]));
    assert_eq!(
        w.get(&sam, &format!("{DRAFTS}/{draft}"), DRAFT)
            .await
            .status,
        404
    );
    assert_eq!(
        w.get(&w.api.tom, &format!("{DRAFTS}/MD-9999"), DRAFT)
            .await
            .status,
        404
    );
    assert_eq!(
        w.get(&w.api.tom, &format!("{DRAFTS}/nonsense"), DRAFT)
            .await
            .status,
        404
    );
}

#[tokio::test]
async fn a_loop_run_and_a_thread_file_the_same_way_and_c8_keeps_their_provenance() {
    let w = world().await;
    // A company Tom may read, as the mail's source.
    let (status, _, company) = w
        .api
        .call(
            Some(&w.api.maya),
            "POST",
            "/api/v1/companies",
            Some(&json!({"name": "Kestrel Robotics", "website": "kestrel-robotics.example"})),
        )
        .await;
    assert_eq!(status, 201, "{company}");
    let company = company["key"].as_str().unwrap().to_owned();
    let thread = agent(&w, "sandbox-draft-8b", "TH-4").await;
    let run = loop_cx(&w).await;
    // A loop run files through the platform's tool registry with its hand-built context, as the
    // Loops host does; a thread goes through the gateway.
    let mut args = draft_args("run");
    args["source_ref"] = json!({"kind": "crm_company", "ref": company});
    let filed = w
        .api
        .t
        .app
        .platform
        .tools
        .call(&run, "outreach_draft", args)
        .await
        .unwrap();
    assert_eq!(filed.outcome, wrapt_mcp_api::Outcome::Proposed);
    let mut args = draft_args("thread");
    args["source_ref"] = json!({"kind": "crm_company", "ref": company});
    let out = call(&w, &thread, "outreach_draft", args).await;
    for (filed, provenance) in [(&filed.value, "L-3/run-1"), (ok_content(&out), "TH-4")] {
        let p = proposal(&w, &w.api.tom, filed["proposal"].as_str().unwrap()).await;
        // C8 derived the proposal's source from the credential, never from the mail's source.
        assert_eq!(p["source_ref"], provenance, "{p}");
        let (kind, reference): (String, String) =
            sqlx::query_as("SELECT source_kind, source_ref FROM outreach.draft WHERE number = $1")
                .bind(
                    filed["draft"]
                        .as_str()
                        .unwrap()
                        .trim_start_matches("MD-")
                        .parse::<i64>()
                        .unwrap(),
                )
                .fetch_one(w.api.t.test.admin())
                .await
                .unwrap();
        assert_eq!(
            (kind.as_str(), reference.as_str()),
            ("crm_company", company.as_str())
        );
    }
    // A source the person cannot read stores nothing.
    let mut args = draft_args("missing-source");
    args["source_ref"] = json!({"kind": "crm_company", "ref": "C-9999"});
    let refused = call(&w, &thread, "outreach_draft", args).await;
    assert_eq!(error_code(&refused), "not_found", "{refused}");
}

#[tokio::test]
async fn the_kill_switch_refuses_the_tools_and_the_reads() {
    let w = world().await;
    let a = agent(&w, "sandbox-draft-9", "TH-1").await;
    crate::api_outreach::send::set_enabled(&w, false).await;
    let refused = call(&w, &a, "outreach_draft", draft_args("off")).await;
    assert_eq!(error_code(&refused), "service_unavailable", "{refused}");
    let listed = call(&w, &a, "outreach_drafts", json!({})).await;
    assert_eq!(error_code(&listed), "service_unavailable", "{listed}");
    let r = w.get(&w.api.tom, DRAFTS, DRAFTS).await;
    assert_eq!((r.status, r.reason()), (503, "mail_disabled"));
    crate::api_outreach::send::set_enabled(&w, true).await;
    ok_content(&call(&w, &a, "outreach_draft", draft_args("on")).await);
}

#[tokio::test]
async fn a_demoted_administrator_loses_the_draft_at_once() {
    let w = world().await;
    let a = agent(&w, "sandbox-draft-8", "TH-1").await;
    let out = call(&w, &a, "outreach_draft", draft_args("demote")).await;
    let draft = ok_content(&out)["draft"].as_str().unwrap().to_owned();
    let uri = format!("{DRAFTS}/{draft}");
    assert_eq!(w.get(&w.api.maya, &uri, DRAFT).await.status, 200);
    // Maya was copied into the draft's principals when it was filed; demote her.
    sqlx::query(r#"UPDATE identity."user" SET role = 'member' WHERE id = $1"#)
        .bind(MAYA.as_uuid())
        .execute(w.api.t.test.admin())
        .await
        .unwrap();
    let maya = w.maya_again().await;
    assert_eq!(w.get(&maya, &uri, DRAFT).await.status, 404);
    assert_eq!(w.get(&maya, DRAFTS, DRAFTS).await.body["items"], json!([]));
    assert_eq!(w.get(&w.api.tom, &uri, DRAFT).await.status, 200);
}
