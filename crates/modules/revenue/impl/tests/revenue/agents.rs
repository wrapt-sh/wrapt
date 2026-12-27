//! The agent surface (plan DT7c D18, task J1): the `revenue` and `revenue-write` MCP tools called
//! straight through their handlers, and the `revenue.mapping` and `revenue.mrr_override` proposal
//! handlers. The assembled gateway and the real review gate are in `apps/app/tests/modules/revenue/mcp_revenue.rs`.
//! Tests with data need `WRAPT_TEST_CLICKHOUSE_*`.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use wrapt_core::actor::Actor;
#[allow(non_upper_case_globals)]
const CrmPii: wrapt_core::principal::DataClass = wrapt_core::principal::DataClass::CrmPii;
#[allow(non_upper_case_globals)]
const Revenue: wrapt_core::principal::DataClass = wrapt_core::principal::DataClass::Revenue;
use wrapt_core::refs::HumanKey;
use wrapt_core::{Ctx, ErrorCode};
use wrapt_mcp_api::{Access, ToolCall, ToolError, ToolOutput, ToolSpec, Toolset};
use wrapt_revenue::{LateGate, LateRevenue};
use wrapt_revenue_api::{ConfigQuery, RevenueConfig};
use wrapt_shell_api::{
    Applied, ApplyCall, ApplyError, ApplyHandler, Attempt, DiffDoc, GateOutcome, Proposal,
    ProposalDraft, ProposalId, ProposalService, ProposalState, ProposalView, ShellError, Submitted,
};

use crate::admin::{CUS as OVR_CUS, SUB, mrr_world};
use crate::mapping::{CUS, current, customer, rows, setup, state};
use crate::reads::{link_and_override, world};
use crate::support::{World, admin, agent, guest, member, user};

const AGENT_SCOPES: &[&str] = &["revenue:read", "revenue:write", "dc:revenue"];

fn tools(late: &LateRevenue, gate: &LateGate) -> Vec<ToolSpec> {
    wrapt_revenue::mcp_tools(late.clone(), gate.clone())
}

async fn call(
    w: &World,
    gate: &LateGate,
    cx: &Ctx,
    name: &str,
    args: Value,
) -> Result<ToolOutput, ToolError> {
    let spec = tools(&w.late, gate)
        .into_iter()
        .find(|t| t.name == name)
        .unwrap_or_else(|| panic!("no tool {name}"));
    (spec.handler)(ToolCall {
        cx: cx.clone(),
        args,
    })
    .await
}

async fn ok(w: &World, cx: &Ctx, name: &str, args: Value) -> Value {
    call(w, &LateGate::new(), cx, name, args)
        .await
        .unwrap()
        .value
}

fn reader(w: &World) -> Ctx {
    w.cx(agent(&[Revenue], AGENT_SCOPES))
}

// ------------------------------------------------------------------------------- registry

#[test]
fn the_tool_table_matches_the_plan() {
    let specs = tools(&LateRevenue::new(), &LateGate::new());
    let table: Vec<_> = specs
        .iter()
        .map(|t| (t.name, t.toolset, t.access, t.scopes.to_vec()))
        .collect();
    let read = vec!["revenue:read", "dc:revenue"];
    assert_eq!(
        table,
        vec![
            (
                "revenue.get_summary",
                Toolset::Revenue,
                Access::Read,
                read.clone()
            ),
            (
                "revenue.list_movements",
                Toolset::Revenue,
                Access::Read,
                read.clone()
            ),
            (
                "revenue.get_cohorts",
                Toolset::Revenue,
                Access::Read,
                read.clone()
            ),
            (
                "revenue.get_cashflow",
                Toolset::Revenue,
                Access::Read,
                read.clone()
            ),
            (
                "revenue.search_customers",
                Toolset::Revenue,
                Access::Read,
                read.clone()
            ),
            ("revenue.get_customer", Toolset::Revenue, Access::Read, read),
            (
                "revenue.propose_change",
                Toolset::RevenueWrite,
                Access::Write,
                vec!["revenue:write", "dc:revenue"]
            ),
        ]
    );
    for toolset in [Toolset::Revenue, Toolset::RevenueWrite] {
        assert!(specs.iter().filter(|t| t.toolset == toolset).count() <= 8);
    }
    for t in &specs {
        assert!(t.untrusted_output && !t.always_load && !t.external_channel && !t.expensive);
        assert!(t.description.chars().count() <= 1000, "{}", t.name);
        let input = (t.input)().to_value();
        if t.access == Access::Write {
            let required = input["required"].as_array().unwrap();
            assert!(required.contains(&json!("idempotency_key")));
            for p in ["idempotency_key", "reason", "confidence"] {
                assert!(input["properties"][p].is_object(), "{} {p}", t.name);
            }
        }
    }
}

#[tokio::test]
async fn an_unfilled_cell_fails_closed() {
    let w = World::new().await;
    for spec in tools(&LateRevenue::new(), &LateGate::new()) {
        let e = (spec.handler)(ToolCall {
            cx: reader(&w),
            args: json!({}),
        })
        .await
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::ServiceUnavailable, "{}", spec.name);
    }
    w.test.close().await.unwrap();
}

// ------------------------------------------------------------------------------- reads

#[tokio::test]
async fn the_read_tools_answer_from_the_fixture_marts_with_names() {
    let Some((w, source)) = world("ag_reads").await else {
        return;
    };
    link_and_override(&w, source).await;
    let cx = reader(&w);

    let summary = ok(
        &w,
        &cx,
        "revenue.get_summary",
        json!({"from": "2026-03-01", "to": "2026-03-31"}),
    )
    .await;
    assert_eq!(summary["tiles"]["mrr_cents"], 21_000);
    assert_eq!(summary["source"], "demo");
    assert!(summary["definitions"].as_array().unwrap().len() == 6);

    let moves = ok(
        &w,
        &cx,
        "revenue.list_movements",
        json!({"from": "2026-03-01", "to": "2026-03-31", "kind": "churn"}),
    )
    .await;
    let rows = moves["items"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["customer"]["name"], "Acme Robotics");
    assert_eq!(rows[0]["mrr_delta_cents"], -7_000);

    let largest = ok(
        &w,
        &cx,
        "revenue.list_movements",
        json!({"from": "2026-01-01", "to": "2026-03-31", "order": "largest", "limit": 1}),
    )
    .await;
    assert_eq!(largest["items"].as_array().unwrap().len(), 1);

    let cohorts = ok(&w, &cx, "revenue.get_cohorts", json!({"mode": "logo"})).await;
    assert_eq!(cohorts["mode"], "logo");
    assert!(!cohorts["cohorts"].as_array().unwrap().is_empty());

    let cash = ok(&w, &cx, "revenue.get_cashflow", json!({})).await;
    assert_eq!(cash["windows"].as_array().unwrap().len(), 5);

    let found = ok(
        &w,
        &cx,
        "revenue.search_customers",
        json!({"q": "cedar", "limit": 5}),
    )
    .await;
    let items = found["items"].as_array().unwrap();
    assert_eq!(items[0]["customer"]["name"], "Cedar Systems");
    assert_eq!(items[0]["customer"]["company"]["key"], "C-7");
    assert!(found["next_cursor"].is_null());
    // No personal-data class: no email.
    assert!(items[0]["email"].is_null());
    let pii = w.cx(agent(
        &[Revenue, CrmPii],
        &["revenue:read", "dc:revenue", "dc:crm.pii"],
    ));
    let with_pii = ok(&w, &pii, "revenue.search_customers", json!({"q": "cedar"})).await;
    assert_eq!(with_pii["items"][0]["email"], "finance@cedar.example");
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn one_customer_by_source_and_id_or_every_customer_of_a_company_by_key() {
    let Some((w, source)) = world("ag_customer").await else {
        return;
    };
    link_and_override(&w, source).await;
    let cx = reader(&w);
    let one = ok(
        &w,
        &cx,
        "revenue.get_customer",
        json!({"source": "demo", "customer_id": "cus_DT7cRdB"}),
    )
    .await;
    let customers = one["customers"].as_array().unwrap();
    assert_eq!(customers.len(), 1);
    assert_eq!(
        customers[0]["customer"]["customer"]["name"],
        "birch.example"
    );
    assert_eq!(
        customers[0]["customer"]["customer"]["customer_id"],
        "cus_DT7cRdB"
    );

    let by_company = ok(&w, &cx, "revenue.get_customer", json!({"company": "C-7"})).await;
    assert_eq!(by_company["company"]["key"], "C-7");
    let customers = by_company["customers"].as_array().unwrap();
    assert_eq!(customers.len(), 1);
    assert_eq!(
        customers[0]["customer"]["customer"]["name"],
        "Cedar Systems"
    );

    let none = ok(&w, &cx, "revenue.get_customer", json!({"company": "C-99"})).await;
    assert!(none["customers"].as_array().unwrap().is_empty());

    // Neither a customer nor a company, and both at once, are refused.
    for args in [
        json!({}),
        json!({"company": "C-7", "customer_id": "cus_DT7cRdB", "source": "demo"}),
        json!({"customer_id": "cus_DT7cRdB"}),
    ] {
        let e = call(&w, &LateGate::new(), &cx, "revenue.get_customer", args)
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::ValidationFailed);
    }
    let missing = call(
        &w,
        &LateGate::new(),
        &cx,
        "revenue.get_customer",
        json!({"source": "demo", "customer_id": "cus_nobody"}),
    )
    .await
    .unwrap_err();
    assert_eq!(missing.code, ErrorCode::NotFound);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn without_dc_revenue_a_tool_answers_with_the_class_hint_and_before_a_build_with_revenue_unavailable()
 {
    let Some((w, _)) = world("ag_access").await else {
        return;
    };
    let no_class = w.cx(agent(&[], &["revenue:read"]));
    for name in [
        "revenue.get_summary",
        "revenue.get_cohorts",
        "revenue.get_cashflow",
        "revenue.search_customers",
    ] {
        let e = call(&w, &LateGate::new(), &no_class, name, json!({}))
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Forbidden, "{name}");
        let hint = e.hint.unwrap_or_default();
        assert!(hint.contains("data_class_required"), "{name}: {hint}");
        assert!(hint.contains("dc:revenue"), "{name}: {hint}");
    }
    sqlx::query("UPDATE revenue.build SET is_current = false")
        .execute(w.test.admin())
        .await
        .unwrap();
    w.clock.advance(jiff::SignedDuration::from_secs(60));
    let e = call(
        &w,
        &LateGate::new(),
        &reader(&w),
        "revenue.get_summary",
        json!({}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::ServiceUnavailable);
    assert!(e.hint.unwrap_or_default().contains("revenue_unavailable"));
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_result_stays_within_the_budget() {
    let Some((w, source)) = world("ag_budget").await else {
        return;
    };
    link_and_override(&w, source).await;
    let out = ok(
        &w,
        &reader(&w),
        "revenue.get_summary",
        json!({"from": "2026-01-01", "to": "2026-03-31", "granularity": "day"}),
    )
    .await;
    assert!(serde_json::to_string(&out).unwrap().chars().count() <= 24_000);
    w.test.close().await.unwrap();
}

// ------------------------------------------------------------------------------- propose

/// Records the drafts it gets and answers the review queue's `proposed`.
#[derive(Default)]
struct Recorder {
    drafts: Mutex<Vec<ProposalDraft>>,
}

#[async_trait]
impl ProposalService for Recorder {
    async fn submit(&self, _cx: &Ctx, _draft: ProposalDraft) -> Result<Submitted, ShellError> {
        Err(ShellError::Unavailable("not used".into()))
    }
    async fn gate(&self, _cx: &Ctx, draft: ProposalDraft) -> Result<GateOutcome, ShellError> {
        let mut drafts = self.drafts.lock().unwrap();
        drafts.push(draft);
        let key: HumanKey = format!("PC-{}", drafts.len()).parse().unwrap();
        Ok(GateOutcome::Proposed(key))
    }
    async fn get(&self, _cx: &Ctx, _key: &HumanKey) -> Result<Proposal, ShellError> {
        Err(ShellError::NotFound)
    }
}

fn gate_with(recorder: &Arc<Recorder>) -> LateGate {
    let gate = LateGate::new();
    gate.set(recorder.clone());
    gate
}

fn mapping_args() -> Value {
    json!({
        "kind": "mapping", "idempotency_key": "map-1", "reason": "Same billing domain",
        "confidence": 0.8,
        "source": "quince", "customer_id": CUS, "company_key": "C-1",
        "account_ref": "quince:ws_1", "evidence": "The invoice names Acme Robotics."
    })
}

fn override_args() -> Value {
    json!({
        "kind": "mrr_override", "idempotency_key": "ovr-1", "reason": "Invoiced by hand",
        "source": "toucan", "subscription_id": SUB, "mrr_cents": 4200,
        "effective_from": "2026-11-01T00:00:00Z", "effective_to": "2026-12-01T00:00:00Z",
        "evidence": "Contract note"
    })
}

#[tokio::test]
async fn propose_change_always_goes_through_the_gate_and_answers_proposed() {
    let w = World::new().await;
    w.gate(true).await;
    let recorder = Arc::new(Recorder::default());
    let gate = gate_with(&recorder);
    let cx = w.cx(agent(&[Revenue], AGENT_SCOPES));
    for (args, kind) in [
        (mapping_args(), "revenue.mapping"),
        (override_args(), "revenue.mrr_override"),
    ] {
        let out = call(&w, &gate, &cx, "revenue.propose_change", args)
            .await
            .unwrap()
            .value;
        assert_eq!(out["status"], "proposed");
        assert!(out["proposal"].as_str().unwrap().starts_with("PC-"));
        assert!(
            out["review_url"]
                .as_str()
                .unwrap()
                .starts_with("/review/PC-")
        );
        let drafts = recorder.drafts.lock().unwrap();
        let draft = drafts.last().unwrap();
        assert_eq!(draft.kind, kind);
        assert!(draft.review_required && draft.target_ref.is_none() && !draft.test);
        assert_eq!(
            draft.acl.as_ref().and_then(|a| a.data_class),
            Some(wrapt_core::principal::DataClass::Revenue)
        );
    }
    {
        let drafts = recorder.drafts.lock().unwrap();
        assert_eq!(drafts[0].idempotency_key, "map-1");
        assert_eq!(drafts[0].confidence, Some(0.8));
        assert_eq!(drafts[0].payload["company_key"], "C-1");
        assert_eq!(
            drafts[0].payload["evidence"],
            "The invoice names Acme Robotics."
        );
        assert_eq!(drafts[1].payload["mrr_cents"], 4200);
        assert_eq!(drafts[1].payload["reason"], "Invoiced by hand");
    }

    // Missing pieces are refused before anything is stored.
    for args in [
        json!({"kind": "mapping", "idempotency_key": "x", "source": "quince", "customer_id": CUS,
               "evidence": "e"}),
        json!({"kind": "mapping", "idempotency_key": "x", "source": "quince", "customer_id": CUS,
               "company_key": "C-1"}),
        json!({"kind": "mrr_override", "idempotency_key": "x", "source": "toucan",
               "subscription_id": SUB, "mrr_cents": 1,
               "effective_from": "2026-11-01T00:00:00Z"}),
    ] {
        let e = call(&w, &gate, &cx, "revenue.propose_change", args)
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::ValidationFailed);
    }
    assert_eq!(recorder.drafts.lock().unwrap().len(), 2);

    // No class or no write scope: nothing is stored either.
    let no_class = w.cx(agent(&[], &["revenue:write"]));
    let e = call(
        &w,
        &gate,
        &no_class,
        "revenue.propose_change",
        mapping_args(),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden);
    let guest_cx = w.cx(guest(&[Revenue]));
    let e = call(
        &w,
        &gate,
        &guest_cx,
        "revenue.propose_change",
        mapping_args(),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    assert_eq!(recorder.drafts.lock().unwrap().len(), 2);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn an_unbound_gate_fails_closed() {
    let w = World::new().await;
    w.gate(true).await;
    let cx = w.cx(agent(&[Revenue], AGENT_SCOPES));
    let e = call(
        &w,
        &LateGate::new(),
        &cx,
        "revenue.propose_change",
        mapping_args(),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::ServiceUnavailable);
    w.test.close().await.unwrap();
}

// ------------------------------------------------------------------------------- handlers

fn handler(w: &World, kind: &str) -> Arc<dyn ApplyHandler> {
    wrapt_revenue::apply_handlers(&w.late)
        .into_iter()
        .find(|h| h.kind() == kind)
        .unwrap_or_else(|| panic!("no handler {kind}"))
}

pub(crate) fn view(kind: &str, payload: Value) -> ProposalView {
    ProposalView {
        id: ProposalId::from_uuid(uuid::Uuid::from_u128(
            0x0192_aaaa_0000_7000_8000_0000_0000_0001,
        )),
        key: "PC-7".parse().unwrap(),
        kind: kind.to_owned(),
        class: wrapt_shell_api::ProposalClass::EntityCreate,
        state: ProposalState::Pending,
        target: None,
        base_version: None,
        payload,
        edits: None,
        validated: None,
        applied: None,
        proposer: Actor::User { user_id: user(1) },
        created_by: user(1),
    }
}

pub(crate) async fn apply(
    h: &Arc<dyn ApplyHandler>,
    cx: &Ctx,
    v: &ProposalView,
) -> Result<Applied, ApplyError> {
    h.apply(
        cx,
        &ApplyCall {
            view: v,
            edits: None,
            attempt: Attempt(1),
        },
    )
    .await
}

fn refused_with(error: ApplyError, code: ErrorCode) -> String {
    match error {
        ApplyError::Refused { code: c, message } => {
            assert_eq!(c, code, "{message}");
            message
        }
        other => panic!("not a refusal: {other:?}"),
    }
}

#[test]
fn the_handlers_are_entity_creates_of_the_two_kinds() {
    let late = LateRevenue::new();
    let handlers = wrapt_revenue::apply_handlers(&late);
    let kinds: Vec<_> = handlers.iter().map(|h| h.kind()).collect();
    assert_eq!(kinds, ["revenue.mapping", "revenue.mrr_override"]);
    for h in &handlers {
        assert_eq!(h.class(), wrapt_shell_api::ProposalClass::EntityCreate);
    }
}

fn mapping_payload() -> Value {
    json!({"kind": "mapping", "source": "quince", "customer_id": CUS, "company_key": "C-1",
           "account_ref": "quince:ws_1", "evidence": "The invoice names Acme Robotics."})
}

#[tokio::test]
async fn an_approved_mapping_links_the_customer_manually_with_the_proposal_in_the_evidence() {
    let Some((w, src)) = setup("ag_map_apply").await else {
        return;
    };
    w.crm.add_company("C-1", "Acme Robotics");
    customer(&w, &src, CUS, json!({"name": "Acme Robotics"})).await;
    state(&w, &src, CUS, 5_000).await;
    let h = handler(&w, "revenue.mapping");
    let v = view("revenue.mapping", mapping_payload());

    // The proposer is an agent: it may propose, and the proposal is held for review.
    let proposer = w.cx(agent(&[Revenue], AGENT_SCOPES));
    let validated = h.validate(&proposer, &v, None).await.unwrap();
    assert_eq!(
        validated.policy_floor,
        Some(wrapt_shell_api::PolicyFloor::Review)
    );
    assert_eq!(
        validated.acl.as_ref().and_then(|a| a.data_class),
        Some(Revenue)
    );
    assert_eq!(validated.fields.len(), validated.field_classes.len());
    // An agent cannot apply, whatever the proposal says.
    assert!(apply(&h, &proposer, &v).await.is_err());
    assert_eq!(rows(&w, &src, CUS).await, 0);

    // A member without the admin role cannot approve; neither can an admin without the class.
    let member_cx = w.cx(member(&[Revenue]));
    refused_with(
        h.validate(&member_cx, &v, None).await.unwrap_err(),
        ErrorCode::Forbidden,
    );
    refused_with(
        apply(&h, &member_cx, &v).await.unwrap_err(),
        ErrorCode::Forbidden,
    );
    let no_class = w.cx(admin(&[]));
    refused_with(
        apply(&h, &no_class, &v).await.unwrap_err(),
        ErrorCode::Forbidden,
    );
    assert_eq!(rows(&w, &src, CUS).await, 0);

    // A revenue admin approves.
    let maya = w.cx(admin(&[Revenue]));
    h.validate(&maya, &v, None).await.unwrap();
    let applied = apply(&h, &maya, &v).await.unwrap();
    assert_eq!(applied.inverse["customer_id"], CUS);
    assert_eq!(
        applied
            .created_ref
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("stripe:quince:cus_DT7cMap01")
    );
    let entity = applied.created_id.unwrap();
    let link = current(&w, &src, CUS).await.unwrap();
    assert_eq!(link.0.as_deref(), Some("quince:ws_1"));
    assert_eq!(link.1.as_deref(), Some("manual"));
    assert_eq!(link.2.as_deref(), Some("C-1"));
    assert_eq!(link.3.as_deref(), Some("manual"));
    let evidence: Value = sqlx::query_scalar(
        "SELECT evidence FROM revenue.customer_link WHERE source_id = $1 AND stripe_customer_id = $2 AND valid_to IS NULL",
    )
    .bind(src.id)
    .bind(CUS)
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(evidence["proposal"], "PC-7");
    let via: String = sqlx::query_scalar(
        "SELECT created_via FROM revenue.customer_link WHERE source_id = $1 AND stripe_customer_id = $2 AND valid_to IS NULL",
    )
    .bind(src.id)
    .bind(CUS)
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(via, "manual");

    // Applying again changes nothing.
    let again = apply(&h, &maya, &v).await.unwrap();
    assert_eq!(again.created_id, Some(entity));
    assert_eq!(rows(&w, &src, CUS).await, 1);

    // The reviewer sees names.
    let DiffDoc::EntityCreate { fields, .. } = h.render_diff(&maya, &v).await.unwrap() else {
        panic!("not an entity create");
    };
    let text = serde_json::to_string(&fields).unwrap();
    assert!(
        text.contains("Acme Robotics") && text.contains("C-1"),
        "{text}"
    );

    // Reverting restores the state before (no link).
    h.revert(
        &maya,
        &wrapt_shell_api::RevertCall {
            view: &v,
            applied: &applied,
            attempt: Attempt(2),
        },
    )
    .await
    .unwrap();
    let after = current(&w, &src, CUS).await;
    assert!(after.is_none_or(|l| l.1.as_deref() != Some("manual")));
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_mapping_to_an_unknown_company_or_customer_is_refused_at_validate() {
    let Some((w, src)) = setup("ag_map_invalid").await else {
        return;
    };
    customer(&w, &src, CUS, json!({"name": "Acme Robotics"})).await;
    state(&w, &src, CUS, 5_000).await;
    let h = handler(&w, "revenue.mapping");
    let maya = w.cx(admin(&[Revenue]));
    let unknown_company = view("revenue.mapping", mapping_payload());
    refused_with(
        h.validate(&maya, &unknown_company, None).await.unwrap_err(),
        ErrorCode::ValidationFailed,
    );
    w.crm.add_company("C-1", "Acme Robotics");
    let mut payload = mapping_payload();
    payload["customer_id"] = json!("cus_nobody");
    refused_with(
        h.validate(&maya, &view("revenue.mapping", payload), None)
            .await
            .unwrap_err(),
        ErrorCode::NotFound,
    );
    let mut payload = mapping_payload();
    payload["evidence"] = json!("");
    refused_with(
        h.validate(&maya, &view("revenue.mapping", payload), None)
            .await
            .unwrap_err(),
        ErrorCode::ValidationFailed,
    );
    assert_eq!(rows(&w, &src, CUS).await, 0);
    w.test.close().await.unwrap();
}

fn override_payload(from: &str, to: Option<&str>, cents: i64) -> Value {
    json!({"kind": "mrr_override", "source": "toucan", "subscription_id": SUB,
           "mrr_cents": cents, "effective_from": from, "effective_to": to,
           "reason": "Invoiced by hand", "evidence": "Contract note"})
}

async fn override_rows(w: &World) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM revenue.mrr_override WHERE deleted_at IS NULL")
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn an_approved_mrr_override_is_written_and_pushed_and_an_overlap_writes_nothing() {
    let Some((w, _)) = mrr_world("ag_ovr_apply").await else {
        return;
    };
    let h = handler(&w, "revenue.mrr_override");
    let maya = w.cx(admin(&[Revenue]));
    let proposer = w.cx(agent(&[Revenue], AGENT_SCOPES));
    let v = view(
        "revenue.mrr_override",
        override_payload("2026-11-01T00:00:00Z", Some("2026-12-01T00:00:00Z"), 4_200),
    );

    h.validate(&proposer, &v, None).await.unwrap();
    // Only a revenue admin approves.
    let member_cx = w.cx(member(&[Revenue]));
    refused_with(
        apply(&h, &member_cx, &v).await.unwrap_err(),
        ErrorCode::Forbidden,
    );
    assert!(apply(&h, &proposer, &v).await.is_err());
    assert_eq!(override_rows(&w).await, 0);

    let before: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs.job WHERE kind = 'revenue.dict_push' AND unique_key = 'dict_push:subscription_mrr_overrides'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    let applied = apply(&h, &maya, &v).await.unwrap();
    assert_eq!(override_rows(&w).await, 1);
    let svc = wrapt_revenue::service(w.deps.clone());
    let list = svc
        .list_mrr_overrides(&maya, &ConfigQuery::default())
        .await
        .unwrap();
    assert_eq!(list.items.len(), 1);
    assert_eq!(list.items[0].mrr_cents, 4_200);
    assert_eq!(list.items[0].stripe_customer_id, OVR_CUS);
    assert!(
        list.items[0].evidence.as_deref().unwrap().contains("PC-7"),
        "{:?}",
        list.items[0].evidence
    );
    assert_eq!(applied.inverse["override"], json!(list.items[0].id));
    assert_eq!(
        applied
            .created_ref
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("stripe:toucan:cus_DT7cOvr01")
    );
    let pushes: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs.job WHERE kind = 'revenue.dict_push' AND unique_key = 'dict_push:subscription_mrr_overrides'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert!(pushes >= 1 && pushes >= before);

    // The same proposal applied again is the same override.
    let again = apply(&h, &maya, &v).await.unwrap();
    assert_eq!(again.created_id, applied.created_id);
    assert!(applied.created_id.is_some());
    assert_eq!(override_rows(&w).await, 1);

    // Another proposal for an overlapping range: validate refuses, apply refuses, nothing written.
    let clash = ProposalView {
        key: "PC-8".parse().unwrap(),
        id: ProposalId::from_uuid(uuid::Uuid::from_u128(
            0x0192_aaaa_0000_7000_8000_0000_0000_0002,
        )),
        ..view(
            "revenue.mrr_override",
            override_payload("2026-11-15T00:00:00Z", None, 100),
        )
    };
    let message = refused_with(
        h.validate(&maya, &clash, None).await.unwrap_err(),
        ErrorCode::Conflict,
    );
    assert!(message.contains("overlapping_override"), "{message}");
    let message = refused_with(
        apply(&h, &maya, &clash).await.unwrap_err(),
        ErrorCode::Conflict,
    );
    assert!(message.contains("overlapping_override"), "{message}");
    assert_eq!(override_rows(&w).await, 1);

    // The reviewer sees amounts and the customer.
    let DiffDoc::EntityCreate { fields, .. } = h.render_diff(&maya, &v).await.unwrap() else {
        panic!("not an entity create");
    };
    let text = serde_json::to_string(&fields).unwrap();
    assert!(text.contains("42.00") && text.contains(SUB), "{text}");

    // Reverting removes the override it created.
    h.revert(
        &maya,
        &wrapt_shell_api::RevertCall {
            view: &v,
            applied: &applied,
            attempt: Attempt(2),
        },
    )
    .await
    .unwrap();
    assert_eq!(override_rows(&w).await, 0);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn an_override_for_an_unknown_subscription_or_with_a_bad_range_is_refused_at_validate() {
    let Some((w, _)) = mrr_world("ag_ovr_invalid").await else {
        return;
    };
    let h = handler(&w, "revenue.mrr_override");
    let maya = w.cx(admin(&[Revenue]));
    let mut unknown = override_payload("2026-11-01T00:00:00Z", None, 100);
    unknown["subscription_id"] = json!("sub_nobody");
    refused_with(
        h.validate(&maya, &view("revenue.mrr_override", unknown), None)
            .await
            .unwrap_err(),
        ErrorCode::ValidationFailed,
    );
    let backwards = override_payload("2026-12-01T00:00:00Z", Some("2026-11-01T00:00:00Z"), 100);
    refused_with(
        h.validate(&maya, &view("revenue.mrr_override", backwards), None)
            .await
            .unwrap_err(),
        ErrorCode::ValidationFailed,
    );
    let negative = override_payload("2026-11-01T00:00:00Z", None, -1);
    refused_with(
        h.validate(&maya, &view("revenue.mrr_override", negative), None)
            .await
            .unwrap_err(),
        ErrorCode::ValidationFailed,
    );
    assert_eq!(override_rows(&w).await, 0);
    w.test.close().await.unwrap();
}
