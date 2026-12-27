//! The `campaigns.access_grant` proposal (CM5b group A): the filing protocol of an agent's grant
//! (always a proposal, one open proposal per partner, recoverable), the handler that records the
//! access when a person approves, and the pending marker on the partner.

#![allow(clippy::needless_pass_by_value)]

use std::sync::Arc;

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_campaigns::testkit::{self, FailAt};
use wrapt_campaigns_api::{AccessInput, Campaign, CampaignsError, Partner, PartnerQuery};
use wrapt_core::actor::{AgentInfo, AgentKind};
use wrapt_core::id::GrantId;
use wrapt_core::principal::{
    AgentScope, DataClass, DataClassSet, PolicyKey, PolicyMode, Principal, PrincipalKind, Role,
    WritePolicies,
};
use wrapt_core::{Actor, Ctx, ErrorCode};
use wrapt_shell_api::{
    ApplyCall, ApplyError, ApplyHandler, Attempt, DiffDoc, Operation, PolicyFloor, ProposalClass,
    ProposalId, ProposalState, ProposalView, RevertCall, Settled, Target,
};

use crate::support::{Fx, GateMode, agent, cmd, create, member, user};

const KIND: &str = "campaigns.access_grant";

fn handler(fx: &Fx) -> Arc<dyn ApplyHandler> {
    wrapt_campaigns::apply_handlers(&fx.late)
        .into_iter()
        .find(|h| h.kind() == KIND)
        .unwrap()
}

/// People `P-1` (Maya), `P-2`, a draft campaign owned by user 1 and two partners.
async fn setup() -> (Fx, Principal, Campaign, Partner, Partner) {
    let fx = Fx::new().await;
    fx.people.person("P-1", "Maya Fictional");
    fx.people.person("P-2", "Omar Fictional");
    fx.keys.person("P-1");
    fx.keys.person("P-2");
    let owner = member(1);
    let c = fx.draft(&owner, "Partner outreach").await;
    let p = add(&fx, &owner, &c, "P-1").await;
    let q = add(&fx, &owner, &c, "P-2").await;
    (fx, owner, c, p, q)
}

async fn add(fx: &Fx, owner: &Principal, c: &Campaign, person: &str) -> Partner {
    fx.partners
        .create_partner(
            &fx.cx(owner.clone()),
            &c.key,
            cmd(json!({"person_key": person, "outlet": "Fictional Blog"})),
        )
        .await
        .unwrap()
}

fn grant() -> AccessInput {
    cmd(json!({
        "kind": "trial", "length_days": 30, "workspace": "Fictional Blog team",
        "note": "Reach me at maya.fictional@blog.example", "granted_at": "2026-11-02"
    }))
}

async fn reload(fx: &Fx, owner: &Principal, c: &Campaign, id: Uuid) -> Partner {
    fx.partners
        .partner(&fx.cx(owner.clone()), &c.key, id)
        .await
        .unwrap()
        .partner
}

/// A caller whose `campaigns:write` grant has `mode`, acting for user 1.
fn agent_with(fx: &Fx, kind: AgentKind, mode: PolicyMode) -> Ctx {
    let reference = match kind {
        AgentKind::Thread => "TH-5",
        AgentKind::LoopRun => "L-8/run-1",
        AgentKind::Ask => "ask:0192f000-0000-7000-8000-00000000a5c1",
    };
    let info = AgentInfo {
        kind,
        reference: reference.parse().unwrap(),
        grant_id: GrantId::new(),
        provider: "codex".to_owned(),
    };
    let policies =
        WritePolicies::new().with(PolicyKey::Scope("campaigns:write".parse().unwrap()), mode);
    let principal = Principal::new(user(1), Role::Member, PrincipalKind::Agent).with_agent(
        AgentScope::new(
            info.grant_id,
            info.reference.clone(),
            "2030-01-01T00:00:00Z".parse().unwrap(),
        )
        .with_policies(policies),
    );
    Ctx::builder(
        Actor::Agent {
            user_id: user(1),
            agent: info,
        },
        principal,
        fx.clock.clone(),
    )
    .build()
    .unwrap()
}

async fn propose(
    fx: &Fx,
    cx: &Ctx,
    key: &str,
    c: &Campaign,
    p: &Partner,
) -> Result<Value, CampaignsError> {
    Box::pin(testkit::propose_access(
        &fx.deps,
        cx,
        key,
        &c.key,
        p.id,
        p.version,
        &grant(),
        None,
    ))
    .await
}

async fn count(fx: &Fx, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

// ---- filing -----------------------------------------------------------------------------------

#[tokio::test]
async fn an_access_grant_is_always_a_proposal_and_the_marker_keeps_the_version() {
    let (fx, owner, c, p, q) = setup().await;
    // A direct grant, a review grant and a person each get a proposal, never an applied grant.
    let direct = agent_with(&fx, AgentKind::Thread, PolicyMode::Direct);
    let review = agent_with(&fx, AgentKind::LoopRun, PolicyMode::Review);
    let person = fx.cx(owner.clone());
    let r = propose(&fx, &direct, "k1", &c, &p).await.unwrap();
    assert_eq!(r["status"], "proposed");
    assert_eq!(r["proposal"], "PC-1");
    assert_eq!(r["campaign"], c.key);
    let r = propose(&fx, &review, "k2", &c, &q).await.unwrap();
    assert_eq!(r["status"], "proposed");
    let filed = fx.gate.filed();
    assert_eq!(filed.len(), 2);
    assert!(
        filed
            .iter()
            .all(|d| d.kind == KIND && d.review_required && d.target_ref.is_some())
    );
    assert_eq!(filed[0].payload["partner_id"], json!(p.id));
    assert_eq!(filed[0].payload["expected_version"], json!(p.version));
    assert_eq!(filed[0].payload["campaign"], json!(c.key));
    // The marker shows the proposal and the partner's version does not move.
    let now = reload(&fx, &owner, &c, p.id).await;
    assert_eq!(now.access_proposal.unwrap().proposal_key, "PC-1");
    assert_eq!(now.version, p.version);
    assert!(
        now.access.is_none(),
        "nothing is recorded until a person approves"
    );
    // A person who files by hand also gets a proposal.
    let r3 = fx.draft(&owner, "Second").await;
    let z = add(&fx, &owner, &r3, "P-1").await;
    let r = Box::pin(testkit::propose_access(
        &fx.deps,
        &person,
        "k3",
        &r3.key,
        z.id,
        z.version,
        &grant(),
        None,
    ))
    .await
    .unwrap();
    assert_eq!(r["status"], "proposed");
    assert_eq!(fx.gate.filed().len(), 3);
}

#[tokio::test]
async fn a_deny_grant_is_forbidden_and_a_record_only_grant_is_recorded_without_a_marker() {
    let (fx, owner, c, p, q) = setup().await;
    let deny = agent_with(&fx, AgentKind::Thread, PolicyMode::Deny);
    assert_eq!(
        propose(&fx, &deny, "k1", &c, &p).await.unwrap_err(),
        CampaignsError::Forbidden
    );
    assert!(fx.gate.filed().is_empty());
    fx.gate.set_mode(GateMode::Recorded);
    let rec = agent_with(&fx, AgentKind::Thread, PolicyMode::RecordOnly);
    let r = propose(&fx, &rec, "k2", &c, &q).await.unwrap();
    assert_eq!(r["status"], "recorded");
    assert!(
        reload(&fx, &owner, &c, q.id)
            .await
            .access_proposal
            .is_none()
    );
    assert!(
        reload(&fx, &owner, &c, p.id)
            .await
            .access_proposal
            .is_none()
    );
}

#[tokio::test]
async fn a_second_filing_while_open_is_409_and_a_new_one_replaces_a_decided_marker() {
    let (fx, owner, c, p, _) = setup().await;
    let a = agent_with(&fx, AgentKind::Thread, PolicyMode::Review);
    let b = agent_with(&fx, AgentKind::LoopRun, PolicyMode::Review);
    propose(&fx, &a, "k1", &c, &p).await.unwrap();
    for state in [ProposalState::Pending, ProposalState::Approved] {
        fx.gate.set_state("PC-1", state);
        assert_eq!(
            propose(&fx, &b, "k2", &c, &p).await.unwrap_err(),
            CampaignsError::AccessProposalPending
        );
    }
    // The same source, another key, is refused as well.
    assert_eq!(
        propose(&fx, &a, "k3", &c, &p).await.unwrap_err(),
        CampaignsError::AccessProposalPending
    );
    assert_eq!(fx.gate.filed().len(), 1);
    // Once rejected the marker is hidden, and a new filing replaces it.
    fx.gate.set_state("PC-1", ProposalState::Rejected);
    assert!(
        reload(&fx, &owner, &c, p.id)
            .await
            .access_proposal
            .is_none()
    );
    let r = propose(&fx, &b, "k2", &c, &p).await.unwrap();
    assert_eq!(r["proposal"], "PC-2");
    assert_eq!(
        reload(&fx, &owner, &c, p.id)
            .await
            .access_proposal
            .unwrap()
            .proposal_key,
        "PC-2"
    );
}

#[tokio::test]
async fn nothing_is_filed_for_a_stale_version_an_invalid_access_or_a_closed_campaign() {
    let (fx, owner, c, p, _) = setup().await;
    let a = agent_with(&fx, AgentKind::Thread, PolicyMode::Review);
    // Stale: the partner moved on after the agent read it.
    fx.partners
        .move_partner(
            &fx.cx(owner.clone()),
            &c.key,
            p.id,
            cmd(json!({"stage": "contacted"})),
            None,
        )
        .await
        .unwrap();
    let e = propose(&fx, &a, "k1", &c, &p).await.unwrap_err();
    assert!(matches!(e, CampaignsError::VersionConflict { .. }), "{e:?}");
    let fresh = reload(&fx, &owner, &c, p.id).await;
    // Invalid access: expiry before the grant; a length out of range.
    for bad in [
        json!({"kind": "trial", "granted_at": "2026-11-02", "expires_at": "2026-10-01"}),
        json!({"kind": "trial", "length_days": 4000, "granted_at": "2026-11-02"}),
        json!({"kind": "trial", "length_days": 0, "granted_at": "2026-11-02"}),
    ] {
        let e = Box::pin(testkit::propose_access(
            &fx.deps,
            &a,
            "k2",
            &c.key,
            fresh.id,
            fresh.version,
            &cmd(bad),
            None,
        ))
        .await
        .unwrap_err();
        assert!(matches!(e, CampaignsError::Invalid(_)), "{e:?}");
    }
    assert!(fx.gate.filed().is_empty());
    // A partner of another campaign is not found.
    let other = fx.draft(&owner, "Other").await;
    let e = Box::pin(testkit::propose_access(
        &fx.deps,
        &a,
        "k3",
        &other.key,
        fresh.id,
        fresh.version,
        &grant(),
        None,
    ))
    .await
    .unwrap_err();
    assert_eq!(e, CampaignsError::NotFound);
    // Closed.
    fx.force_status(&c.key, "closed").await;
    assert_eq!(
        propose(&fx, &a, "k4", &c, &fresh).await.unwrap_err(),
        CampaignsError::Closed
    );
    assert!(fx.gate.filed().is_empty());
}

#[tokio::test]
async fn an_unreadable_campaign_is_not_found_and_a_reader_cannot_file() {
    let (fx, owner, _, _, _) = setup().await;
    let secret = fx
        .service
        .create(
            &fx.cx(owner.clone()),
            create(json!({"name": "Secret outreach", "visibility": "restricted"})),
        )
        .await
        .unwrap();
    let s = add(&fx, &owner, &secret, "P-1").await;
    let outsider = fx.cx(member(2));
    // Not found, and the same answer for a partner id that does not exist: no partner data.
    for id in [s.id, Uuid::now_v7()] {
        let e = Box::pin(testkit::propose_access(
            &fx.deps,
            &outsider,
            "k1",
            &secret.key,
            id,
            s.version,
            &grant(),
            None,
        ))
        .await
        .unwrap_err();
        assert_eq!(e, CampaignsError::NotFound);
    }
    // A reader of an open campaign who is not on the team may not file.
    let open = fx.draft(&owner, "Open").await;
    let o = add(&fx, &owner, &open, "P-2").await;
    let e = Box::pin(testkit::propose_access(
        &fx.deps,
        &outsider,
        "k2",
        &open.key,
        o.id,
        o.version,
        &grant(),
        None,
    ))
    .await
    .unwrap_err();
    assert_eq!(e, CampaignsError::Forbidden);
    assert!(fx.gate.filed().is_empty());
}

#[tokio::test]
async fn a_replay_returns_the_first_answer_and_files_once() {
    let (fx, owner, c, p, _) = setup().await;
    let a = agent_with(&fx, AgentKind::Thread, PolicyMode::Review);
    let first = propose(&fx, &a, "k1", &c, &p).await.unwrap();
    let again = propose(&fx, &a, "k1", &c, &p).await.unwrap();
    assert_eq!(first, again);
    assert_eq!(fx.gate.filed().len(), 1);
    // The same key with other arguments is refused.
    let other = Box::pin(testkit::propose_access(
        &fx.deps,
        &a,
        "k1",
        &c.key,
        p.id,
        p.version,
        &cmd(json!({"kind": "other", "granted_at": "2026-11-02"})),
        None,
    ))
    .await
    .unwrap_err();
    assert_eq!(other, CampaignsError::IdempotencyKeyReused);
    // Stored results hold keys and ids only.
    let stored: Value = sqlx::query_scalar(
        "SELECT result FROM campaigns.agent_request WHERE idempotency_key = 'k1'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    let text = stored.to_string();
    assert!(!text.contains("Fictional") && !text.contains('@'), "{text}");
    // The audit row names the proposal.
    let row = sqlx::query("SELECT action, outcome, proposal_key FROM campaigns.agent_action WHERE action = 'propose_access'")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        (row.get::<String, _>(1), row.get::<Option<String>, _>(2)),
        ("proposed".to_owned(), Some("PC-1".to_owned()))
    );
    let _ = owner;
}

#[tokio::test]
async fn two_sources_racing_for_one_partner_file_one_proposal() {
    let (fx, owner, c, p, _) = setup().await;
    let a = agent_with(&fx, AgentKind::Thread, PolicyMode::Review);
    let b = agent_with(&fx, AgentKind::LoopRun, PolicyMode::Review);
    let (ra, rb) = tokio::join!(
        propose(&fx, &a, "ka", &c, &p),
        propose(&fx, &b, "kb", &c, &p)
    );
    let outcomes = [ra, rb];
    assert_eq!(
        outcomes.iter().filter(|r| r.is_ok()).count(),
        1,
        "{outcomes:?}"
    );
    assert!(
        outcomes
            .iter()
            .any(|r| matches!(r, Err(CampaignsError::AccessProposalPending)))
    );
    assert_eq!(fx.gate.filed().len(), 1);
    assert_eq!(
        reload(&fx, &owner, &c, p.id)
            .await
            .access_proposal
            .unwrap()
            .proposal_key,
        "PC-1"
    );
}

#[tokio::test]
async fn a_failure_between_the_gate_and_the_marker_is_recovered_by_the_retry() {
    let (fx, owner, c, p, _) = setup().await;
    let a = agent_with(&fx, AgentKind::Thread, PolicyMode::Review);
    let e = Box::pin(testkit::propose_access(
        &fx.deps,
        &a,
        "k1",
        &c.key,
        p.id,
        p.version,
        &grant(),
        Some(FailAt::AfterGate),
    ))
    .await
    .unwrap_err();
    assert_eq!(e, CampaignsError::Unavailable);
    assert!(
        reload(&fx, &owner, &c, p.id)
            .await
            .access_proposal
            .is_none()
    );
    assert_eq!(fx.gate.filed().len(), 1, "the gate had filed it");
    // The retry finds the same proposal through the stable key and marks it.
    let r = propose(&fx, &a, "k1", &c, &p).await.unwrap();
    assert_eq!(r["proposal"], "PC-1");
    assert_eq!(fx.gate.filed().len(), 1);
    assert_eq!(
        reload(&fx, &owner, &c, p.id)
            .await
            .access_proposal
            .unwrap()
            .proposal_key,
        "PC-1"
    );
}

#[tokio::test]
async fn a_failure_between_the_marker_and_the_request_row_is_not_a_conflict_with_itself() {
    let (fx, owner, c, p, _) = setup().await;
    let a = agent_with(&fx, AgentKind::Thread, PolicyMode::Review);
    let b = agent_with(&fx, AgentKind::LoopRun, PolicyMode::Review);
    let e = Box::pin(testkit::propose_access(
        &fx.deps,
        &a,
        "k1",
        &c.key,
        p.id,
        p.version,
        &grant(),
        Some(FailAt::AfterMarker),
    ))
    .await
    .unwrap_err();
    assert_eq!(e, CampaignsError::Unavailable);
    assert_eq!(
        reload(&fx, &owner, &c, p.id)
            .await
            .access_proposal
            .unwrap()
            .proposal_key,
        "PC-1"
    );
    // Another source is refused while the proposal is open.
    assert_eq!(
        propose(&fx, &b, "k2", &c, &p).await.unwrap_err(),
        CampaignsError::AccessProposalPending
    );
    // The retry of the same request succeeds with the same proposal.
    let r = propose(&fx, &a, "k1", &c, &p).await.unwrap();
    assert_eq!(r["proposal"], "PC-1");
    assert_eq!(fx.gate.filed().len(), 1);
}

#[tokio::test]
async fn two_partners_from_one_source_stay_pending_and_are_both_approvable() {
    let (fx, owner, c, p, q) = setup().await;
    let a = agent_with(&fx, AgentKind::Thread, PolicyMode::Review);
    propose(&fx, &a, "k1", &c, &p).await.unwrap();
    propose(&fx, &a, "k2", &c, &q).await.unwrap();
    let list = fx
        .partners
        .list_partners(&fx.cx(owner.clone()), &c.key, PartnerQuery::default())
        .await
        .unwrap();
    assert!(list.items.iter().all(|x| x.access_proposal.is_some()));
    let h = handler(&fx);
    let reviewer = fx.cx(member(1));
    let (vp, vq) = (view(&c, &p, "PC-1"), view(&c, &q, "PC-2"));
    let (ok_p, ok_q) = (
        h.validate(&reviewer, &vp, None).await.unwrap(),
        h.validate(&reviewer, &vq, None).await.unwrap(),
    );
    assert_eq!(ok_p.fields, [format!("partners.{}.access", p.id)]);
    assert_eq!(ok_q.fields, [format!("partners.{}.access", q.id)]);
    assert_ne!(
        ok_p.fields, ok_q.fields,
        "different partners never supersede each other"
    );
    apply(&h, &reviewer, &vp, 1).await.unwrap();
    apply(&h, &reviewer, &vq, 1).await.unwrap();
    for id in [p.id, q.id] {
        let now = reload(&fx, &owner, &c, id).await;
        assert!(now.access.is_some() && now.access_proposal.is_none());
    }
}

// ---- the handler ------------------------------------------------------------------------------

fn view(c: &Campaign, p: &Partner, key: &str) -> ProposalView {
    ProposalView {
        id: ProposalId::new(),
        key: key.parse().unwrap(),
        kind: KIND.into(),
        class: ProposalClass::EntityPatch,
        state: ProposalState::Pending,
        target: Some(Target {
            reference: c.key.parse().unwrap(),
            id: c.id.as_uuid(),
        }),
        base_version: Some(p.version),
        payload: json!({
            "campaign": c.key, "partner_id": p.id, "expected_version": p.version,
            "access": grant(),
        }),
        edits: None,
        validated: None,
        applied: None,
        created_by: user(1),
        proposer: agent(1, AgentKind::Thread, false).0,
    }
}

async fn apply(
    h: &Arc<dyn ApplyHandler>,
    cx: &Ctx,
    v: &ProposalView,
    n: u64,
) -> Result<wrapt_shell_api::Applied, ApplyError> {
    h.apply(
        cx,
        &ApplyCall {
            view: v,
            edits: None,
            attempt: Attempt(n),
        },
    )
    .await
}

fn code(error: ApplyError) -> ErrorCode {
    match error {
        ApplyError::Refused { code, .. } => code,
        other => panic!("not refused: {other:?}"),
    }
}

#[tokio::test]
async fn validate_floors_at_review_refuses_edits_and_checks_the_reviewer_and_the_partner() {
    let (fx, owner, c, p, _) = setup().await;
    let h = handler(&fx);
    let reviewer = fx.cx(member(1));
    let v = view(&c, &p, "PC-1");
    let ok = h.validate(&reviewer, &v, None).await.unwrap();
    assert_eq!(ok.policy_floor, Some(PolicyFloor::Review));
    assert_eq!(ok.version, Some(p.version));
    assert_eq!(ok.fields, [format!("partners.{}.access", p.id)]);
    assert!(!ok.fields[0].contains(&c.key));
    // Edits are refused.
    let e = h
        .validate(&reviewer, &v, Some(&json!({"access": {}})))
        .await
        .unwrap_err();
    assert_eq!(code(e), ErrorCode::Forbidden);
    // A reader who is not on the team cannot approve.
    let e = h.validate(&fx.cx(member(2)), &v, None).await.unwrap_err();
    assert_eq!(code(e), ErrorCode::Forbidden);
    // A stale partner.
    fx.partners
        .move_partner(
            &fx.cx(owner.clone()),
            &c.key,
            p.id,
            cmd(json!({"stage": "contacted"})),
            None,
        )
        .await
        .unwrap();
    assert!(matches!(
        h.validate(&reviewer, &v, None).await.unwrap_err(),
        ApplyError::Stale { .. }
    ));
    // A partner that is gone.
    let mut gone = view(&c, &p, "PC-2");
    gone.payload["partner_id"] = json!(Uuid::now_v7());
    assert_eq!(
        code(h.validate(&reviewer, &gone, None).await.unwrap_err()),
        ErrorCode::NotFound
    );
    // A closed campaign.
    fx.force_status(&c.key, "closed").await;
    assert_eq!(
        code(h.validate(&reviewer, &v, None).await.unwrap_err()),
        ErrorCode::Conflict
    );
}

#[tokio::test]
async fn apply_records_the_access_clears_the_marker_and_replays_one_result() {
    let (fx, owner, c, p, _) = setup().await;
    let a = agent_with(&fx, AgentKind::Thread, PolicyMode::Review);
    propose(&fx, &a, "k1", &c, &p).await.unwrap();
    let h = handler(&fx);
    let reviewer = fx.cx(member(1));
    let v = view(&c, &p, "PC-1");
    let done = apply(&h, &reviewer, &v, 1).await.unwrap();
    assert!(done.created_ref.is_none());
    let now = fx
        .partners
        .partner(&fx.cx(owner.clone()), &c.key, p.id)
        .await
        .unwrap();
    assert_eq!(now.partner.stage.as_str(), "access_granted");
    assert!(
        now.partner.access_proposal.is_none(),
        "the marker is cleared in the same save"
    );
    let access = now.partner.access.unwrap();
    assert_eq!(access.expires_at.unwrap().to_string(), "2026-12-02");
    assert_eq!(now.partner.version.get(), p.version.get() + 1);
    assert_eq!(now.events[0].kind.as_str(), "access");
    assert_eq!(now.events[0].actor.id, user(1));
    let audit = sqlx::query("SELECT outcome, proposal_key FROM campaigns.agent_action WHERE action = 'partner_record_access'")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(audit.get::<Option<String>, _>(1).as_deref(), Some("PC-1"));
    // A replay returns the stored result and writes nothing more.
    let again = apply(&h, &reviewer, &v, 2).await.unwrap();
    assert_eq!(again, done);
    assert_eq!(
        count(
            &fx,
            "SELECT count(*) FROM campaigns.partner_event WHERE kind = 'access'"
        )
        .await,
        1
    );
    // Settle reports the applied result.
    assert_eq!(
        h.settle(v.id, Operation::Apply, Attempt(3)).await.unwrap(),
        Settled::Applied(done.clone())
    );
    // The access is reverted by no one here.
    let e = h
        .revert(
            &reviewer,
            &RevertCall {
                view: &v,
                applied: &done,
                attempt: Attempt(4),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(e, ApplyError::Unsupported);
}

#[tokio::test]
async fn apply_refuses_stale_unauthorized_closed_and_deleted_and_writes_nothing() {
    let (fx, owner, c, p, q) = setup().await;
    let h = handler(&fx);
    let reviewer = fx.cx(member(1));
    // Stale.
    let stale = view(&c, &p, "PC-1");
    fx.partners
        .move_partner(
            &fx.cx(owner.clone()),
            &c.key,
            p.id,
            cmd(json!({"stage": "contacted"})),
            None,
        )
        .await
        .unwrap();
    assert!(matches!(
        apply(&h, &reviewer, &stale, 1).await.unwrap_err(),
        ApplyError::Stale { .. }
    ));
    // A reviewer without the edit role.
    let v = view(&c, &q, "PC-2");
    assert_eq!(
        code(apply(&h, &fx.cx(member(2)), &v, 1).await.unwrap_err()),
        ErrorCode::Forbidden
    );
    // A partner that is gone.
    let mut gone = view(&c, &q, "PC-3");
    gone.payload["partner_id"] = json!(Uuid::now_v7());
    assert_eq!(
        code(apply(&h, &reviewer, &gone, 1).await.unwrap_err()),
        ErrorCode::NotFound
    );
    // A closed campaign.
    fx.force_status(&c.key, "closed").await;
    assert_eq!(
        code(apply(&h, &reviewer, &v, 1).await.unwrap_err()),
        ErrorCode::Conflict
    );
    assert_eq!(
        count(
            &fx,
            "SELECT count(*) FROM campaigns.partner WHERE access IS NOT NULL"
        )
        .await,
        0
    );
    assert_eq!(
        count(&fx, "SELECT count(*) FROM campaigns.apply_ledger").await,
        0
    );
}

#[tokio::test]
async fn a_stale_approval_then_a_rebased_approval_validates_and_applies() {
    let (fx, owner, c, p, _) = setup().await;
    let h = handler(&fx);
    let reviewer = fx.cx(member(1));
    let v = view(&c, &p, "PC-1");
    // The partner moves on: the approval at the old base is stale.
    let moved = fx
        .partners
        .move_partner(
            &fx.cx(owner.clone()),
            &c.key,
            p.id,
            cmd(json!({"stage": "contacted"})),
            None,
        )
        .await
        .unwrap();
    assert!(matches!(
        h.validate(&reviewer, &v, None).await.unwrap_err(),
        ApplyError::Stale { .. }
    ));
    assert!(matches!(
        apply(&h, &reviewer, &v, 1).await.unwrap_err(),
        ApplyError::Stale { .. }
    ));
    // The shell rebases the proposal to the current version (approve with target_version).
    let mut rebased = v.clone();
    rebased.base_version = Some(moved.version);
    h.validate(&reviewer, &rebased, None).await.unwrap();
    apply(&h, &reviewer, &rebased, 2).await.unwrap();
    let now = reload(&fx, &owner, &c, p.id).await;
    assert!(now.access.is_some());
}

#[tokio::test]
async fn a_fenced_attempt_makes_no_effect_and_records_no_result() {
    let (fx, _, c, p, _) = setup().await;
    let h = handler(&fx);
    let reviewer = fx.cx(member(1));
    let v = view(&c, &p, "PC-1");
    // Settling a generation fences it.
    assert_eq!(
        h.settle(v.id, Operation::Apply, Attempt(5)).await.unwrap(),
        Settled::NotApplied
    );
    assert!(matches!(
        apply(&h, &reviewer, &v, 5).await.unwrap_err(),
        ApplyError::Fenced
    ));
    assert_eq!(
        count(
            &fx,
            "SELECT count(*) FROM campaigns.partner WHERE access IS NOT NULL"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            &fx,
            "SELECT count(*) FROM campaigns.apply_ledger WHERE result IS NOT NULL"
        )
        .await,
        0
    );
    // A later generation applies.
    apply(&h, &reviewer, &v, 6).await.unwrap();
}

#[tokio::test]
async fn the_diff_shows_the_grant_with_redaction_and_names_the_person_only_with_pii() {
    let (fx, owner, c, p, _) = setup().await;
    let h = handler(&fx);
    let v = view(&c, &p, "PC-1");
    let DiffDoc::EntityPatch { rows } = h.render_diff(&fx.cx(member(1)), &v).await.unwrap() else {
        panic!("not an entity patch");
    };
    let field = |name: &str| {
        rows.iter()
            .find(|r| r.field == name)
            .map(|r| r.after.clone())
    };
    assert_eq!(field("kind"), Some(json!("trial")));
    assert_eq!(field("length_days"), Some(json!(30)));
    assert_eq!(field("workspace"), Some(json!("Fictional Blog team")));
    assert_eq!(field("granted_at"), Some(json!("2026-11-02")));
    assert_eq!(field("partner"), Some(json!("Fictional Blog")));
    let note = field("note").unwrap();
    assert!(
        !note.to_string().contains("maya.fictional@blog.example"),
        "{note}"
    );
    assert!(note.to_string().contains("[email]"));
    assert!(field("person").is_none());
    assert!(
        !serde_json::to_string(&rows)
            .unwrap()
            .contains("Maya Fictional")
    );
    let pii = member(1).with_data_classes(DataClassSet::from_iter([DataClass::CrmPii]));
    let DiffDoc::EntityPatch { rows } = h.render_diff(&fx.cx(pii), &v).await.unwrap() else {
        panic!();
    };
    assert_eq!(
        rows.iter()
            .find(|r| r.field == "person")
            .map(|r| r.after.clone()),
        Some(json!("Maya Fictional"))
    );
    // A reviewer who cannot read a restricted campaign gets not found, with nothing of the partner.
    let secret = fx
        .service
        .create(
            &fx.cx(owner.clone()),
            create(json!({"name": "Secret outreach", "visibility": "restricted"})),
        )
        .await
        .unwrap();
    let s = add(&fx, &owner, &secret, "P-1").await;
    let e = h
        .render_diff(&fx.cx(member(2)), &view(&secret, &s, "PC-9"))
        .await
        .unwrap_err();
    assert_eq!(code(e), ErrorCode::NotFound);
}

#[tokio::test]
async fn replacing_an_access_shows_the_previous_values_and_the_removals_and_keeps_the_inverse() {
    let (fx, owner, c, p, _) = setup().await;
    let h = handler(&fx);
    let reviewer = fx.cx(member(1));
    // The partner already has a full access: expiry, workspace and a note.
    let first = fx
        .partners
        .record_access(
            &fx.cx(owner.clone()),
            &c.key,
            p.id,
            serde_json::from_value(json!({
                "kind": "trial", "length_days": 14, "workspace": "Old team",
                "note": "Old note", "granted_at": "2026-10-01"
            }))
            .unwrap(),
            Some(p.version),
        )
        .await
        .unwrap();
    // The grant replaces it with a lighter one: no length, workspace or note.
    let mut v = view(&c, &first, "PC-1");
    v.payload["access"] = json!({"kind": "free_plan", "granted_at": "2026-11-02"});
    let DiffDoc::EntityPatch { rows } = h.render_diff(&reviewer, &v).await.unwrap() else {
        panic!("not an entity patch");
    };
    let row = |name: &str| rows.iter().find(|r| r.field == name).unwrap();
    assert_eq!(row("kind").before, json!("trial"));
    assert_eq!(row("kind").after, json!("free_plan"));
    assert_eq!(row("length_days").before, json!(14));
    assert_eq!(row("length_days").after, Value::Null, "a removal is shown");
    assert_eq!(row("workspace").before, json!("Old team"));
    assert_eq!(row("workspace").after, Value::Null);
    assert_eq!(row("note").before, json!("Old note"));
    assert_eq!(row("note").after, Value::Null);
    assert_eq!(row("granted_at").before, json!("2026-10-01"));
    assert_eq!(row("expires_at").before, json!("2026-10-15"));
    assert_eq!(row("expires_at").after, Value::Null);
    // Validation carries the previous access and the applied inverse keeps it.
    let ok = h.validate(&reviewer, &v, None).await.unwrap();
    assert_eq!(
        ok.current[&format!("partners.{}.access", p.id)]["workspace"],
        json!("Old team")
    );
    let done = apply(&h, &reviewer, &v, 1).await.unwrap();
    assert_eq!(done.inverse["previous_access"]["kind"], json!("trial"));
    assert_eq!(done.inverse["previous_access"]["note"], json!("Old note"));
}

#[tokio::test]
async fn the_marker_stays_when_the_proposal_state_cannot_be_read() {
    let (fx, owner, c, p, _) = setup().await;
    let a = agent_with(&fx, AgentKind::Thread, PolicyMode::Review);
    propose(&fx, &a, "k1", &c, &p).await.unwrap();
    // The fake gate knows no state for PC-1: the read fails, and the marker stays visible.
    assert!(
        reload(&fx, &owner, &c, p.id)
            .await
            .access_proposal
            .is_some()
    );
    for state in [
        ProposalState::Applied,
        ProposalState::AutoApplied,
        ProposalState::Withdrawn,
        ProposalState::Expired,
        ProposalState::Rejected,
    ] {
        fx.gate.set_state("PC-1", state);
        assert!(
            reload(&fx, &owner, &c, p.id)
                .await
                .access_proposal
                .is_none(),
            "{state:?}"
        );
    }
    fx.gate.set_state("PC-1", ProposalState::Pending);
    assert!(
        reload(&fx, &owner, &c, p.id)
            .await
            .access_proposal
            .is_some()
    );
}
