//! Deals: create, patch, close, reopen, the value rule, stages and the pipeline (CC4 B3, D4).

use serde_json::json;
use sqlx::Row;
use wrapt_core::Version;
use wrapt_crm_api::{CrmError, DealStatus, StageKind};

use crate::support::{Fx, admin, agent, cmd, member, user};

fn pointer(e: CrmError, expected: &str) {
    let CrmError::Invalid(errors) = e else {
        panic!("expected field errors, got {e:?}")
    };
    assert!(errors.iter().any(|e| e.pointer == expected), "{errors:?}");
}

/// Creates company `C-n` named `name` with its Inbound deal `D-n`.
async fn with_deal(fx: &Fx, name: &str) {
    let cx = fx.cx(member(1));
    fx.service
        .create_company(&cx, cmd(json!({"name": name, "deal": {}})))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_stage_move_resets_stage_entered_at_and_a_reorder_does_not() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    with_deal(&fx, "Kestrel Robotics").await;
    with_deal(&fx, "Tessellate AI").await;
    let first = fx.service.deal(&cx, "D-1").await.unwrap();
    fx.clock.advance(jiff::SignedDuration::from_hours(5));
    // D-2 was created on top of D-1; putting D-1 before D-2 reorders within Inbound.
    let reordered = fx
        .service
        .move_deal(
            &cx,
            "D-1",
            cmd(json!({"before": "D-2"})),
            Some(first.version),
        )
        .await
        .unwrap();
    assert_eq!(reordered.stage, "inbound");
    assert_eq!(reordered.stage_entered_at, first.stage_entered_at);
    assert_ne!(reordered.rank, first.rank);
    assert!(reordered.updated_at > first.updated_at);
    assert!(fx.events("crm.deal.stage_changed").await.is_empty());
    // A move to another column resets it and emits the stage change.
    let moved = fx
        .service
        .move_deal(&cx, "D-1", cmd(json!({"stage": "demo"})), None)
        .await
        .unwrap();
    assert_eq!(moved.stage, "demo");
    assert_eq!(moved.stage_entered_at, cx.now());
    assert_eq!(fx.events("crm.deal.stage_changed").await.len(), 1);
    // The graph chip follows the stage key.
    let chip: Option<String> = fx
        .scalar("SELECT chip_state FROM graph.entity WHERE prefix = 'D' AND number = 1")
        .await;
    assert_eq!(chip.as_deref(), Some("demo"));
}

async fn order(fx: &Fx, stage: &str) -> Vec<String> {
    sqlx::query(
        "SELECT 'D-' || d.number AS key FROM crm.deal d JOIN crm.stage s ON s.id = d.stage_id \
         WHERE s.key = $1 AND d.status = 'open' AND d.deleted_at IS NULL ORDER BY d.rank",
    )
    .bind(stage)
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| r.get("key"))
    .collect()
}

#[tokio::test]
async fn move_places_a_deal_between_the_anchors_current_neighbours() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    for name in ["A Co", "B Co", "C Co", "D Co"] {
        with_deal(&fx, name).await;
    }
    // Newest first: D-4, D-3, D-2, D-1.
    assert_eq!(order(&fx, "inbound").await, ["D-4", "D-3", "D-2", "D-1"]);
    fx.service
        .move_deal(&cx, "D-1", cmd(json!({"after": "D-4"})), None)
        .await
        .unwrap();
    assert_eq!(order(&fx, "inbound").await, ["D-4", "D-1", "D-3", "D-2"]);
    fx.service
        .move_deal(&cx, "D-4", cmd(json!({"before": "D-2"})), None)
        .await
        .unwrap();
    assert_eq!(order(&fx, "inbound").await, ["D-1", "D-3", "D-4", "D-2"]);
    // Into another column between its two cards.
    fx.service
        .move_deal(&cx, "D-1", cmd(json!({"stage": "demo"})), None)
        .await
        .unwrap();
    fx.service
        .move_deal(
            &cx,
            "D-2",
            cmd(json!({"stage": "demo", "after": "D-1"})),
            None,
        )
        .await
        .unwrap();
    fx.service
        .move_deal(
            &cx,
            "D-3",
            cmd(json!({"stage": "demo", "after": "D-1", "before": "D-2"})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(order(&fx, "demo").await, ["D-1", "D-3", "D-2"]);
    assert_eq!(order(&fx, "inbound").await, ["D-4"]);
}

#[tokio::test]
async fn move_refuses_closed_targets_foreign_anchors_and_itself() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    with_deal(&fx, "A Co").await;
    with_deal(&fx, "B Co").await;
    fx.service
        .move_deal(&cx, "D-2", cmd(json!({"stage": "demo"})), None)
        .await
        .unwrap();
    for stage in ["won", "lost"] {
        let e = fx
            .service
            .move_deal(&cx, "D-1", cmd(json!({"stage": stage})), None)
            .await
            .unwrap_err();
        pointer(e, "/stage");
    }
    // D-2 is in Demo, so it is no anchor for a move inside Inbound.
    let e = fx
        .service
        .move_deal(&cx, "D-1", cmd(json!({"after": "D-2"})), None)
        .await
        .unwrap_err();
    pointer(e, "/after");
    let e = fx
        .service
        .move_deal(&cx, "D-1", cmd(json!({"before": "D-1"})), None)
        .await
        .unwrap_err();
    pointer(e, "/before");
    let e = fx
        .service
        .move_deal(&cx, "D-1", cmd(json!({"before": "D-99"})), None)
        .await
        .unwrap_err();
    pointer(e, "/before");
    let e = fx
        .service
        .move_deal(&cx, "D-1", cmd(json!({"stage": "nowhere"})), None)
        .await
        .unwrap_err();
    pointer(e, "/stage");
    assert_eq!(
        fx.service
            .move_deal(&cx, "D-99", cmd(json!({})), None)
            .await
            .unwrap_err(),
        CrmError::NotFound
    );
    // A closed deal does not move.
    fx.service
        .close_deal(&cx, "D-1", cmd(json!({"outcome": "won"})), None)
        .await
        .unwrap();
    let e = fx
        .service
        .move_deal(&cx, "D-1", cmd(json!({"stage": "demo"})), None)
        .await
        .unwrap_err();
    pointer(e, "/status");
}

#[tokio::test]
async fn close_with_and_without_a_reason_and_the_outcome_of_a_closed_deal_can_change() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    with_deal(&fx, "Driftwood CMS").await;
    let lost = fx
        .service
        .close_deal(
            &cx,
            "D-1",
            cmd(json!({"outcome": "lost", "reason": " Building in-house "})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(lost.status, DealStatus::Lost);
    assert_eq!(lost.stage, "lost");
    assert_eq!(lost.stage_kind, StageKind::Lost);
    assert_eq!(lost.lost_reason.as_deref(), Some("Building in-house"));
    assert_eq!(lost.closed_at, Some(cx.now()));
    assert_eq!(fx.events("crm.deal.closed").await.len(), 1);
    assert_eq!(fx.events("crm.deal.stage_changed").await.len(), 1);
    // With the open deal gone the company is no longer a prospect.
    let company = fx.service.company(&cx, "C-1").await.unwrap();
    assert!(company.deal.is_none());
    assert_eq!(company.relationship, None);
    assert_eq!(company.deals.len(), 1);
    assert_eq!(
        company.deals[0].lost_reason.as_deref(),
        Some("Building in-house")
    );
    // Won ← Lost: the outcome switches, the reason goes and closed_at is set again.
    fx.clock.advance(jiff::SignedDuration::from_hours(3));
    let won = fx
        .service
        .close_deal(&cx, "D-1", cmd(json!({"outcome": "won"})), None)
        .await
        .unwrap();
    assert_eq!(won.status, DealStatus::Won);
    assert_eq!(won.stage, "won");
    assert_eq!(won.lost_reason, None);
    assert_eq!(won.closed_at, Some(cx.now()));
    assert!(won.closed_at > lost.closed_at);
    let closed: Vec<_> = fx.events("crm.deal.closed").await;
    assert_eq!(closed.len(), 2);
    let payload: serde_json::Value = closed[1].get("payload");
    assert_eq!(payload["previous_status"], json!("lost"));
    // Closing as the same outcome again changes nothing.
    let same = fx
        .service
        .close_deal(&cx, "D-1", cmd(json!({"outcome": "won"})), None)
        .await
        .unwrap();
    assert_eq!(same.version, won.version);
    // A reason belongs to Lost only, and is bounded; a blank reason is none.
    with_deal(&fx, "Other").await;
    let e = fx
        .service
        .close_deal(
            &cx,
            "D-2",
            cmd(json!({"outcome": "won", "reason": "x"})),
            None,
        )
        .await
        .unwrap_err();
    pointer(e, "/reason");
    let e = fx
        .service
        .close_deal(
            &cx,
            "D-2",
            cmd(json!({"outcome": "lost", "reason": "r".repeat(201)})),
            None,
        )
        .await
        .unwrap_err();
    pointer(e, "/reason");
    let blank = fx
        .service
        .close_deal(
            &cx,
            "D-2",
            cmd(json!({"outcome": "lost", "reason": "  "})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(blank.lost_reason, None);
}

#[tokio::test]
async fn reopen_returns_a_closed_deal_to_the_top_of_an_open_column_unless_a_sibling_is_open() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    with_deal(&fx, "Brightline Health").await;
    with_deal(&fx, "Other").await;
    fx.service
        .close_deal(
            &cx,
            "D-1",
            cmd(json!({"outcome": "lost", "reason": "No budget"})),
            None,
        )
        .await
        .unwrap();
    // A second deal for the company while the first is closed is allowed ...
    let second = fx
        .service
        .create_deal(&cx, cmd(json!({"company": "C-1", "stage": "contacted"})))
        .await
        .unwrap();
    assert_eq!(second.key, "D-3");
    // ... and then the first cannot be reopened; the answer names the open one.
    assert_eq!(
        fx.service
            .reopen_deal(&cx, "D-1", cmd(json!({"stage": "demo"})), None)
            .await
            .unwrap_err(),
        CrmError::Conflict {
            existing: Some("D-3".into())
        }
    );
    fx.service
        .close_deal(&cx, "D-3", cmd(json!({"outcome": "won"})), None)
        .await
        .unwrap();
    let reopened = fx
        .service
        .reopen_deal(&cx, "D-1", cmd(json!({"stage": "demo"})), None)
        .await
        .unwrap();
    assert_eq!(reopened.status, DealStatus::Open);
    assert_eq!(reopened.stage, "demo");
    assert_eq!(reopened.closed_at, None);
    assert_eq!(reopened.lost_reason, None);
    assert_eq!(reopened.stage_entered_at, cx.now());
    assert_eq!(order(&fx, "demo").await, ["D-1"]);
    assert_eq!(fx.events("crm.deal.reopened").await.len(), 1);
    // Only closed deals reopen, and only into open stages.
    let e = fx
        .service
        .reopen_deal(&cx, "D-1", cmd(json!({"stage": "demo"})), None)
        .await
        .unwrap_err();
    pointer(e, "/status");
    let e = fx
        .service
        .reopen_deal(&cx, "D-3", cmd(json!({"stage": "lost"})), None)
        .await
        .unwrap_err();
    pointer(e, "/stage");
}

#[tokio::test]
async fn company_deals_lists_the_open_deal_first_then_closed_ones_by_closed_at_descending() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    with_deal(&fx, "Mosaic Retail").await;
    fx.service
        .close_deal(&cx, "D-1", cmd(json!({"outcome": "lost"})), None)
        .await
        .unwrap();
    fx.clock.advance(jiff::SignedDuration::from_hours(1));
    fx.service
        .create_deal(&cx, cmd(json!({"company": "C-1"})))
        .await
        .unwrap();
    fx.service
        .close_deal(&cx, "D-2", cmd(json!({"outcome": "won"})), None)
        .await
        .unwrap();
    fx.clock.advance(jiff::SignedDuration::from_hours(1));
    fx.service
        .create_deal(&cx, cmd(json!({"company": "C-1", "stage": "pilot"})))
        .await
        .unwrap();
    let company = fx.service.company(&cx, "C-1").await.unwrap();
    let keys: Vec<_> = company
        .deals
        .iter()
        .map(|d| (d.key.as_str(), d.status))
        .collect();
    assert_eq!(
        keys,
        [
            ("D-3", DealStatus::Open),
            ("D-2", DealStatus::Won),
            ("D-1", DealStatus::Lost)
        ]
    );
    assert_eq!(company.deal.as_ref().unwrap().key, "D-3");
}

#[tokio::test]
async fn a_second_open_deal_in_one_pipeline_is_a_conflict_that_names_the_first() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    with_deal(&fx, "Halcyon Pay").await;
    assert_eq!(
        fx.service
            .create_deal(&cx, cmd(json!({"company": "C-1", "pipeline": "sales"})))
            .await
            .unwrap_err(),
        CrmError::Conflict {
            existing: Some("D-1".into())
        }
    );
    let e = fx
        .service
        .create_deal(&cx, cmd(json!({"company": "C-99"})))
        .await
        .unwrap_err();
    pointer(e, "/company");
    let e = fx
        .service
        .create_deal(&cx, cmd(json!({"company": "nonsense"})))
        .await
        .unwrap_err();
    pointer(e, "/company");
    let e = fx
        .service
        .create_deal(&cx, cmd(json!({"company": "C-1", "pipeline": "nope"})))
        .await
        .unwrap_err();
    pointer(e, "/pipeline");
    fx.service
        .close_deal(&cx, "D-1", cmd(json!({"outcome": "won"})), None)
        .await
        .unwrap();
    let e = fx
        .service
        .create_deal(&cx, cmd(json!({"company": "C-1", "stage": "won"})))
        .await
        .unwrap_err();
    pointer(e, "/stage");
}

#[tokio::test]
async fn a_deal_with_no_price_has_no_value_and_a_typed_value_sticks() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    // CP3c: the legacy per-unit rate is gone; a deal with no price has no value of its own.
    fx.service
        .create_company(
            &cx,
            cmd(json!({"name": "Larkspur Bank", "custom": {"seats": 60}, "deal": {}})),
        )
        .await
        .unwrap();
    let deal = fx.service.deal(&cx, "D-1").await.unwrap();
    assert_eq!(deal.value_cents, None);
    assert!(!deal.value_is_manual);
    // A change of seats gives it no value either.
    fx.service
        .update_company(&cx, "C-1", cmd(json!({"custom": {"seats": 100}})), None)
        .await
        .unwrap();
    let deal = fx.service.deal(&cx, "D-1").await.unwrap();
    assert_eq!(deal.value_cents, None);
    assert_eq!(deal.effective_quantity, Some(100));
    // A typed value sticks across later seats changes.
    let manual = fx
        .service
        .update_deal(
            &cx,
            "D-1",
            cmd(json!({"value_cents": 1_000})),
            Some(deal.version),
        )
        .await
        .unwrap();
    assert_eq!(manual.value_cents, Some(1_000));
    assert!(manual.value_is_manual);
    fx.service
        .update_company(&cx, "C-1", cmd(json!({"custom": {"seats": 5}})), None)
        .await
        .unwrap();
    assert_eq!(
        fx.service.deal(&cx, "D-1").await.unwrap().value_cents,
        Some(1_000)
    );
    // null on a deal with no price has nothing to go back to: the typed value stays.
    let same = fx
        .service
        .update_deal(&cx, "D-1", cmd(json!({"value_cents": null})), None)
        .await
        .unwrap();
    assert_eq!(
        (same.value_cents, same.value_is_manual),
        (Some(1_000), true)
    );
    // A closed deal keeps the value it had.
    fx.service
        .close_deal(&cx, "D-1", cmd(json!({"outcome": "won"})), None)
        .await
        .unwrap();
    fx.service
        .update_company(&cx, "C-1", cmd(json!({"custom": {"seats": 20}})), None)
        .await
        .unwrap();
    assert_eq!(
        fx.service.deal(&cx, "D-1").await.unwrap().value_cents,
        Some(1_000)
    );
    let e = fx
        .service
        .update_deal(&cx, "D-1", cmd(json!({"value_cents": -1})), None)
        .await
        .unwrap_err();
    pointer(e, "/value_cents");
}

#[tokio::test]
async fn a_deal_patch_moves_to_the_top_of_a_column_sets_owner_and_validates_custom_values() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    with_deal(&fx, "A Co").await;
    with_deal(&fx, "B Co").await;
    with_deal(&fx, "C Co").await;
    let moved = fx
        .service
        .update_deal(
            &cx,
            "D-1",
            cmd(json!({"stage": "contacted", "owner_id": user(2)})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(moved.stage, "contacted");
    assert_eq!(moved.owner_id, Some(user(2)));
    // D-1 is at version 2 after the move; version 1 is stale.
    assert_eq!(
        fx.service
            .update_deal(
                &cx,
                "D-1",
                cmd(json!({"source": "x"})),
                Some(Version::INITIAL)
            )
            .await
            .unwrap_err(),
        CrmError::VersionConflict {
            current: moved.version
        }
    );
    fx.service
        .update_deal(&cx, "D-2", cmd(json!({"stage": "contacted"})), None)
        .await
        .unwrap();
    assert_eq!(order(&fx, "contacted").await, ["D-2", "D-1"]);
    assert_eq!(fx.events("crm.deal.owner_changed").await.len(), 1);
    let dated = fx
        .service
        .update_deal(
            &cx,
            "D-1",
            cmd(json!({"custom": {"pilot_start": "2026-11-02"}})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(dated.custom["pilot_start"], json!("2026-11-02"));
    let e = fx
        .service
        .update_deal(
            &cx,
            "D-1",
            cmd(json!({"custom": {"pilot_start": "soon"}})),
            None,
        )
        .await
        .unwrap_err();
    pointer(e, "/custom/pilot_start");
    let e = fx
        .service
        .update_deal(&cx, "D-1", cmd(json!({"owner_id": user(77)})), None)
        .await
        .unwrap_err();
    pointer(e, "/owner_id");
    let e = fx
        .service
        .update_deal(&cx, "D-1", cmd(json!({"stage": "won"})), None)
        .await
        .unwrap_err();
    pointer(e, "/stage");
    // A closed deal is reopened, not patched into a stage.
    fx.service
        .close_deal(&cx, "D-3", cmd(json!({"outcome": "lost"})), None)
        .await
        .unwrap();
    let e = fx
        .service
        .update_deal(&cx, "D-3", cmd(json!({"stage": "demo"})), None)
        .await
        .unwrap_err();
    pointer(e, "/stage");
    // The owner can be cleared.
    let cleared = fx
        .service
        .update_deal(&cx, "D-1", cmd(json!({"owner_id": null})), None)
        .await
        .unwrap();
    assert_eq!(cleared.owner_id, None);
}

#[tokio::test]
async fn a_member_renames_a_stage_and_only_an_admin_changes_the_lead_both_audited() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let pipeline = fx.service.pipeline(&cx, "sales").await.unwrap();
    assert_eq!(pipeline.stages.len(), 6);
    let renamed = fx
        .service
        .rename_stage(
            &cx,
            "sales",
            "demo",
            cmd(json!({"name": "  Product demo "})),
        )
        .await
        .unwrap();
    let demo = renamed.stages.iter().find(|s| s.key == "demo").unwrap();
    assert_eq!(demo.name, "Product demo");
    assert_eq!(renamed.version.get(), pipeline.version.get() + 1);
    // Deals show the new name under the stable key.
    with_deal(&fx, "Kestrel Robotics").await;
    fx.service
        .move_deal(&cx, "D-1", cmd(json!({"stage": "demo"})), None)
        .await
        .unwrap();
    let deal = fx.service.deal(&cx, "D-1").await.unwrap();
    assert_eq!(
        (deal.stage.as_str(), deal.stage_name.as_str()),
        ("demo", "Product demo")
    );
    for bad in ["", "   ", &"n".repeat(41)] {
        let e = fx
            .service
            .rename_stage(&cx, "sales", "demo", cmd(json!({"name": bad})))
            .await
            .unwrap_err();
        pointer(e, "/name");
    }
    assert_eq!(
        fx.service
            .rename_stage(&cx, "sales", "nowhere", cmd(json!({"name": "X"})))
            .await
            .unwrap_err(),
        CrmError::NotFound
    );
    assert_eq!(
        fx.service
            .rename_stage(&cx, "nope", "demo", cmd(json!({"name": "X"})))
            .await
            .unwrap_err(),
        CrmError::NotFound
    );
    let (actor, principal) = agent(1, wrapt_core::actor::AgentKind::Thread, true);
    let agent_cx = wrapt_core::Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap();
    assert_eq!(
        fx.service
            .rename_stage(&agent_cx, "sales", "demo", cmd(json!({"name": "X"})))
            .await
            .unwrap_err(),
        CrmError::Forbidden
    );
    // Lead and lost reasons: a member is forbidden, an administrator may.
    let patch = json!({"lead_user_id": user(2), "lost_reasons": ["No budget", " Other "]});
    assert_eq!(
        fx.service
            .update_pipeline(&cx, "sales", cmd(patch.clone()), None)
            .await
            .unwrap_err(),
        CrmError::Forbidden
    );
    let boss = fx.cx(admin(9));
    let updated = fx
        .service
        .update_pipeline(&boss, "sales", cmd(patch), Some(renamed.version))
        .await
        .unwrap();
    assert_eq!(updated.lead_user_id, Some(user(2)));
    assert_eq!(updated.lost_reasons, ["No budget", "Other"]);
    assert_eq!(
        fx.service
            .update_pipeline(
                &boss,
                "sales",
                cmd(json!({"lost_reasons": []})),
                Some(renamed.version)
            )
            .await
            .unwrap_err(),
        CrmError::VersionConflict {
            current: updated.version
        }
    );
    let e = fx
        .service
        .update_pipeline(
            &boss,
            "sales",
            cmd(json!({"lost_reasons": ["a", "A"]})),
            None,
        )
        .await
        .unwrap_err();
    pointer(e, "/lost_reasons/1");
    let e = fx
        .service
        .update_pipeline(&boss, "sales", cmd(json!({"lead_user_id": user(77)})), None)
        .await
        .unwrap_err();
    pointer(e, "/lead_user_id");
    let cleared = fx
        .service
        .update_pipeline(&boss, "sales", cmd(json!({"lead_user_id": null})), None)
        .await
        .unwrap();
    assert_eq!(cleared.lead_user_id, None);
    // Both kinds of change are audited, without content.
    let rows = sqlx::query("SELECT action, details FROM audit.entry WHERE action LIKE 'crm.%' ORDER BY occurred_at, id")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    let actions: Vec<String> = rows.iter().map(|r| r.get("action")).collect();
    assert_eq!(
        actions,
        [
            "crm.stage_renamed",
            "crm.pipeline_updated",
            "crm.pipeline_updated"
        ]
    );
    let details: serde_json::Value = rows[0].get("details");
    assert_eq!(details, json!({"pipeline": "sales", "stage": "demo"}));
    // The field definitions are listed per entity.
    let fields = fx
        .service
        .fields(&cx, Some(wrapt_crm_api::FieldEntity::Company))
        .await
        .unwrap();
    assert_eq!(fields.len(), 8);
    assert_eq!(fields[1].key, "seats");
    assert_eq!(fx.service.fields(&cx, None).await.unwrap().len(), 9);
}
