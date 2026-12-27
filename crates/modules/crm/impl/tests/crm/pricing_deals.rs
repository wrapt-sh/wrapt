//! Deal price and quantity (ADR-0111, CP1 T4): the snapshot, the value it gives, override and
//! reset, the refusals, the legacy fallback, the agent review floor, the per-price lock and the
//! catalog being unavailable.

use std::sync::Arc;

use serde_json::{Value, json};
use wrapt_core::actor::AgentKind;
use wrapt_core::{Actor, Ctx};
use wrapt_crm_api::{CrmError, Deal};
use wrapt_revenue_api::{NotOffered, PriceChange};
use wrapt_shell_api::{
    ApplyCall, ApplyHandler, Attempt, PolicyFloor, ProposalClass, ProposalId, ProposalState,
    ProposalView, RevertCall, Target,
};

use crate::support::{Fx, admin, agent, cmd, member, one_time_price, per_unit_price};

/// A stripe rule offering the whole of `prod_team`, counted by seats.
#[allow(clippy::needless_pass_by_value)]
pub fn rule(offer: Value) -> Value {
    json!({"pricing": {
        "mode": "stripe",
        "counted_field": {"entity": "company", "key": "seats"},
        "unit_label": "seat",
        "unit_label_plural": "seats",
        "include_one_time": false,
        "offer": offer,
        "stage_probabilities": {},
    }})
}

pub fn team_offer() -> Value {
    json!([{"product_id": "prod_team", "price_id": null, "quantity_one": false}])
}

/// The fixture with `price_team` ($50 a seat a month) and `price_year` ($480 a seat a
/// year) of `prod_team`, the pipeline offering the product, and `C-1`/`D-1` with 85 seats.
pub async fn with_offer() -> Fx {
    let fx = Fx::new().await;
    fx.catalog
        .put(per_unit_price("price_team", "prod_team", 5000, "month"));
    fx.catalog
        .put(per_unit_price("price_year", "prod_team", 48000, "year"));
    fx.catalog
        .put(per_unit_price("price_other", "prod_other", 100, "month"));
    fx.service
        .update_pipeline(&fx.cx(admin(9)), "sales", cmd(rule(team_offer())), None)
        .await
        .unwrap();
    fx.service
        .create_company(
            &fx.cx(member(1)),
            cmd(json!({"name": "Kestrel Robotics", "custom": {"seats": 85}, "deal": {}})),
        )
        .await
        .unwrap();
    fx
}

pub async fn patch(fx: &Fx, key: &str, body: Value) -> Result<Deal, CrmError> {
    fx.service
        .update_deal(&fx.cx(member(1)), key, cmd(body), None)
        .await
}

fn code_of(e: &CrmError) -> String {
    match e {
        CrmError::Invalid(errors) => errors[0].code.clone(),
        other => panic!("expected field errors, got {other:?}"),
    }
}

#[tokio::test]
async fn picking_a_price_snapshots_it_and_values_the_deal() {
    let fx = with_offer().await;
    // No price, no value (CP3c: the legacy 85 x $80 rule is gone) until a price is picked.
    assert_eq!(
        fx.service
            .deal(&fx.cx(member(1)), "D-1")
            .await
            .unwrap()
            .value_cents,
        None
    );
    let d = patch(&fx, "D-1", json!({"price_id": "price_team"}))
        .await
        .unwrap();
    // 85 seats x $50 a month.
    assert_eq!(d.value_cents, Some(425_000));
    assert_eq!(d.computed_value_cents, Some(425_000));
    assert!(!d.value_overridden && !d.value_is_manual);
    let price = d.price.unwrap();
    assert_eq!(
        (price.price_id.as_str(), price.product_id.as_str()),
        ("price_team", "prod_team")
    );
    assert_eq!(price.currency, "usd");
    assert!(price.active_in_stripe);
    let snapshots: i64 = fx.scalar("SELECT count(*) FROM crm.deal_price").await;
    assert_eq!(snapshots, 1);
    // The update names what changed, including the price.
    let events = fx.events("crm.deal.updated").await;
    let payload: Value = sqlx::Row::get(events.last().unwrap(), "payload");
    assert_eq!(payload["changes"]["price_id"]["to"], "price_team");
    assert_eq!(payload["changes"]["value_cents"]["to"], 425_000);
    // A yearly price is normalised to a month: $480 x 85 / 12.
    let d = patch(&fx, "D-1", json!({"price_id": "price_year"}))
        .await
        .unwrap();
    assert_eq!(d.value_cents, Some(340_000));
}

#[tokio::test]
async fn the_quantity_falls_back_to_the_counted_field_and_a_typed_quantity_wins() {
    let fx = with_offer().await;
    patch(&fx, "D-1", json!({"price_id": "price_team"}))
        .await
        .unwrap();
    let d = patch(&fx, "D-1", json!({"quantity": 10})).await.unwrap();
    assert_eq!((d.quantity, d.value_cents), (Some(10), Some(50_000)));
    // The counted field no longer decides while a quantity is typed.
    let cx = fx.cx(member(1));
    fx.service
        .update_company(&cx, "C-1", cmd(json!({"custom": {"seats": 100}})), None)
        .await
        .unwrap();
    assert_eq!(
        fx.service.deal(&cx, "D-1").await.unwrap().value_cents,
        Some(50_000)
    );
    // Null returns to the field.
    let d = patch(&fx, "D-1", json!({"quantity": null})).await.unwrap();
    assert_eq!((d.quantity, d.value_cents), (None, Some(500_000)));
    let bad = patch(&fx, "D-1", json!({"quantity": -1}))
        .await
        .unwrap_err();
    assert!(matches!(bad, CrmError::Invalid(_)));
}

#[tokio::test]
async fn an_override_sticks_and_reset_returns_to_the_computed_value() {
    let fx = with_offer().await;
    patch(&fx, "D-1", json!({"price_id": "price_team"}))
        .await
        .unwrap();
    let d = patch(&fx, "D-1", json!({"value_cents": 100_000}))
        .await
        .unwrap();
    assert!(d.value_overridden && d.value_is_manual);
    assert_eq!(
        (d.value_cents, d.computed_value_cents),
        (Some(100_000), Some(425_000))
    );
    // Neither a new quantity nor the counted field moves an overridden value.
    let d = patch(&fx, "D-1", json!({"quantity": 30})).await.unwrap();
    assert_eq!(
        (d.value_cents, d.computed_value_cents),
        (Some(100_000), Some(150_000))
    );
    let d = patch(&fx, "D-1", json!({"value_cents": null}))
        .await
        .unwrap();
    assert!(!d.value_overridden && !d.value_is_manual);
    assert_eq!(d.value_cents, Some(150_000));
    assert_eq!(d.computed_value_cents, Some(150_000));
    let d = patch(&fx, "D-1", json!({"quantity": null})).await.unwrap();
    assert_eq!(d.value_cents, Some(425_000));
}

#[tokio::test]
async fn unoffered_archived_and_unpriceable_prices_are_refused_except_the_deals_own() {
    let fx = with_offer().await;
    // A price of a product the pipeline does not offer.
    let e = patch(&fx, "D-1", json!({"price_id": "price_other"}))
        .await
        .unwrap_err();
    assert_eq!(code_of(&e), "crm.price_not_offered");
    // A price that does not exist.
    let e = patch(&fx, "D-1", json!({"price_id": "price_nope"}))
        .await
        .unwrap_err();
    assert_eq!(code_of(&e), "crm.price_not_offered");
    // Archived: the catalog says why.
    let mut archived = per_unit_price("price_old", "prod_team", 4000, "month");
    archived.active = false;
    archived.not_offered = Some(NotOffered::Archived);
    fx.catalog.put(archived);
    let e = patch(&fx, "D-1", json!({"price_id": "price_old"}))
        .await
        .unwrap_err();
    assert_eq!(code_of(&e), "crm.price_not_offered");
    // A price in another currency with no option for ours.
    let mut euro = per_unit_price("price_eur", "prod_team", 4000, "month");
    euro.currency = "eur".to_owned();
    euro.currencies = vec!["eur".to_owned()];
    fx.catalog.put(euro);
    let e = patch(&fx, "D-1", json!({"price_id": "price_eur"}))
        .await
        .unwrap_err();
    assert_eq!(code_of(&e), "crm.price_not_offered");
    // One-time prices are off until the pipeline turns them on.
    fx.catalog
        .put(one_time_price("price_setup", "prod_team", 250_000));
    let e = patch(&fx, "D-1", json!({"price_id": "price_setup"}))
        .await
        .unwrap_err();
    assert_eq!(code_of(&e), "crm.price_not_offered");
    // Nothing was written by a refusal.
    let snapshots: i64 = fx.scalar("SELECT count(*) FROM crm.deal_price").await;
    assert_eq!(snapshots, 0);
    // The deal's own price stays pickable after it is archived.
    patch(&fx, "D-1", json!({"price_id": "price_team"}))
        .await
        .unwrap();
    let mut gone = per_unit_price("price_team", "prod_team", 5000, "month");
    gone.active = false;
    gone.not_offered = Some(NotOffered::Archived);
    fx.catalog.put(gone);
    let d = patch(&fx, "D-1", json!({"price_id": "price_team"}))
        .await
        .unwrap();
    assert_eq!(d.price.unwrap().price_id, "price_team");
    // A manual pipeline offers nothing.
    let mut manual = rule(team_offer());
    manual["pricing"]["mode"] = json!("manual");
    fx.service
        .update_pipeline(&fx.cx(admin(9)), "sales", cmd(manual), None)
        .await
        .unwrap();
    let e = patch(&fx, "D-1", json!({"price_id": "price_year"}))
        .await
        .unwrap_err();
    assert_eq!(code_of(&e), "crm.price_not_offered");
}

#[tokio::test]
async fn one_time_prices_are_picked_when_the_pipeline_offers_them_and_stay_out_of_mrr() {
    let fx = with_offer().await;
    fx.catalog
        .put(one_time_price("price_setup", "prod_team", 250_000));
    let mut on = rule(team_offer());
    on["pricing"]["include_one_time"] = json!(true);
    fx.service
        .update_pipeline(&fx.cx(admin(9)), "sales", cmd(on), None)
        .await
        .unwrap();
    let d = patch(
        &fx,
        "D-1",
        json!({"price_id": "price_setup", "quantity": 1}),
    )
    .await
    .unwrap();
    assert_eq!(
        (d.value_cents, d.value_one_time_cents),
        (None, Some(250_000))
    );
    // A typed amount on a one-time price is a one-time amount.
    let d = patch(&fx, "D-1", json!({"value_cents": 300_000}))
        .await
        .unwrap();
    assert_eq!(
        (d.value_cents, d.value_one_time_cents),
        (None, Some(300_000))
    );
    assert!(d.value_overridden);
}

#[tokio::test]
async fn removing_a_price_leaves_the_stored_value_in_place() {
    let fx = with_offer().await;
    patch(&fx, "D-1", json!({"price_id": "price_team"}))
        .await
        .unwrap();
    let d = patch(&fx, "D-1", json!({"price_id": null})).await.unwrap();
    assert!(d.price.is_none());
    // CP3c: there is no rule to fall back to, so the value the price gave stays.
    assert_eq!(d.value_cents, Some(425_000));
    assert!(!d.value_is_manual);
    let snapshots: i64 = fx.scalar("SELECT count(*) FROM crm.deal_price").await;
    assert_eq!(snapshots, 0);
}

#[tokio::test]
async fn deals_with_no_price_have_no_value_before_and_after_a_rule_is_saved() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    for (name, seats) in [
        ("A Co", json!(60)),
        ("B Co", json!(7)),
        ("C Co", json!(null)),
    ] {
        fx.service
            .create_company(
                &cx,
                cmd(json!({"name": name, "custom": {"seats": seats}, "deal": {}})),
            )
            .await
            .unwrap();
    }
    let values = |fx: &Fx| {
        let cx = fx.cx(member(1));
        let service = fx.service.clone();
        async move {
            let mut out = Vec::new();
            for key in ["D-1", "D-2", "D-3"] {
                out.push(service.deal(&cx, key).await.unwrap().value_cents);
            }
            out
        }
    };
    let before = values(&fx).await;
    assert_eq!(before, [None, None, None]);
    // An admin saves a rule with a priceless offer: no deal has a price, so nothing moves.
    fx.service
        .update_pipeline(&fx.cx(admin(9)), "sales", cmd(rule(team_offer())), None)
        .await
        .unwrap();
    assert_eq!(values(&fx).await, before);
}

fn thread_actor() -> Actor {
    agent(1, AgentKind::Thread, true).0
}

async fn deal_view(fx: &Fx, proposer: Actor, changes: Value) -> ProposalView {
    let d = fx.service.deal(&fx.cx(member(1)), "D-1").await.unwrap();
    ProposalView {
        id: ProposalId::new(),
        key: "PC-1".parse().unwrap(),
        kind: "crm.field".into(),
        class: ProposalClass::EntityPatch,
        state: ProposalState::Pending,
        target: Some(Target {
            reference: "D-1".parse().unwrap(),
            id: d.id.as_uuid(),
        }),
        base_version: Some(d.version),
        payload: json!({"changes": changes, "base_version": d.version}),
        edits: None,
        validated: None,
        applied: None,
        created_by: proposer.user_id(),
        proposer,
    }
}

fn field_handler(fx: &Fx) -> Arc<dyn ApplyHandler> {
    wrapt_crm::apply_handlers(&fx.late)
        .into_iter()
        .find(|h| h.kind() == "crm.field")
        .unwrap()
}

#[tokio::test]
async fn an_agent_setting_a_price_or_quantity_is_always_held_for_review() {
    let fx = with_offer().await;
    let h = field_handler(&fx);
    let cx = fx.cx(member(1));
    // A thread agent with a direct grant: the price and the quantity are held, other fields are not.
    for changes in [
        json!({"price_id": "price_team"}),
        json!({"quantity": 5}),
        json!({"price_id": null, "source": "web"}),
        json!({"value_cents": 12345}),
    ] {
        let v = deal_view(&fx, thread_actor(), changes).await;
        let validated = h.validate(&cx, &v, None).await.unwrap();
        assert_eq!(validated.policy_floor, Some(PolicyFloor::Review));
    }
    let v = deal_view(&fx, thread_actor(), json!({"source": "web"})).await;
    assert_eq!(h.validate(&cx, &v, None).await.unwrap().policy_floor, None);
    // The current value is shown for the diff.
    let v = deal_view(
        &fx,
        thread_actor(),
        json!({"price_id": "price_team", "quantity": 5}),
    )
    .await;
    let validated = h.validate(&cx, &v, None).await.unwrap();
    assert_eq!(validated.current["price_id"], Value::Null);
    assert_eq!(validated.current["quantity"], Value::Null);
    // A person's own proposal carries no floor.
    let v = deal_view(
        &fx,
        Actor::User {
            user_id: crate::support::user(1),
        },
        json!({"quantity": 5}),
    )
    .await;
    assert_eq!(h.validate(&cx, &v, None).await.unwrap().policy_floor, None);
}

#[tokio::test]
async fn an_approved_price_proposal_applies_and_reverts_through_the_inverse() {
    let fx = with_offer().await;
    let h = field_handler(&fx);
    let reviewer = fx.cx(member(1));
    let v = deal_view(
        &fx,
        thread_actor(),
        json!({"price_id": "price_team", "quantity": 10}),
    )
    .await;
    let applied = h
        .apply(
            &reviewer,
            &ApplyCall {
                view: &v,
                edits: None,
                attempt: Attempt(1),
            },
        )
        .await
        .unwrap();
    let d = fx.service.deal(&reviewer, "D-1").await.unwrap();
    assert_eq!(
        (
            d.price.as_ref().map(|p| p.price_id.as_str()),
            d.quantity,
            d.value_cents
        ),
        (Some("price_team"), Some(10), Some(50_000))
    );
    // The inverse records what the fields held before, for the revert.
    assert_eq!(applied.inverse["fields"]["price_id"], Value::Null);
    assert_eq!(applied.inverse["fields"]["quantity"], Value::Null);
    // The agent that proposed is recorded as the source of both fields.
    let sources: i64 = fx
        .scalar("SELECT count(*) FROM crm.field_source WHERE field_key IN ('price_id', 'quantity')")
        .await;
    assert_eq!(sources, 2);
}

#[tokio::test]
async fn reopening_recomputes_under_the_current_rule_and_an_override_keeps_its_value() {
    let fx = with_offer().await;
    let cx = fx.cx(member(1));
    patch(&fx, "D-1", json!({"price_id": "price_team"}))
        .await
        .unwrap();
    // 85 seats: $4,250. Close it won, then the company grows to 100.
    fx.service
        .close_deal(&cx, "D-1", cmd(json!({"outcome": "won"})), None)
        .await
        .unwrap();
    fx.service
        .update_company(&cx, "C-1", cmd(json!({"custom": {"seats": 100}})), None)
        .await
        .unwrap();
    // A closed deal keeps the value it closed with.
    assert_eq!(
        fx.service.deal(&cx, "D-1").await.unwrap().value_cents,
        Some(425_000)
    );
    let reopened = fx
        .service
        .reopen_deal(&cx, "D-1", cmd(json!({"stage": "demo"})), None)
        .await
        .unwrap();
    assert_eq!(reopened.value_cents, Some(500_000));
    // An override keeps its value across close and reopen.
    patch(&fx, "D-1", json!({"value_cents": 123_000}))
        .await
        .unwrap();
    fx.service
        .close_deal(&cx, "D-1", cmd(json!({"outcome": "lost"})), None)
        .await
        .unwrap();
    let reopened = fx
        .service
        .reopen_deal(&cx, "D-1", cmd(json!({"stage": "demo"})), None)
        .await
        .unwrap();
    assert_eq!(reopened.value_cents, Some(123_000));
    assert!(reopened.value_overridden);
}

#[tokio::test]
async fn when_the_catalog_is_unavailable_only_picking_fails() {
    let fx = with_offer().await;
    let cx = fx.cx(member(1));
    fx.catalog.set_down(true);
    let e = patch(&fx, "D-1", json!({"price_id": "price_team"}))
        .await
        .unwrap_err();
    assert_eq!(e, CrmError::Unavailable);
    // Board, deal reads and totals never call the catalog.
    let reads = fx.catalog.reads();
    let board = fx.service.board(&cx, "sales", None, None).await.unwrap();
    assert_eq!(board.stages[0].cards.len(), 1);
    assert_eq!(board.stages[0].value_cents, 0);
    assert!(fx.service.deal(&cx, "D-1").await.is_ok());
    // A change that picks no price works too.
    assert!(patch(&fx, "D-1", json!({"quantity": 3})).await.is_ok());
    assert_eq!(fx.catalog.reads(), reads);
    // And the pick works again once the catalog is back.
    fx.catalog.set_down(false);
    assert!(
        patch(&fx, "D-1", json!({"price_id": "price_team"}))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_pick_and_a_price_refresh_cannot_interleave_to_leave_a_stale_snapshot() {
    let fx = Arc::new(with_offer().await);
    // The pick reads price A (unit $50) from the catalog and is parked before it saves.
    let (reached, release) = fx.catalog.park_next_read();
    let pick = {
        let fx = fx.clone();
        tokio::spawn(async move { patch(&fx, "D-1", json!({"price_id": "price_team"})).await })
    };
    reached.notified().await;
    // Meanwhile the price changes to $60 and Revenue announces it. Only the `crm.prices` consumer
    // runs: it must wait for the pick's price lock instead of finishing first.
    fx.catalog
        .put(per_unit_price("price_team", "prod_team", 6000, "month"));
    fx.price_changed("price_team", PriceChange::Updated).await;
    let system = fx.system_cx();
    let publisher = fx.events.publisher(fx.test.db().clone(), system.clone());
    while publisher.publish_batch().await.unwrap().published > 0 {}
    let runner = fx
        .events
        .consumer_runner("crm.prices", fx.test.db().clone(), system)
        .unwrap();
    let consumer = tokio::spawn(async move { runner.run_once().await });
    // The consumer is parked on the lock the pick holds (an advisory lock nobody granted it
    // yet), not finished.
    let mut waiting = 0_i64;
    for _ in 0..100 {
        waiting = fx
            .scalar("SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted")
            .await;
        if waiting > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(
        waiting, 1,
        "the refresh must wait for the pick's price lock"
    );
    assert!(!consumer.is_finished());
    release.notify_one();
    let picked = pick.await.unwrap().unwrap();
    // The pick saved what it read ($50), and the refresh then replaced it with $60.
    assert_eq!(picked.value_cents, Some(425_000));
    let outcome = consumer.await.unwrap().unwrap();
    assert_eq!(outcome.handled, 1);
    let d = fx.service.deal(&fx.cx(member(1)), "D-1").await.unwrap();
    assert_eq!(d.value_cents, Some(510_000));
    let hash: String = fx.scalar("SELECT snapshot_hash FROM crm.deal_price").await;
    assert_eq!(hash, "price_team:6000:month:active");
}

#[tokio::test]
async fn agents_cannot_pick_through_the_service_without_the_gate() {
    let fx = with_offer().await;
    let (actor, principal) = agent(1, AgentKind::Thread, true);
    let cx = Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap();
    // Without an expected version an agent write is refused outright.
    let e = fx
        .service
        .update_deal(&cx, "D-1", cmd(json!({"price_id": "price_team"})), None)
        .await
        .unwrap_err();
    assert_eq!(e, CrmError::PreconditionRequired);
}

#[tokio::test]
async fn a_one_time_amount_proposal_applies_and_reverts_with_its_amount_and_override() {
    let fx = with_offer().await;
    fx.catalog
        .put(one_time_price("price_setup", "prod_team", 250_000));
    let mut on = rule(team_offer());
    on["pricing"]["include_one_time"] = json!(true);
    fx.service
        .update_pipeline(&fx.cx(admin(9)), "sales", cmd(on), None)
        .await
        .unwrap();
    patch(
        &fx,
        "D-1",
        json!({"price_id": "price_setup", "quantity": 1}),
    )
    .await
    .unwrap();
    // The override: $2,500 becomes a hand-set $3,000.
    patch(&fx, "D-1", json!({"value_cents": 300_000}))
        .await
        .unwrap();
    let h = field_handler(&fx);
    let cx = fx.cx(member(1));
    let mut v = deal_view(&fx, thread_actor(), json!({"value_cents": 350_000})).await;
    // The diff and the validation show the amount the deal has, not an empty monthly value.
    let validated = h.validate(&cx, &v, None).await.unwrap();
    assert_eq!(validated.current["value_cents"], json!(300_000));
    let applied = h
        .apply(
            &cx,
            &ApplyCall {
                view: &v,
                edits: None,
                attempt: Attempt(1),
            },
        )
        .await
        .unwrap();
    let d = fx.service.deal(&cx, "D-1").await.unwrap();
    assert_eq!(
        (d.value_cents, d.value_one_time_cents),
        (None, Some(350_000))
    );
    assert_eq!(applied.inverse["fields"]["value_cents"], json!(300_000));
    v.applied = Some(applied.clone());
    v.state = ProposalState::Applied;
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
    let d = fx.service.deal(&cx, "D-1").await.unwrap();
    assert_eq!(
        (d.value_cents, d.value_one_time_cents),
        (None, Some(300_000))
    );
    assert!(d.value_overridden);
}

fn plan_offer(one_unit: bool) -> Value {
    json!([
        {"product_id": "prod_team", "price_id": null, "quantity_one": false},
        {"product_id": "prod_plan", "price_id": null, "quantity_one": one_unit},
    ])
}

#[tokio::test]
async fn a_plan_counts_one_unit_even_when_the_deal_has_a_typed_quantity() {
    let fx = with_offer().await;
    fx.catalog
        .put(per_unit_price("price_plan", "prod_plan", 10_000, "month"));
    fx.service
        .update_pipeline(&fx.cx(admin(9)), "sales", cmd(rule(plan_offer(true))), None)
        .await
        .unwrap();
    let d = patch(
        &fx,
        "D-1",
        json!({"price_id": "price_team", "quantity": 20}),
    )
    .await
    .unwrap();
    assert_eq!(d.value_cents, Some(100_000));
    // Switching to the $100 plan gives $100, not 20 times it.
    let d = patch(&fx, "D-1", json!({"price_id": "price_plan"}))
        .await
        .unwrap();
    assert_eq!(d.value_cents, Some(10_000));
    // And a typed quantity on the plan changes nothing either.
    let d = patch(&fx, "D-1", json!({"quantity": 7})).await.unwrap();
    assert_eq!(d.value_cents, Some(10_000));
}

#[tokio::test]
async fn changing_the_offers_quantity_basis_moves_the_preview_and_the_open_deals() {
    let fx = with_offer().await;
    fx.catalog
        .put(per_unit_price("price_plan", "prod_plan", 10_000, "month"));
    let admin_cx = fx.cx(admin(9));
    fx.service
        .update_pipeline(&admin_cx, "sales", cmd(rule(plan_offer(false))), None)
        .await
        .unwrap();
    // Counted by seats: 85 x $100.
    let d = patch(&fx, "D-1", json!({"price_id": "price_plan"}))
        .await
        .unwrap();
    assert_eq!(d.value_cents, Some(850_000));
    // The preview of the draft that makes the plan a one-unit price sees the new basis.
    let preview = fx
        .service
        .preview_pricing(
            &admin_cx,
            "sales",
            cmd(rule(plan_offer(true))["pricing"].clone()),
        )
        .await
        .unwrap();
    assert_eq!((preview.changed, preview.new_total_cents), (1, 10_000));
    // Saving it recomputes the existing deal.
    fx.service
        .update_pipeline(&admin_cx, "sales", cmd(rule(plan_offer(true))), None)
        .await
        .unwrap();
    assert_eq!(
        fx.service.deal(&admin_cx, "D-1").await.unwrap().value_cents,
        Some(10_000)
    );
    // And back again.
    fx.service
        .update_pipeline(&admin_cx, "sales", cmd(rule(plan_offer(false))), None)
        .await
        .unwrap();
    assert_eq!(
        fx.service.deal(&admin_cx, "D-1").await.unwrap().value_cents,
        Some(850_000)
    );
}

#[tokio::test]
async fn an_evaluation_failure_in_a_user_write_is_a_422_and_changes_nothing() {
    let fx = with_offer().await;
    let cx = fx.cx(member(1));
    // A priced deal whose snapshot overflows at the counted size: the pick is refused whole.
    fx.catalog.put(per_unit_price(
        "price_big",
        "prod_team",
        9_000_000_000_000,
        "month",
    ));
    fx.service
        .update_company(
            &cx,
            "C-1",
            cmd(json!({"custom": {"seats": 2_000_000}})),
            None,
        )
        .await
        .unwrap();
    let e = patch(&fx, "D-1", json!({"price_id": "price_big"}))
        .await
        .unwrap_err();
    assert!(matches!(e, CrmError::Invalid(_)), "{e:?}");
    let d = fx.service.deal(&cx, "D-1").await.unwrap();
    assert!(d.price.is_none());
    let snapshots: i64 = fx.scalar("SELECT count(*) FROM crm.deal_price").await;
    assert_eq!(snapshots, 0);
    // A quantity edit on a deal that is already on the big price fails the same way.
    patch(&fx, "D-1", json!({"price_id": "price_team"}))
        .await
        .unwrap();
    let valued = fx.service.deal(&cx, "D-1").await.unwrap().value_cents;
    let e = fx
        .service
        .update_company(
            &cx,
            "C-1",
            cmd(json!({"custom": {"seats": 9_000_000_000_000_000_i64}})),
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(e, CrmError::Invalid(_)), "{e:?}");
    assert_eq!(
        fx.service.deal(&cx, "D-1").await.unwrap().value_cents,
        valued
    );
}
