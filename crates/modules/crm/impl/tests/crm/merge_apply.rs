//! The `crm.merge` proposal (CC6 D11): the MCP tool proposes it with review forced, `validate`
//! checks the pair, and `apply` merges as the reviewing administrator through the ledger.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use wrapt_core::{Ctx, ErrorCode, actor::AgentKind};
use wrapt_mcp_api::{ToolCall, ToolError};
use wrapt_shell_api::{
    ApplyCall, ApplyError, ApplyHandler, Attempt, DiffDoc, GateOutcome, PolicyFloor, Proposal,
    ProposalClass, ProposalDraft, ProposalId, ProposalService, ProposalState, ProposalView,
    RevertCall, ShellError, Submitted, Target,
};

use crate::support::{Fx, admin, cmd, member, pii_admin, pii_member, user};

/// Records the drafts the CRM gates and answers `PC-n` as a review queue would.
#[derive(Default)]
struct Recorder {
    drafts: Mutex<Vec<ProposalDraft>>,
}

#[async_trait]
impl ProposalService for Recorder {
    async fn submit(&self, _: &Ctx, _: ProposalDraft) -> Result<Submitted, ShellError> {
        Err(ShellError::NotFound)
    }
    async fn gate(&self, _: &Ctx, draft: ProposalDraft) -> Result<GateOutcome, ShellError> {
        let mut drafts = self.drafts.lock().unwrap();
        drafts.push(draft);
        Ok(GateOutcome::Proposed(
            format!("PC-{}", drafts.len()).parse().unwrap(),
        ))
    }
    async fn get(&self, _: &Ctx, _: &wrapt_core::refs::HumanKey) -> Result<Proposal, ShellError> {
        Err(ShellError::NotFound)
    }
}

fn handler(fx: &Fx) -> Arc<dyn ApplyHandler> {
    wrapt_crm::apply_handlers(&fx.late)
        .into_iter()
        .find(|h| h.kind() == "crm.merge")
        .unwrap()
}

/// C-1 "Kestrel Robotics" (survivor) and C-2 "Kestrel Robotics Ltd" (loser), each with a deal;
/// P-1 "Ada Example" (survivor) and P-2 "Ada E. Example" (loser).
async fn world() -> Fx {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    for (name, site) in [
        ("Kestrel Robotics", "kestrel-robotics.example"),
        ("Kestrel Robotics Ltd", "kestrel-ltd.example"),
    ] {
        fx.service
            .create_company(
                &cx,
                cmd(json!({"name": name, "website": site, "deal": {}, "owner_id": user(1)})),
            )
            .await
            .unwrap();
    }
    for (name, email) in [
        ("Ada Example", "ada@kestrel.example"),
        ("Ada E. Example", "ada.e@kestrel-ltd.example"),
    ] {
        fx.service
            .create_person(
                &cx,
                cmd(json!({"full_name": name, "emails": [{"email": email, "primary": true}]})),
            )
            .await
            .unwrap();
    }
    fx
}

async fn tool(fx: &Fx, cx: &Ctx, args: Value) -> Result<Value, ToolError> {
    let spec = wrapt_crm::mcp_tools(fx.late.clone())
        .into_iter()
        .find(|t| t.name == "crm.propose_merge")
        .unwrap();
    (spec.handler)(ToolCall {
        cx: cx.clone(),
        args,
    })
    .await
    .map(|o| o.value)
}

fn view(fx: &Fx, target: &str, id: uuid::Uuid, payload: Value) -> ProposalView {
    let proposer = fx.agent_cx(AgentKind::Thread, true).actor().clone();
    ProposalView {
        id: ProposalId::new(),
        key: "PC-1".parse().unwrap(),
        kind: "crm.merge".into(),
        class: ProposalClass::EntityPatch,
        state: ProposalState::Pending,
        target: Some(Target {
            reference: target.parse().unwrap(),
            id,
        }),
        base_version: None,
        payload,
        edits: None,
        validated: None,
        applied: None,
        created_by: proposer.user_id(),
        proposer,
    }
}

async fn company_id(fx: &Fx, n: i64) -> uuid::Uuid {
    sqlx::query_scalar("SELECT id FROM crm.company WHERE number = $1")
        .bind(n)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn person_id(fx: &Fx, n: i64) -> uuid::Uuid {
    sqlx::query_scalar("SELECT id FROM crm.person WHERE number = $1")
        .bind(n)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn company_view(fx: &Fx) -> ProposalView {
    view(
        fx,
        "C-2",
        company_id(fx, 2).await,
        json!({"entity": "company", "into": "C-1", "reason": "Same company, new legal name"}),
    )
}

fn apply_call(view: &ProposalView, n: u64) -> ApplyCall<'_> {
    ApplyCall {
        view,
        edits: None,
        attempt: Attempt(n),
    }
}

fn code(error: ApplyError) -> ErrorCode {
    match error {
        ApplyError::Refused { code, .. } => code,
        other => panic!("not refused: {other:?}"),
    }
}

#[tokio::test]
async fn the_tool_proposes_with_review_forced_even_under_a_direct_grant() {
    let fx = world().await;
    let gate = Arc::new(Recorder::default());
    fx.late.gate().set(gate.clone());
    // A direct crm:write grant would apply other writes at once.
    let cx = fx.agent_cx(AgentKind::Thread, true);
    let out = tool(
        &fx,
        &cx,
        json!({"from": "C-2", "into": "C-1", "reason": "Same domain family", "fields": {"source": "loser"},
               "idempotency_key": "pm-1"}),
    )
    .await
    .unwrap();
    assert_eq!(out["status"], "proposed");
    assert_eq!(out["proposal"], "PC-1");
    let drafts = gate.drafts.lock().unwrap().clone();
    assert_eq!(drafts.len(), 1);
    let d = &drafts[0];
    assert!(d.review_required);
    assert_eq!(d.kind, "crm.merge");
    assert_eq!(d.target_ref.as_ref().unwrap().to_string(), "C-2");
    assert_eq!(d.payload["entity"], "company");
    assert_eq!(d.payload["into"], "C-1");
    assert_eq!(d.payload["fields"], json!({"source": "loser"}));
    assert_eq!(d.payload["reason"], "Same domain family");
    // Nothing merged.
    let c = fx.service.company(&fx.cx(member(1)), "C-2").await.unwrap();
    assert_eq!(c.status.as_str(), "active");
}

#[tokio::test]
async fn the_tool_refuses_bad_arguments() {
    let fx = world().await;
    fx.late.gate().set(Arc::new(Recorder::default()));
    let cx = fx.agent_cx(AgentKind::Thread, true);
    for args in [
        json!({"from": "D-1", "into": "C-1", "reason": "x", "idempotency_key": "b-1"}),
        json!({"from": "C-2", "into": "P-1", "reason": "x", "idempotency_key": "b-2"}),
        json!({"from": "P-2", "into": "P-1", "deal_survivors": [{"pipeline": "sales", "deal": "D-1"}], "reason": "x", "idempotency_key": "b-3"}),
        json!({"from": "C-2", "into": "C-1", "fields": {"source": "both"}, "reason": "x", "idempotency_key": "b-4"}),
    ] {
        let e = tool(&fx, &cx, args.clone()).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::ValidationFailed, "{args}");
    }
}

#[tokio::test]
async fn validate_always_floors_at_review_and_reports_the_loser() {
    let fx = world().await;
    let h = handler(&fx);
    let v = company_view(&fx).await;
    let validated = h.validate(&fx.cx(member(1)), &v, None).await.unwrap();
    assert_eq!(validated.policy_floor, Some(PolicyFloor::Review));
    assert_eq!(validated.current["status"], "active");
    assert!(validated.version.is_some());
    assert_eq!(h.class(), ProposalClass::EntityPatch);
}

#[tokio::test]
async fn validate_refuses_a_merged_an_acl_mismatched_or_mismatching_pair() {
    let fx = world().await;
    let h = handler(&fx);
    let v = company_view(&fx).await;
    // A person key with a company payload.
    let wrong = view(
        &fx,
        "P-2",
        person_id(&fx, 2).await,
        json!({"entity": "company", "into": "C-1"}),
    );
    assert_eq!(
        code(
            h.validate(&fx.cx(member(1)), &wrong, None)
                .await
                .unwrap_err()
        ),
        ErrorCode::ValidationFailed
    );
    // Itself.
    let itself = view(
        &fx,
        "C-2",
        company_id(&fx, 2).await,
        json!({"entity": "company", "into": "C-2"}),
    );
    assert_eq!(
        code(
            h.validate(&fx.cx(member(1)), &itself, None)
                .await
                .unwrap_err()
        ),
        ErrorCode::ValidationFailed
    );
    // Different visibility.
    sqlx::query("UPDATE crm.company SET visibility = 'restricted', acl_principals = ARRAY[$1]::uuid[] WHERE number = 2")
        .bind(user(1).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        code(h.validate(&fx.cx(member(1)), &v, None).await.unwrap_err()),
        ErrorCode::Conflict
    );
    sqlx::query(
        "UPDATE crm.company SET visibility = 'org', acl_principals = '{}' WHERE number = 2",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    // Already merged.
    fx.service
        .merge_company(&fx.cx(admin(1)), "C-2", cmd(json!({"into": "C-1"})), None)
        .await
        .unwrap();
    assert_eq!(
        code(h.validate(&fx.cx(member(1)), &v, None).await.unwrap_err()),
        ErrorCode::Conflict
    );
}

#[tokio::test]
async fn approving_as_an_admin_merges_and_a_replay_is_fenced_by_the_ledger() {
    let fx = world().await;
    let h = handler(&fx);
    let v = company_view(&fx).await;
    let reviewer = fx.cx(admin(2));
    let applied = h.apply(&reviewer, &apply_call(&v, 1)).await.unwrap();
    assert!(applied.version.is_some());
    assert_eq!(applied.inverse["into"], "C-1");
    let loser = fx.service.company(&reviewer, "C-1").await.unwrap();
    assert_eq!(loser.key, "C-1");
    let gone: String = sqlx::query_scalar("SELECT status FROM crm.company WHERE number = 2")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(gone, "merged");
    let events = fx.events("crm.company.merged").await;
    assert_eq!(events.len(), 1);
    // The deal moved to the survivor.
    let deals: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM crm.deal d JOIN crm.company c ON c.id = d.company_id WHERE c.number = 1 AND d.status <> 'merged'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert!(deals >= 1);
    // The same call again returns the recorded result and merges nothing more.
    let again = h.apply(&reviewer, &apply_call(&v, 1)).await.unwrap();
    assert_eq!(again, applied);
    assert_eq!(fx.events("crm.company.merged").await.len(), 1);
    // A later attempt for an applied operation also returns the recorded result.
    let later = h.apply(&reviewer, &apply_call(&v, 2)).await.unwrap();
    assert_eq!(later, applied);
}

#[tokio::test]
async fn approving_as_a_member_or_an_agent_fails_and_merges_nothing() {
    let fx = world().await;
    let h = handler(&fx);
    let v = company_view(&fx).await;
    for cx in [fx.cx(member(2)), fx.agent_cx(AgentKind::Thread, true)] {
        let e = h.apply(&cx, &apply_call(&v, 1)).await.unwrap_err();
        assert_eq!(code(e), ErrorCode::Forbidden);
    }
    let status: String = sqlx::query_scalar("SELECT status FROM crm.company WHERE number = 2")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "active");
    assert!(fx.events("crm.company.merged").await.is_empty());
    // The refusal rolled the ledger back: an administrator can still apply it.
    h.apply(&fx.cx(admin(2)), &apply_call(&v, 2)).await.unwrap();
}

#[tokio::test]
async fn a_stale_loser_version_is_stale() {
    let fx = world().await;
    let h = handler(&fx);
    let mut v = company_view(&fx).await;
    v.base_version = Some(wrapt_core::Version::try_from(99).unwrap());
    let e = h
        .apply(&fx.cx(admin(2)), &apply_call(&v, 1))
        .await
        .unwrap_err();
    assert!(matches!(e, ApplyError::Stale { .. }), "{e:?}");
}

#[tokio::test]
async fn a_person_merge_applies_as_an_admin_and_cannot_be_reverted() {
    let fx = world().await;
    let h = handler(&fx);
    let v = view(
        &fx,
        "P-2",
        person_id(&fx, 2).await,
        json!({"entity": "person", "into": "P-1", "reason": "Same person"}),
    );
    let validated = h.validate(&fx.cx(pii_member(1)), &v, None).await.unwrap();
    assert_eq!(validated.policy_floor, Some(PolicyFloor::Review));
    let reviewer = fx.cx(pii_admin(2));
    let applied = h.apply(&reviewer, &apply_call(&v, 1)).await.unwrap();
    assert_eq!(applied.inverse["into"], "P-1");
    let status: String = sqlx::query_scalar("SELECT status FROM crm.person WHERE number = 2")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "merged");
    assert_eq!(fx.events("crm.person.merged").await.len(), 1);
    let e = h
        .revert(
            &reviewer,
            &RevertCall {
                view: &v,
                applied: &applied,
                attempt: Attempt(1),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(e, ApplyError::Unsupported);
}

#[tokio::test]
async fn a_person_merge_needs_the_pii_class_to_propose_and_to_approve() {
    let fx = world().await;
    let h = handler(&fx);
    let v = view(
        &fx,
        "P-2",
        person_id(&fx, 2).await,
        json!({"entity": "person", "into": "P-1"}),
    );
    // Proposing without the class is refused like a personal field edit.
    let e = h.validate(&fx.cx(member(1)), &v, None).await.unwrap_err();
    assert_eq!(code(e), ErrorCode::Forbidden);
    h.validate(&fx.cx(pii_member(1)), &v, None).await.unwrap();
    // An administrator without the class cannot approve: nothing changes.
    let e = h
        .apply(&fx.cx(admin(2)), &apply_call(&v, 1))
        .await
        .unwrap_err();
    assert_eq!(code(e), ErrorCode::Forbidden);
    let status: String = sqlx::query_scalar("SELECT status FROM crm.person WHERE number = 2")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "active");
    assert_eq!(
        fx.scalar::<i64>("SELECT count(*) FROM crm.merge_record")
            .await,
        0
    );
    // The refusal rolled the ledger back: an administrator with the class can still apply it.
    h.apply(&fx.cx(pii_admin(2)), &apply_call(&v, 2))
        .await
        .unwrap();
}

#[tokio::test]
async fn the_diff_names_the_status_the_survivor_and_the_choices() {
    let fx = world().await;
    let h = handler(&fx);
    let mut v = company_view(&fx).await;
    v.payload["fields"] = json!({"source": "loser"});
    let DiffDoc::EntityPatch { rows } = h.render_diff(&fx.cx(member(1)), &v).await.unwrap() else {
        panic!("not an entity patch");
    };
    let fields: Vec<_> = rows.iter().map(|r| r.field.as_str()).collect();
    assert_eq!(fields, ["status", "merged into", "source", "deal in sales"]);
    assert_eq!(rows[0].after, json!("merged"));
    assert_eq!(rows[1].after, json!("C-1"));
}

/// The kept and the merged-away deal of the diff's deal row, as `(ref, stage)` pairs.
fn deal_row(rows: &[wrapt_shell_api::DiffRow]) -> ((String, String), (String, String)) {
    let row = rows
        .iter()
        .find(|r| r.field == "deal in sales")
        .expect("a deal row");
    let side = |v: &Value| {
        (
            v["ref"].as_str().unwrap().to_owned(),
            v["stage"].as_str().unwrap().to_owned(),
        )
    };
    (side(&row.after), side(&row.before))
}

async fn rows_of(fx: &Fx, v: &ProposalView) -> Vec<wrapt_shell_api::DiffRow> {
    let DiffDoc::EntityPatch { rows } =
        handler(fx).render_diff(&fx.cx(member(1)), v).await.unwrap()
    else {
        panic!("not an entity patch");
    };
    rows
}

#[tokio::test]
async fn opposite_deal_choices_render_as_different_reviews_and_the_default_is_shown() {
    let fx = world().await;
    let default = company_view(&fx).await;
    // No choice: the survivor's deal D-1 is kept and the loser's D-2 merged away.
    let rows = rows_of(&fx, &default).await;
    assert_eq!(
        deal_row(&rows),
        (
            ("D-1".into(), "Inbound".into()),
            ("D-2".into(), "Inbound".into())
        )
    );
    let mut keep_survivor = company_view(&fx).await;
    keep_survivor.payload["deal_survivors"] = json!([{"pipeline": "sales", "deal": "D-1"}]);
    let mut keep_loser = company_view(&fx).await;
    keep_loser.payload["deal_survivors"] = json!([{"pipeline": "sales", "deal": "D-2"}]);
    let (a, b) = (
        rows_of(&fx, &keep_survivor).await,
        rows_of(&fx, &keep_loser).await,
    );
    assert_eq!(a, rows, "an explicit survivor's deal equals the default");
    assert_ne!(a, b);
    assert_eq!(deal_row(&b).0.0, "D-2");
    assert_eq!(deal_row(&b).1.0, "D-1");
}

#[tokio::test]
async fn an_applied_merge_still_renders_its_deal_row() {
    let fx = world().await;
    let mut v = company_view(&fx).await;
    v.payload["deal_survivors"] = json!([{"pipeline": "sales", "deal": "D-2"}]);
    let applied = handler(&fx)
        .apply(&fx.cx(admin(2)), &apply_call(&v, 1))
        .await
        .unwrap();
    v.state = ProposalState::Applied;
    v.applied = Some(wrapt_shell_api::Applied {
        version: applied.version,
        created_ref: None,
        created_id: None,
        at: applied.at,
        inverse: applied.inverse,
    });
    let rows = rows_of(&fx, &v).await;
    let (kept, merged) = deal_row(&rows);
    assert_eq!((kept.0.as_str(), merged.0.as_str()), ("D-2", "D-1"));
}

#[tokio::test]
async fn the_four_kinds_are_registered() {
    let fx = world().await;
    let mut kinds: Vec<_> = wrapt_crm::apply_handlers(&fx.late)
        .iter()
        .map(|h| h.kind())
        .collect();
    kinds.sort_unstable();
    assert_eq!(
        kinds,
        ["crm.create", "crm.deal_close", "crm.field", "crm.merge"]
    );
    let _ = pii_member(1);
}
