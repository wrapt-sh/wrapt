//! The CRM's proposal handlers (CC4 G2, D16, module author guide section 5): `crm.field`,
//! `crm.deal_close` and `crm.create`, driven directly with hand-built proposal views. The six
//! obligations, the human-source floor, the loop floor and the `crm.create` revert.

use std::sync::Arc;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::actor::AgentKind;
use wrapt_core::{Actor, Ctx, ErrorCode, Version};
use wrapt_shell_api::{
    Applied, ApplyCall, ApplyError, ApplyHandler, Attempt, DiffDoc, Operation, PolicyFloor,
    ProposalClass, ProposalId, ProposalState, ProposalView, RevertCall, Settled, Target, Validated,
};

use crate::support::{Fx, agent, cmd, member, pii_member, user};

fn handler(fx: &Fx, kind: &str) -> Arc<dyn ApplyHandler> {
    wrapt_crm::apply_handlers(&fx.late)
        .into_iter()
        .find(|h| h.kind() == kind)
        .unwrap()
}

fn thread_actor() -> Actor {
    agent(1, AgentKind::Thread, false).0
}

fn loop_actor() -> Actor {
    agent(1, AgentKind::LoopRun, true).0
}

struct Entity {
    key: String,
    id: Uuid,
    version: Version,
}

async fn company(fx: &Fx, body: Value) -> Entity {
    let c = fx
        .service
        .create_company(&fx.cx(member(1)), cmd(body))
        .await
        .unwrap();
    Entity {
        key: c.key,
        id: c.id.as_uuid(),
        version: c.version,
    }
}

async fn deal_of(fx: &Fx, key: &str) -> Entity {
    let d = fx.service.deal(&fx.cx(member(1)), key).await.unwrap();
    Entity {
        key: d.key,
        id: d.id.as_uuid(),
        version: d.version,
    }
}

fn view(kind: &str, target: Option<&Entity>, payload: Value, proposer: Actor) -> ProposalView {
    ProposalView {
        id: ProposalId::new(),
        key: "PC-1".parse().unwrap(),
        kind: kind.into(),
        class: if kind == "crm.create" {
            ProposalClass::EntityCreate
        } else {
            ProposalClass::EntityPatch
        },
        state: ProposalState::Pending,
        target: target.map(|t| Target {
            reference: t.key.parse().unwrap(),
            id: t.id,
        }),
        base_version: target.map(|t| t.version),
        payload,
        edits: None,
        validated: None,
        applied: None,
        created_by: proposer.user_id(),
        proposer,
    }
}

async fn apply(
    fx: &Fx,
    h: &Arc<dyn ApplyHandler>,
    cx: &Ctx,
    v: &ProposalView,
    n: u64,
) -> Result<Applied, ApplyError> {
    let _ = fx;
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

async fn validate(
    h: &Arc<dyn ApplyHandler>,
    cx: &Ctx,
    v: &ProposalView,
) -> Result<Validated, ApplyError> {
    h.validate(cx, v, None).await
}

fn refused(error: ApplyError) -> ErrorCode {
    match error {
        ApplyError::Refused { code, .. } => code,
        other => panic!("not refused: {other:?}"),
    }
}

#[tokio::test]
async fn the_three_kinds_are_registered_with_their_classes() {
    let fx = Fx::new().await;
    let handlers = wrapt_crm::apply_handlers(&fx.late);
    let mut kinds: Vec<_> = handlers.iter().map(|h| (h.kind(), h.class())).collect();
    kinds.sort_by_key(|k| k.0);
    assert_eq!(
        kinds,
        [
            ("crm.create", ProposalClass::EntityCreate),
            ("crm.deal_close", ProposalClass::EntityPatch),
            ("crm.field", ProposalClass::EntityPatch),
            ("crm.merge", ProposalClass::EntityPatch),
        ]
    );
}

#[tokio::test]
async fn field_validate_reports_the_fields_current_values_version_and_classes() {
    let fx = Fx::new().await;
    let c = company(
        &fx,
        json!({"name": "Kestrel Robotics", "website": "kestrel-robotics.example"}),
    )
    .await;
    let h = handler(&fx, "crm.field");
    let cx = fx.cx(member(1));
    let v = view(
        "crm.field",
        Some(&c),
        json!({"changes": {"name": "Kestrel Robotics Inc", "custom": {"seats": 60}}, "confidence": 0.8}),
        loop_actor(),
    );
    let ok = validate(&h, &cx, &v).await.unwrap();
    assert_eq!(ok.version, Some(c.version));
    let mut fields = ok.fields.clone();
    fields.sort();
    assert_eq!(fields, ["custom.seats", "name"]);
    assert_eq!(ok.current["name"], json!("Kestrel Robotics"));
    assert!(ok.field_classes.is_empty());
}

#[tokio::test]
async fn field_apply_writes_through_the_service_with_the_proposers_provenance() {
    let fx = Fx::new().await;
    let c = company(&fx, json!({"name": "Kestrel Robotics"})).await;
    let h = handler(&fx, "crm.field");
    let reviewer = fx.cx(member(2));
    let v = view(
        "crm.field",
        Some(&c),
        json!({"changes": {"source": "annual report"}, "evidence": [{"url": "https://source.example/report", "quote": "60 seats"}], "confidence": 0.9}),
        loop_actor(),
    );
    let applied = apply(&fx, &h, &reviewer, &v, 1).await.unwrap();
    assert_eq!(
        applied.version,
        Some(Version::try_from(c.version.get() + 1).unwrap())
    );
    let now = fx.service.company(&reviewer, &c.key).await.unwrap();
    assert_eq!(now.source.as_deref(), Some("annual report"));
    assert_eq!(applied.inverse["fields"]["source"], Value::Null);
    let row = sqlx::query("SELECT source_kind, source_ref, confidence, proposal_ref FROM crm.field_source WHERE entity_id = $1 AND field_key = 'source'")
        .bind(c.id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    let (kind, source_ref, confidence, proposal): (
        String,
        Option<String>,
        Option<f32>,
        Option<String>,
    ) = (
        sqlx::Row::get(&row, "source_kind"),
        sqlx::Row::get(&row, "source_ref"),
        sqlx::Row::get(&row, "confidence"),
        sqlx::Row::get(&row, "proposal_ref"),
    );
    assert_eq!(kind, "loop");
    assert_eq!(source_ref.as_deref(), Some("L-3/run-42"));
    assert_eq!(confidence, Some(0.9));
    assert_eq!(proposal.as_deref(), Some("PC-1"));
    // The timeline names the enrichment.
    let items: i64 = sqlx::query_scalar("SELECT count(*) FROM crm.timeline_item WHERE kind = 'enrichment.applied' AND company_id = $1")
        .bind(c.id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(items, 1);
}

#[tokio::test]
async fn obligation_1_the_ledger_replays_a_result_and_fences_old_attempts() {
    let fx = Fx::new().await;
    let c = company(&fx, json!({"name": "Kestrel Robotics"})).await;
    let h = handler(&fx, "crm.field");
    let cx = fx.cx(member(1));
    let v = view(
        "crm.field",
        Some(&c),
        json!({"changes": {"source": "a"}}),
        thread_actor(),
    );
    let first = apply(&fx, &h, &cx, &v, 2).await.unwrap();
    // The same operation again, even at a lower generation, returns the recorded result and
    // changes nothing.
    let again = apply(&fx, &h, &cx, &v, 1).await.unwrap();
    assert_eq!(first, again);
    let version: i64 = fx.scalar("SELECT version FROM crm.company").await;
    assert_eq!(version, first.version.unwrap().get());
    let rows: i64 = fx.scalar("SELECT count(*) FROM crm.apply_ledger WHERE operation = 'apply' AND result IS NOT NULL").await;
    assert_eq!(rows, 1);
    // Settle reads the recorded result.
    let settled = h.settle(v.id, Operation::Apply, Attempt(2)).await.unwrap();
    assert_eq!(settled, Settled::Applied(first));
}

#[tokio::test]
async fn obligation_5_settle_fences_without_authorizing_and_blocks_older_attempts() {
    let fx = Fx::new().await;
    let c = company(&fx, json!({"name": "Kestrel Robotics"})).await;
    let h = handler(&fx, "crm.field");
    let v = view(
        "crm.field",
        Some(&c),
        json!({"changes": {"source": "a"}}),
        thread_actor(),
    );
    // Nothing applied yet: settling fences every attempt through 3.
    assert_eq!(
        h.settle(v.id, Operation::Apply, Attempt(3)).await.unwrap(),
        Settled::NotApplied
    );
    let cx = fx.cx(member(1));
    assert_eq!(
        apply(&fx, &h, &cx, &v, 3).await.unwrap_err(),
        ApplyError::Fenced
    );
    assert_eq!(
        apply(&fx, &h, &cx, &v, 2).await.unwrap_err(),
        ApplyError::Fenced
    );
    let source: Option<String> = fx.scalar("SELECT source FROM crm.company").await;
    assert_eq!(source, None, "a fenced attempt changed nothing");
    // A later generation still works.
    apply(&fx, &h, &cx, &v, 4).await.unwrap();
    // A revert operation settles separately.
    assert_eq!(
        h.settle(v.id, Operation::Revert, Attempt(1)).await.unwrap(),
        Settled::NotApplied
    );
}

#[tokio::test]
async fn obligation_2_and_4_a_moved_target_is_stale_before_commit_and_nothing_changes() {
    let fx = Fx::new().await;
    let c = company(&fx, json!({"name": "Kestrel Robotics"})).await;
    let h = handler(&fx, "crm.field");
    let cx = fx.cx(member(1));
    let v = view(
        "crm.field",
        Some(&c),
        json!({"changes": {"source": "a"}}),
        thread_actor(),
    );
    // Someone edits the company after the proposal was made.
    fx.service
        .update_company(&cx, &c.key, cmd(json!({"relationship": "partner"})), None)
        .await
        .unwrap();
    let stale = validate(&h, &cx, &v).await.unwrap_err();
    assert!(matches!(stale, ApplyError::Stale { .. }), "{stale:?}");
    assert!(stale.is_certain());
    let stale = apply(&fx, &h, &cx, &v, 1).await.unwrap_err();
    assert!(matches!(stale, ApplyError::Stale { .. }), "{stale:?}");
    let source: Option<String> = fx.scalar("SELECT source FROM crm.company").await;
    assert_eq!(source, None);
    // The failed attempt left no recorded result.
    let recorded: i64 = fx
        .scalar("SELECT count(*) FROM crm.apply_ledger WHERE result IS NOT NULL")
        .await;
    assert_eq!(recorded, 0);
}

#[tokio::test]
async fn revert_restores_the_inverse_only_at_the_applied_version() {
    let fx = Fx::new().await;
    let c = company(&fx, json!({"name": "Kestrel Robotics", "source": "manual"})).await;
    let h = handler(&fx, "crm.field");
    let cx = fx.cx(member(1));
    let mut v = view(
        "crm.field",
        Some(&c),
        json!({"changes": {"name": "Kestrel Robotics Inc", "source": null}}),
        thread_actor(),
    );
    let applied = apply(&fx, &h, &cx, &v, 1).await.unwrap();
    v.applied = Some(applied.clone());
    v.state = ProposalState::Applied;
    let reverted = h
        .revert(
            &cx,
            &RevertCall {
                view: &v,
                applied: &applied,
                attempt: Attempt(1),
            },
        )
        .await
        .unwrap();
    let now = fx.service.company(&cx, &c.key).await.unwrap();
    assert_eq!(
        (now.name.as_str(), now.source.as_deref()),
        ("Kestrel Robotics", Some("manual"))
    );
    assert_eq!(reverted.version, Some(now.version));
    // The second revert returns the recorded result.
    let again = h
        .revert(
            &cx,
            &RevertCall {
                view: &v,
                applied: &applied,
                attempt: Attempt(1),
            },
        )
        .await
        .unwrap();
    assert_eq!(reverted, again);
    // A moved target is a conflict.
    let mut w = view(
        "crm.field",
        Some(&Entity {
            version: now.version,
            ..c
        }),
        json!({"changes": {"source": "later"}}),
        thread_actor(),
    );
    let applied = apply(&fx, &h, &cx, &w, 1).await.unwrap();
    w.applied = Some(applied.clone());
    fx.service
        .update_company(&cx, &now.key, cmd(json!({"relationship": "partner"})), None)
        .await
        .unwrap();
    let error = h
        .revert(
            &cx,
            &RevertCall {
                view: &w,
                applied: &applied,
                attempt: Attempt(1),
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(error, ApplyError::Conflict { .. }), "{error:?}");
    let source: Option<String> = fx.scalar("SELECT source FROM crm.company").await;
    assert_eq!(source.as_deref(), Some("later"));
}

#[tokio::test]
async fn obligation_3_fields_are_authorized_with_cx_including_pii() {
    let fx = Fx::new().await;
    let person = fx
        .service
        .create_person(
            &fx.cx(pii_member(1)),
            cmd(json!({"full_name": "Jonas Example", "emails": [{"email": "jonas@kestrel-robotics.example", "primary": true}], "phone": "+1 555 0142"})),
        )
        .await
        .unwrap();
    let p = Entity {
        key: person.key.clone(),
        id: person.id.as_uuid(),
        version: person.version,
    };
    let h = handler(&fx, "crm.field");
    let v = view(
        "crm.field",
        Some(&p),
        json!({"changes": {"phone": "+1 555 0199"}}),
        thread_actor(),
    );
    // Without the class the write is forbidden, in validate and in apply.
    let plain = fx.cx(member(2));
    assert_eq!(
        refused(validate(&h, &plain, &v).await.unwrap_err()),
        ErrorCode::Forbidden
    );
    assert_eq!(
        refused(apply(&fx, &h, &plain, &v, 1).await.unwrap_err()),
        ErrorCode::Forbidden
    );
    let phone: Option<String> = fx.scalar("SELECT phone FROM crm.person").await;
    assert_eq!(phone.as_deref(), Some("+1 555 0142"));
    // With it, validate lists the class and the current value.
    let holder = fx.cx(pii_member(2));
    let ok = validate(&h, &holder, &v).await.unwrap();
    assert_eq!(ok.field_classes, [wrapt_core::principal::DataClass::CrmPii]);
    assert_eq!(ok.current["phone"], json!("+1 555 0142"));
    // A non-holder reads the diff masked: no digits but the last two, never the clear value.
    let applied = apply(&fx, &h, &holder, &v, 1).await.unwrap();
    let mut done = v.clone();
    done.applied = Some(applied);
    done.state = ProposalState::Applied;
    let DiffDoc::EntityPatch { rows } = h.render_diff(&plain, &done).await.unwrap() else {
        panic!("not a patch");
    };
    let text = serde_json::to_string(&rows).unwrap();
    assert!(
        !text.contains("555") && !text.contains("0199") && !text.contains("0142"),
        "{text}"
    );
    assert!(text.contains("•••99"), "{text}");
}

#[tokio::test]
async fn render_diff_for_a_holder_shows_before_and_after_with_edits() {
    let fx = Fx::new().await;
    let c = company(&fx, json!({"name": "Kestrel Robotics"})).await;
    let h = handler(&fx, "crm.field");
    let cx = fx.cx(member(1));
    let mut v = view(
        "crm.field",
        Some(&c),
        json!({"changes": {"source": "a", "relationship": "partner"}}),
        thread_actor(),
    );
    v.edits = Some(json!({"source": "b"}));
    let DiffDoc::EntityPatch { rows } = h.render_diff(&cx, &v).await.unwrap() else {
        panic!("not a patch");
    };
    let source = rows.iter().find(|r| r.field == "source").unwrap();
    assert_eq!(
        (
            source.before.clone(),
            source.after.clone(),
            source.edited,
            source.proposed.clone()
        ),
        (Value::Null, json!("b"), Some(true), Some(json!("a")))
    );
    let rel = rows.iter().find(|r| r.field == "relationship").unwrap();
    assert_eq!(
        (rel.after.clone(), rel.edited),
        (json!("partner"), Some(false))
    );
    // Edits may only name proposed fields.
    let mut bad = v.clone();
    bad.edits = Some(json!({"name": "x"}));
    assert_eq!(
        refused(h.render_diff(&cx, &bad).await.unwrap_err()),
        ErrorCode::Forbidden
    );
}

#[tokio::test]
async fn an_unreadable_target_is_not_found_for_the_caller() {
    let fx = Fx::new().await;
    let c = company(&fx, json!({"name": "Kestrel Robotics"})).await;
    sqlx::query(
        "UPDATE crm.company SET visibility = 'restricted', acl_principals = ARRAY[$1::uuid]",
    )
    .bind(user(1).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let h = handler(&fx, "crm.field");
    let v = view(
        "crm.field",
        Some(&c),
        json!({"changes": {"source": "a"}}),
        thread_actor(),
    );
    assert_eq!(
        refused(validate(&h, &fx.cx(member(2)), &v).await.unwrap_err()),
        ErrorCode::NotFound
    );
    assert_eq!(
        refused(h.render_diff(&fx.cx(member(2)), &v).await.unwrap_err()),
        ErrorCode::NotFound
    );
}

#[tokio::test]
async fn the_human_source_floor_applies_to_agents_overwriting_user_or_import_values() {
    let fx = Fx::new().await;
    let c = company(&fx, json!({"name": "Kestrel Robotics"})).await;
    let h = handler(&fx, "crm.field");
    let cx = fx.cx(member(1));
    // `name` came from a person: a thread agent's overwrite needs review.
    let name = view(
        "crm.field",
        Some(&c),
        json!({"changes": {"name": "Kestrel"}}),
        thread_actor(),
    );
    assert_eq!(
        validate(&h, &cx, &name).await.unwrap().policy_floor,
        Some(PolicyFloor::Review)
    );
    // `source` has no source row yet: nothing human to protect.
    let source = view(
        "crm.field",
        Some(&c),
        json!({"changes": {"source": "a"}}),
        thread_actor(),
    );
    assert_eq!(validate(&h, &cx, &source).await.unwrap().policy_floor, None);
    // A person proposing is never floored by this rule.
    let person = view(
        "crm.field",
        Some(&c),
        json!({"changes": {"name": "Kestrel"}}),
        Actor::User { user_id: user(2) },
    );
    assert_eq!(validate(&h, &cx, &person).await.unwrap().policy_floor, None);
    // An import value is protected too; a loop's own earlier value is not.
    for (kind, floor) in [
        ("import", Some(PolicyFloor::Review)),
        ("loop", None),
        ("vendor", None),
    ] {
        sqlx::query("UPDATE crm.field_source SET source_kind = $1 WHERE field_key = 'name'")
            .bind(kind)
            .execute(fx.test.admin())
            .await
            .unwrap();
        assert_eq!(
            validate(&h, &cx, &name).await.unwrap().policy_floor,
            floor,
            "{kind}"
        );
    }
}

#[tokio::test]
async fn the_loop_floor_holds_in_every_handlers_validate_even_under_a_direct_grant() {
    let fx = Fx::new().await;
    let c = company(&fx, json!({"name": "Kestrel Robotics", "deal": {}})).await;
    let d = deal_of(&fx, "D-1").await;
    let cx = fx.agent_cx(AgentKind::LoopRun, true);
    // crm.field on a field with no human source: only the loop floor can hold it.
    let field = view(
        "crm.field",
        Some(&c),
        json!({"changes": {"source": "a"}}),
        loop_actor(),
    );
    assert_eq!(
        validate(&handler(&fx, "crm.field"), &cx, &field)
            .await
            .unwrap()
            .policy_floor,
        Some(PolicyFloor::Review)
    );
    let close = view(
        "crm.deal_close",
        Some(&d),
        json!({"outcome": "won"}),
        loop_actor(),
    );
    assert_eq!(
        validate(&handler(&fx, "crm.deal_close"), &cx, &close)
            .await
            .unwrap()
            .policy_floor,
        Some(PolicyFloor::Review)
    );
    let create = view(
        "crm.create",
        None,
        json!({"entity": "company", "company": {"name": "Tessellate AI"}}),
        loop_actor(),
    );
    assert_eq!(
        validate(&handler(&fx, "crm.create"), &cx, &create)
            .await
            .unwrap()
            .policy_floor,
        Some(PolicyFloor::Review)
    );
    // A thread's creation is left to its grant.
    let thread = view(
        "crm.create",
        None,
        json!({"entity": "company", "company": {"name": "Tessellate AI"}}),
        thread_actor(),
    );
    assert_eq!(
        validate(
            &handler(&fx, "crm.create"),
            &fx.agent_cx(AgentKind::Thread, true),
            &thread
        )
        .await
        .unwrap()
        .policy_floor,
        None
    );
}

#[tokio::test]
async fn deal_fields_move_between_open_stages_but_closing_goes_through_deal_close() {
    let fx = Fx::new().await;
    company(&fx, json!({"name": "Kestrel Robotics", "deal": {}})).await;
    let d = deal_of(&fx, "D-1").await;
    let h = handler(&fx, "crm.field");
    let cx = fx.cx(member(1));
    let v = view(
        "crm.field",
        Some(&d),
        json!({"changes": {"stage": "contacted"}}),
        thread_actor(),
    );
    apply(&fx, &h, &cx, &v, 1).await.unwrap();
    let stage: String = fx
        .scalar("SELECT s.key FROM crm.deal d JOIN crm.stage s ON s.id = d.stage_id")
        .await;
    assert_eq!(stage, "contacted");
    // A Won stage is refused: the service says Won and Lost go through :close.
    let d2 = deal_of(&fx, "D-1").await;
    let won = view(
        "crm.field",
        Some(&d2),
        json!({"changes": {"stage": "won"}}),
        thread_actor(),
    );
    assert_eq!(
        refused(apply(&fx, &h, &cx, &won, 1).await.unwrap_err()),
        ErrorCode::ValidationFailed
    );
    // An unknown field is a validation error.
    let junk = view(
        "crm.field",
        Some(&d2),
        json!({"changes": {"nonsense": 1}}),
        thread_actor(),
    );
    assert_eq!(
        refused(validate(&h, &cx, &junk).await.unwrap_err()),
        ErrorCode::ValidationFailed
    );
}

#[tokio::test]
async fn deal_close_always_needs_review_applies_and_reverts() {
    let fx = Fx::new().await;
    company(&fx, json!({"name": "Kestrel Robotics", "deal": {}})).await;
    let d = deal_of(&fx, "D-1").await;
    let h = handler(&fx, "crm.deal_close");
    let cx = fx.cx(member(1));
    let mut v = view(
        "crm.deal_close",
        Some(&d),
        json!({"outcome": "lost", "reason": "Building in-house"}),
        Actor::User { user_id: user(1) },
    );
    let ok = validate(&h, &cx, &v).await.unwrap();
    assert_eq!(
        ok.policy_floor,
        Some(PolicyFloor::Review),
        "Won and Lost are always reviewed"
    );
    assert_eq!(ok.current["status"], json!("open"));
    let applied = apply(&fx, &h, &cx, &v, 1).await.unwrap();
    let deal = fx.service.deal(&cx, "D-1").await.unwrap();
    assert_eq!(deal.status.as_str(), "lost");
    assert_eq!(deal.lost_reason.as_deref(), Some("Building in-house"));
    v.applied = Some(applied.clone());
    let reverted = h
        .revert(
            &cx,
            &RevertCall {
                view: &v,
                applied: &applied,
                attempt: Attempt(1),
            },
        )
        .await
        .unwrap();
    let deal = fx.service.deal(&cx, "D-1").await.unwrap();
    assert_eq!(deal.status.as_str(), "open");
    assert_eq!(deal.stage.as_str(), "inbound");
    assert_eq!(reverted.version, Some(deal.version));
    // A stale base is refused.
    let stale = apply(
        &fx,
        &h,
        &cx,
        &view(
            "crm.deal_close",
            Some(&d),
            json!({"outcome": "won"}),
            Actor::User { user_id: user(1) },
        ),
        1,
    )
    .await
    .unwrap_err();
    assert!(matches!(stale, ApplyError::Stale { .. }), "{stale:?}");
}

#[tokio::test]
async fn create_company_applies_with_its_deal_and_reverts_only_while_unchanged() {
    let fx = Fx::new().await;
    let h = handler(&fx, "crm.create");
    let cx = fx.cx(member(1));
    let mut v = view(
        "crm.create",
        None,
        json!({"entity": "company", "company": {"name": "Tessellate AI", "website": "tessellate-ai.example"}, "deal": {"stage": "inbound"}}),
        loop_actor(),
    );
    let ok = validate(&h, &cx, &v).await.unwrap();
    assert_eq!(ok.version, None);
    assert!(ok.acl.is_some());
    let applied = apply(&fx, &h, &cx, &v, 1).await.unwrap();
    assert_eq!(applied.created_ref.as_ref().unwrap().to_string(), "C-1");
    assert!(applied.created_id.is_some());
    let origin: String = fx.scalar("SELECT origin FROM crm.company").await;
    assert_eq!(origin, "loop");
    assert_eq!(fx.count("deal").await, 1);
    // A second apply at the same operation creates nothing more.
    apply(&fx, &h, &cx, &v, 2).await.unwrap();
    assert_eq!(fx.count("company").await, 1);
    // Unchanged: the revert soft-deletes it.
    v.applied = Some(applied.clone());
    h.revert(
        &cx,
        &RevertCall {
            view: &v,
            applied: &applied,
            attempt: Attempt(1),
        },
    )
    .await
    .unwrap();
    let deleted: bool = fx
        .scalar("SELECT deleted_at IS NOT NULL FROM crm.company")
        .await;
    assert!(deleted);
    // A changed one is a conflict.
    let mut w = view(
        "crm.create",
        None,
        json!({"entity": "company", "company": {"name": "Driftwood CMS"}}),
        thread_actor(),
    );
    let applied = apply(&fx, &h, &cx, &w, 1).await.unwrap();
    w.applied = Some(applied.clone());
    fx.service
        .update_company(&cx, "C-2", cmd(json!({"source": "later"})), None)
        .await
        .unwrap();
    let error = h
        .revert(
            &cx,
            &RevertCall {
                view: &w,
                applied: &applied,
                attempt: Attempt(1),
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(error, ApplyError::Conflict { .. }), "{error:?}");
}

#[tokio::test]
async fn create_refuses_a_domain_another_company_holds_before_anything_is_written() {
    let fx = Fx::new().await;
    company(
        &fx,
        json!({"name": "Kestrel Robotics", "website": "kestrel-robotics.example"}),
    )
    .await;
    let h = handler(&fx, "crm.create");
    let cx = fx.cx(member(1));
    let v = view(
        "crm.create",
        None,
        json!({"entity": "company", "company": {"name": "Kestrel Two", "website": "kestrel-robotics.example"}}),
        thread_actor(),
    );
    assert_eq!(
        refused(validate(&h, &cx, &v).await.unwrap_err()),
        ErrorCode::Conflict
    );
    assert_eq!(
        refused(apply(&fx, &h, &cx, &v, 1).await.unwrap_err()),
        ErrorCode::Conflict
    );
    assert_eq!(fx.count("company").await, 1);
}

#[tokio::test]
async fn create_contact_adds_a_new_person_and_the_revert_removes_both() {
    let fx = Fx::new().await;
    let c = company(&fx, json!({"name": "Kestrel Robotics"})).await;
    let h = handler(&fx, "crm.create");
    let cx = fx.cx(pii_member(1));
    let mut v = view(
        "crm.create",
        None,
        json!({"entity": "contact", "company": c.key, "person": {"full_name": "Jonas Example", "emails": [{"email": "jonas@kestrel-robotics.example", "primary": true}]}, "title": "VP Engineering", "primary": true}),
        thread_actor(),
    );
    let ok = validate(&h, &cx, &v).await.unwrap();
    assert_eq!(ok.field_classes, [wrapt_core::principal::DataClass::CrmPii]);
    // Emails need the class.
    assert_eq!(
        refused(validate(&h, &fx.cx(member(2)), &v).await.unwrap_err()),
        ErrorCode::Forbidden
    );
    let applied = apply(&fx, &h, &cx, &v, 1).await.unwrap();
    assert_eq!(applied.created_ref.as_ref().unwrap().to_string(), "P-1");
    assert_eq!(fx.count("affiliation").await, 1);
    v.applied = Some(applied.clone());
    h.revert(
        &cx,
        &RevertCall {
            view: &v,
            applied: &applied,
            attempt: Attempt(1),
        },
    )
    .await
    .unwrap();
    assert_eq!(fx.count("affiliation").await, 0);
    let deleted: bool = fx
        .scalar("SELECT deleted_at IS NOT NULL FROM crm.person")
        .await;
    assert!(deleted);
    // An existing person is linked, and only the link is removed on revert.
    let p = fx
        .service
        .create_person(&cx, cmd(json!({"full_name": "Maya Example"})))
        .await
        .unwrap();
    let mut w = view(
        "crm.create",
        None,
        json!({"entity": "contact", "company": c.key, "person": p.key}),
        thread_actor(),
    );
    let applied = apply(&fx, &h, &cx, &w, 1).await.unwrap();
    assert_eq!(applied.created_ref, None, "no new entity");
    w.applied = Some(applied.clone());
    h.revert(
        &cx,
        &RevertCall {
            view: &w,
            applied: &applied,
            attempt: Attempt(1),
        },
    )
    .await
    .unwrap();
    assert_eq!(fx.count("affiliation").await, 0);
    let deleted: bool = fx
        .scalar("SELECT deleted_at IS NOT NULL FROM crm.person WHERE number = 2")
        .await;
    assert!(!deleted);
}

#[tokio::test]
async fn the_module_gate_refuses_before_any_write() {
    let fx = Fx::new().await;
    let c = company(&fx, json!({"name": "Kestrel Robotics"})).await;
    fx.gate(false).await;
    let h = handler(&fx, "crm.field");
    let cx = fx.cx(member(1));
    let v = view(
        "crm.field",
        Some(&c),
        json!({"changes": {"source": "a"}}),
        thread_actor(),
    );
    assert_eq!(
        refused(validate(&h, &cx, &v).await.unwrap_err()),
        ErrorCode::ServiceUnavailable
    );
    assert_eq!(
        refused(apply(&fx, &h, &cx, &v, 1).await.unwrap_err()),
        ErrorCode::ServiceUnavailable
    );
}

async fn revert_of(
    h: &Arc<dyn ApplyHandler>,
    cx: &Ctx,
    v: &mut ProposalView,
    applied: &Applied,
) -> Result<wrapt_shell_api::Reverted, ApplyError> {
    v.applied = Some(applied.clone());
    h.revert(
        cx,
        &RevertCall {
            view: v,
            applied,
            attempt: Attempt(1),
        },
    )
    .await
}

/// A creation revert never removes work done after the approval.
#[tokio::test]
async fn a_contact_revert_is_a_conflict_after_the_affiliation_or_the_person_was_edited() {
    let fx = Fx::new().await;
    let c = company(&fx, json!({"name": "Kestrel Robotics"})).await;
    let h = handler(&fx, "crm.create");
    let cx = fx.cx(pii_member(1));
    for (n, edit_person) in [false, true].into_iter().enumerate() {
        let mut v = view(
            "crm.create",
            None,
            json!({"entity": "contact", "company": c.key, "person": {"full_name": format!("Jonas Example {n}")}, "title": "VP Engineering"}),
            thread_actor(),
        );
        let applied = apply(&fx, &h, &cx, &v, 1).await.unwrap();
        let person = applied.created_ref.as_ref().unwrap().to_string();
        if edit_person {
            fx.service
                .update_person(&cx, &person, cmd(json!({"phone": "+1 555 0100"})), None)
                .await
                .unwrap();
        } else {
            fx.service
                .update_contact(&cx, &c.key, &person, cmd(json!({"title": "CTO"})))
                .await
                .unwrap();
        }
        let error = revert_of(&h, &cx, &mut v, &applied).await.unwrap_err();
        assert!(matches!(error, ApplyError::Conflict { .. }), "{error:?}");
        assert_eq!(fx.count("affiliation").await, i64::try_from(n).unwrap() + 1);
        let deleted: bool =
            sqlx::query_scalar("SELECT deleted_at IS NOT NULL FROM crm.person WHERE number = $1")
                .bind(i64::try_from(n).unwrap() + 1)
                .fetch_one(fx.test.admin())
                .await
                .unwrap();
        assert!(!deleted, "the person remains");
    }
}

#[tokio::test]
async fn a_company_revert_is_a_conflict_after_its_deal_was_edited() {
    let fx = Fx::new().await;
    let h = handler(&fx, "crm.create");
    let cx = fx.cx(member(1));
    let mut v = view(
        "crm.create",
        None,
        json!({"entity": "company", "company": {"name": "Tessellate AI"}, "deal": {"stage": "inbound"}}),
        thread_actor(),
    );
    let applied = apply(&fx, &h, &cx, &v, 1).await.unwrap();
    fx.service
        .update_deal(&cx, "D-1", cmd(json!({"value_cents": 120_000})), None)
        .await
        .unwrap();
    let error = revert_of(&h, &cx, &mut v, &applied).await.unwrap_err();
    assert!(matches!(error, ApplyError::Conflict { .. }), "{error:?}");
    let gone: bool = fx
        .scalar("SELECT deleted_at IS NOT NULL FROM crm.company")
        .await;
    let deal_gone: bool = fx
        .scalar("SELECT deleted_at IS NOT NULL FROM crm.deal")
        .await;
    assert!(!gone && !deal_gone, "company and deal remain");
}

/// Emails and a hand-set deal value are human values; a thread agent's
/// overwrite is held for review and leaves them intact.
#[tokio::test]
async fn emails_and_a_manual_deal_value_are_protected_from_agent_overwrites() {
    let fx = Fx::new().await;
    company(&fx, json!({"name": "Kestrel Robotics", "deal": {}})).await;
    let cx = fx.cx(pii_member(1));
    let person = fx
        .service
        .create_person(
            &cx,
            cmd(json!({"full_name": "Maya Example", "emails": [{"email": "maya@kestrel-robotics.example", "primary": true}]})),
        )
        .await
        .unwrap();
    let person = Entity {
        key: person.key,
        id: person.id.as_uuid(),
        version: person.version,
    };
    fx.service
        .update_deal(&cx, "D-1", cmd(json!({"value_cents": 250_000})), None)
        .await
        .unwrap();
    let deal = deal_of(&fx, "D-1").await;
    let h = handler(&fx, "crm.field");
    for (target, changes) in [
        (
            &person,
            json!({"emails": [{"email": "maya@elsewhere.example", "primary": true}]}),
        ),
        (&deal, json!({"value_cents": 1})),
    ] {
        let v = view(
            "crm.field",
            Some(target),
            json!({"changes": changes}),
            thread_actor(),
        );
        assert_eq!(
            validate(&h, &cx, &v).await.unwrap().policy_floor,
            Some(PolicyFloor::Review),
            "{changes}"
        );
    }
    let email: String = fx.scalar("SELECT email FROM crm.person_email").await;
    let value: i64 = fx.scalar("SELECT value_cents FROM crm.deal").await;
    assert_eq!(
        (email.as_str(), value),
        ("maya@kestrel-robotics.example", 250_000)
    );
}

/// A1-7: undoing a proposed deal value returns a computed value to its price's value, not to its
/// old number as a hand-set value.
#[tokio::test]
async fn reverting_a_value_proposal_restores_the_automatic_value_mode() {
    let fx = crate::pricing_deals::with_offer().await;
    let cx = fx.cx(member(1));
    // $50 a seat, 85 seats: 425_000 cents, computed from the price.
    crate::pricing_deals::patch(&fx, "D-1", json!({"price_id": "price_team"}))
        .await
        .unwrap();
    let deal = deal_of(&fx, "D-1").await;
    let h = handler(&fx, "crm.field");
    let mut v = view(
        "crm.field",
        Some(&deal),
        json!({"changes": {"value_cents": 90_000}}),
        thread_actor(),
    );
    let applied = apply(&fx, &h, &cx, &v, 1).await.unwrap();
    // The diff keeps showing the amount the proposal replaced.
    assert_eq!(applied.inverse["fields"]["value_cents"], json!(425_000));
    assert!(fx.service.deal(&cx, "D-1").await.unwrap().value_is_manual);
    revert_of(&h, &cx, &mut v, &applied).await.unwrap();
    let back = fx.service.deal(&cx, "D-1").await.unwrap();
    assert_eq!(back.value_cents, Some(425_000));
    assert!(
        !back.value_is_manual,
        "the revert restores the automatic mode"
    );
    fx.service
        .update_company(&cx, "C-1", cmd(json!({"custom": {"seats": 20}})), None)
        .await
        .unwrap();
    assert_eq!(
        fx.service.deal(&cx, "D-1").await.unwrap().value_cents,
        Some(100_000)
    );
}

/// CP3c: a deal with no price keeps the number it held (the retired per-unit rate gave it); undoing
/// a proposed value restores that number as a typed amount, since there is no rule to return to,
/// and nothing recomputes it.
#[tokio::test]
async fn reverting_a_value_proposal_on_an_unpriced_deal_restores_its_stored_number() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    company(
        &fx,
        json!({"name": "Larkspur Bank", "custom": {"seats": 10}, "deal": {}}),
    )
    .await;
    sqlx::query("UPDATE crm.deal SET value_cents = 60000, value_is_manual = false")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let deal = deal_of(&fx, "D-1").await;
    let h = handler(&fx, "crm.field");
    let mut v = view(
        "crm.field",
        Some(&deal),
        json!({"changes": {"value_cents": 90_000}}),
        thread_actor(),
    );
    let applied = apply(&fx, &h, &cx, &v, 1).await.unwrap();
    assert_eq!(applied.inverse["fields"]["value_cents"], json!(60_000));
    revert_of(&h, &cx, &mut v, &applied).await.unwrap();
    let back = fx.service.deal(&cx, "D-1").await.unwrap();
    assert_eq!(back.value_cents, Some(60_000));
    fx.service
        .update_company(&cx, "C-1", cmd(json!({"custom": {"seats": 20}})), None)
        .await
        .unwrap();
    assert_eq!(
        fx.service.deal(&cx, "D-1").await.unwrap().value_cents,
        Some(60_000)
    );
}

/// CP3c review M1: undoing a value proposal on an unpriced deal that had no value restores "no
/// value", including the flag. The public `value_cents: null` stays a no-op there.
#[tokio::test]
async fn reverting_a_value_proposal_on_a_valueless_unpriced_deal_restores_no_value() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    company(&fx, json!({"name": "Larkspur Bank", "deal": {}})).await;
    let deal = deal_of(&fx, "D-1").await;
    let h = handler(&fx, "crm.field");
    let mut v = view(
        "crm.field",
        Some(&deal),
        json!({"changes": {"value_cents": 90_000}}),
        thread_actor(),
    );
    let applied = apply(&fx, &h, &cx, &v, 1).await.unwrap();
    assert_eq!(
        fx.service.deal(&cx, "D-1").await.unwrap().value_cents,
        Some(90_000)
    );
    revert_of(&h, &cx, &mut v, &applied).await.unwrap();
    let back = fx.service.deal(&cx, "D-1").await.unwrap();
    assert_eq!(back.value_cents, None);
    assert!(!back.value_is_manual);
}

/// CP3c review M1: an inverse recorded before the typed-value format (`automatic` names the value)
/// restores on an unpriced deal too: the recorded number, or no value.
#[tokio::test]
async fn reverting_an_old_automatic_inverse_on_an_unpriced_deal_restores_the_recorded_value() {
    for recorded in [json!(null), json!(60_000)] {
        let fx = Fx::new().await;
        let cx = fx.cx(member(1));
        company(&fx, json!({"name": "Larkspur Bank", "deal": {}})).await;
        let deal = deal_of(&fx, "D-1").await;
        let h = handler(&fx, "crm.field");
        let mut v = view(
            "crm.field",
            Some(&deal),
            json!({"changes": {"value_cents": 90_000}}),
            thread_actor(),
        );
        let mut applied = apply(&fx, &h, &cx, &v, 1).await.unwrap();
        applied.inverse = json!({
            "fields": {"value_cents": recorded},
            "target": applied.inverse["target"],
            "automatic": ["value_cents"],
        });
        revert_of(&h, &cx, &mut v, &applied).await.unwrap();
        let back = fx.service.deal(&cx, "D-1").await.unwrap();
        assert_eq!(back.value_cents, recorded.as_i64(), "{recorded}");
        assert!(!back.value_is_manual);
    }
}

/// CP3c review M2: undoing a price proposal gives back the amounts and the flag the deal had, not
/// the amount the price produced.
#[tokio::test]
async fn reverting_a_price_proposal_restores_the_previous_amounts() {
    for before in [None, Some(60_000_i64)] {
        let fx = crate::pricing_deals::with_offer().await;
        let cx = fx.cx(member(1));
        if let Some(n) = before {
            sqlx::query("UPDATE crm.deal SET value_cents = $1, value_is_manual = false")
                .bind(n)
                .execute(fx.test.admin())
                .await
                .unwrap();
        }
        let deal = deal_of(&fx, "D-1").await;
        let h = handler(&fx, "crm.field");
        let mut v = view(
            "crm.field",
            Some(&deal),
            json!({"changes": {"price_id": "price_team", "quantity": 10}}),
            thread_actor(),
        );
        let applied = apply(&fx, &h, &cx, &v, 1).await.unwrap();
        let mid = fx.service.deal(&cx, "D-1").await.unwrap();
        assert_eq!(mid.value_cents, Some(50_000), "the price gives the amount");
        revert_of(&h, &cx, &mut v, &applied).await.unwrap();
        let back = fx.service.deal(&cx, "D-1").await.unwrap();
        assert_eq!(back.value_cents, before, "{before:?}");
        assert_eq!(back.value_one_time_cents, None);
        assert!(!back.value_is_manual);
        assert!(back.price.is_none());
    }
}
