//! The pricing rule on the pipeline (ADR-0111, CP1 T5): the replacement object, its validation,
//! the recompute it triggers, the manual round trip, the preview and `:linkDeals`.

use serde_json::{Value, json};
use sqlx::Row;
use wrapt_core::Ctx;
use wrapt_core::actor::AgentKind;
use wrapt_crm_api::{CrmError, Deal, Pipeline};

use crate::pricing_deals::{rule, team_offer};
use crate::support::{Fx, admin, agent, cmd, member, one_time_price, per_unit_price};

async fn save(fx: &Fx, pricing: &Value) -> Result<Pipeline, CrmError> {
    fx.service
        .update_pipeline(&fx.cx(admin(9)), "sales", cmd(pricing.clone()), None)
        .await
}

fn codes(e: CrmError) -> Vec<String> {
    match e {
        CrmError::Invalid(errors) => errors.into_iter().map(|e| e.code).collect(),
        other => panic!("expected field errors, got {other:?}"),
    }
}

/// `n` companies with an open deal each: seats and org size from `sizes`. Each deal with a
/// seat count then holds `seats x $80`, as a deal stored by the retired per-unit rate does
/// (CP3c: nothing computes that value any more, so the rows are stored as before).
async fn deals(fx: &Fx, sizes: &[(i64, Option<i64>)]) {
    for (i, (seats, org)) in sizes.iter().enumerate() {
        fx.service
            .create_company(
                &fx.cx(member(1)),
                cmd(json!({
                    "name": format!("Company {i}"),
                    "custom": {"seats": seats, "org_size": org},
                    "deal": {},
                })),
            )
            .await
            .unwrap();
        sqlx::query("UPDATE crm.deal SET value_cents = $1 WHERE number = $2")
            .bind(seats * 8000)
            .bind(i64::try_from(i + 1).unwrap())
            .execute(fx.test.admin())
            .await
            .unwrap();
    }
}

async fn deal(fx: &Fx, key: &str) -> Deal {
    fx.service.deal(&fx.cx(member(1)), key).await.unwrap()
}

/// A deal's value read straight from the table, whatever its visibility.
async fn deal_value(fx: &Fx, number: i64) -> Option<i64> {
    sqlx::query_scalar("SELECT value_cents FROM crm.deal WHERE number = $1")
        .bind(number)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn stripe_fx() -> Fx {
    let fx = Fx::new().await;
    fx.catalog
        .put(per_unit_price("price_team", "prod_team", 5000, "month"));
    fx.catalog
        .put(one_time_price("price_setup", "prod_team", 250_000));
    fx
}

#[tokio::test]
async fn a_rule_is_saved_whole_by_an_admin_and_read_back_on_the_pipeline() {
    let fx = stripe_fx().await;
    // Before any rule, the pipeline reads as Stripe-capable with an empty offer and the legacy field.
    let p = fx
        .service
        .pipeline(&fx.cx(member(1)), "sales")
        .await
        .unwrap();
    assert!(p.pricing.offer.is_empty());
    assert_eq!(p.pricing.unit_label_plural, "seats");
    assert_eq!(p.pricing.stage_probabilities["inbound"], 10);
    assert_eq!(p.pricing.stage_probabilities["pilot"], 80);
    // A member and an agent may not save a rule.
    let body = rule(team_offer());
    let e = fx
        .service
        .update_pipeline(&fx.cx(member(1)), "sales", cmd(body.clone()), None)
        .await
        .unwrap_err();
    assert_eq!(e, CrmError::Forbidden);
    let (actor, principal) = agent(1, AgentKind::Thread, true);
    let acx = Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap();
    let e = fx
        .service
        .update_pipeline(&acx, "sales", cmd(body.clone()), Some(p.version))
        .await
        .unwrap_err();
    assert_eq!(e, CrmError::Forbidden);
    let mut full = body;
    full["pricing"]["include_one_time"] = json!(true);
    full["pricing"]["unit_label"] = json!("licence");
    full["pricing"]["unit_label_plural"] = json!("licences");
    full["pricing"]["stage_probabilities"] = json!({"inbound": 5, "demo": 60});
    let saved = save(&fx, &full).await.unwrap();
    assert_eq!(saved.version, p.version.next().unwrap());
    assert_eq!(saved.pricing.unit_label_plural, "licences");
    assert!(saved.pricing.include_one_time);
    assert_eq!(saved.pricing.offer.len(), 1);
    assert_eq!(saved.pricing.stage_probabilities["inbound"], 5);
    // A stage left out keeps its value.
    assert_eq!(saved.pricing.stage_probabilities["contacted"], 35);
    assert_eq!(saved.pricing.stage_probabilities["demo"], 60);
    // The stored mode is `stripe` only once a rule was saved.
    let mode: String = fx.scalar("SELECT value_mode FROM crm.pipeline").await;
    assert_eq!(mode, "stripe");
    // The audit entry carries the rule before and after.
    let row = sqlx::query(
        "SELECT details FROM audit.entry WHERE action = 'crm.pipeline_updated' ORDER BY occurred_at DESC, id DESC LIMIT 1",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    let details: Value = row.get("details");
    assert_eq!(details["pricing"]["old"]["unit_label"], "seat");
    assert_eq!(details["pricing"]["new"]["unit_label"], "licence");
    assert_eq!(
        details["pricing"]["new"]["offer"][0]["product_id"],
        "prod_team"
    );
    // A stale If-Match is refused.
    let e = fx
        .service
        .update_pipeline(
            &fx.cx(admin(9)),
            "sales",
            cmd(rule(team_offer())),
            Some(p.version),
        )
        .await
        .unwrap_err();
    assert!(matches!(e, CrmError::VersionConflict { .. }));
}

#[tokio::test]
async fn an_invalid_rule_is_refused_with_pricing_invalid_and_writes_nothing() {
    let fx = stripe_fx().await;
    deals(&fx, &[(10, Some(20))]).await;
    let before = fx
        .service
        .pipeline(&fx.cx(member(1)), "sales")
        .await
        .unwrap();
    let updates = fx.events("crm.deal.updated").await.len();
    let mut cases: Vec<Value> = Vec::new();
    for edit in [
        |r: &mut Value| r["pricing"]["offer"] = json!([]),
        |r: &mut Value| r["pricing"]["unit_label"] = json!("  "),
        |r: &mut Value| {
            r["pricing"]["counted_field"] = json!({"entity": "company", "key": "nope"});
        },
        |r: &mut Value| {
            r["pricing"]["counted_field"] = json!({"entity": "company", "key": "use_cases"});
        },
        |r: &mut Value| r["pricing"]["stage_probabilities"] = json!({"demo": 101}),
        |r: &mut Value| r["pricing"]["stage_probabilities"] = json!({"won": 50}),
        |r: &mut Value| {
            r["pricing"]["offer"] = json!([
                {"product_id": "prod_team"},
                {"product_id": "prod_team"},
            ]);
        },
    ] {
        let mut r = rule(team_offer());
        edit(&mut r);
        cases.push(r);
    }
    for body in cases {
        // Even with a changed counted field that would recompute deals, nothing is written.
        let e = save(&fx, &body).await.unwrap_err();
        assert!(
            codes(e).iter().all(|c| c == "crm.pricing_invalid"),
            "{body}"
        );
    }
    let after = fx
        .service
        .pipeline(&fx.cx(member(1)), "sales")
        .await
        .unwrap();
    assert_eq!(after, before);
    assert_eq!(fx.events("crm.deal.updated").await.len(), updates);
    let offers: i64 = fx.scalar("SELECT count(*) FROM crm.pipeline_offer").await;
    assert_eq!(offers, 0);
}

#[tokio::test]
async fn a_rule_change_recomputes_open_unoverridden_deals_in_the_transaction_and_emits_for_changes_only()
 {
    let fx = stripe_fx().await;
    // D-1 priced (85 seats, 200 org), D-2 legacy (10, 20), D-3 overridden, D-4 closed, D-5 unchanged (5, 5).
    deals(
        &fx,
        &[
            (85, Some(200)),
            (10, Some(20)),
            (50, Some(60)),
            (30, Some(40)),
            (5, Some(5)),
        ],
    )
    .await;
    save(&fx, &rule(team_offer())).await.unwrap();
    let cx = fx.cx(member(1));
    fx.service
        .update_deal(&cx, "D-1", cmd(json!({"price_id": "price_team"})), None)
        .await
        .unwrap();
    fx.service
        .update_deal(&cx, "D-3", cmd(json!({"value_cents": 77_700})), None)
        .await
        .unwrap();
    fx.service
        .close_deal(&cx, "D-4", cmd(json!({"outcome": "won"})), None)
        .await
        .unwrap();
    assert_eq!(deal(&fx, "D-1").await.value_cents, Some(425_000));
    assert_eq!(deal(&fx, "D-2").await.value_cents, Some(80_000));
    let updates = fx.events("crm.deal.updated").await.len();
    // The counted field becomes org size.
    let mut by_org = rule(team_offer());
    by_org["pricing"]["counted_field"] = json!({"entity": "company", "key": "org_size"});
    let saved = save(&fx, &by_org).await.unwrap();
    assert_eq!(deal(&fx, "D-1").await.value_cents, Some(1_000_000));
    // CP3c: deals with no price hold their stored value and are not recomputed.
    assert_eq!(deal(&fx, "D-2").await.value_cents, Some(80_000));
    assert_eq!(deal(&fx, "D-5").await.value_cents, Some(40_000));
    // The overridden deal and the closed one are untouched.
    assert_eq!(deal(&fx, "D-3").await.value_cents, Some(77_700));
    assert_eq!(deal(&fx, "D-4").await.value_cents, Some(240_000));
    // One deal changed: one event, in the same change as the new rule.
    let events = fx.events("crm.deal.updated").await;
    assert_eq!(events.len(), updates + 1);
    let keys: Vec<String> = events[updates..]
        .iter()
        .map(|e| e.get::<String, _>("subject_ref"))
        .collect();
    assert_eq!(keys, ["D-1"]);
    assert_eq!(saved.pricing.counted_field.unwrap().key, "org_size");
}

#[tokio::test]
async fn switching_to_manual_freezes_values_and_back_keeps_typed_amounts_as_overrides_of_the_same_kind()
 {
    let fx = stripe_fx().await;
    deals(&fx, &[(85, Some(200)), (10, Some(20)), (6, Some(6))]).await;
    // D-4 has no size, so no value.
    fx.service
        .create_company(
            &fx.cx(member(1)),
            cmd(json!({"name": "Company 3", "deal": {}})),
        )
        .await
        .unwrap();
    let mut on = rule(team_offer());
    on["pricing"]["include_one_time"] = json!(true);
    save(&fx, &on).await.unwrap();
    let cx = fx.cx(member(1));
    // D-1: a monthly price; D-2: a one-time price; D-3: no price (the legacy value); D-4: no value.
    fx.service
        .update_deal(&cx, "D-1", cmd(json!({"price_id": "price_team"})), None)
        .await
        .unwrap();
    fx.service
        .update_deal(
            &cx,
            "D-2",
            cmd(json!({"price_id": "price_setup", "quantity": 1})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(deal(&fx, "D-2").await.value_one_time_cents, Some(250_000));
    // Manual: values freeze, nothing recomputes even when the company grows.
    let mut manual = on.clone();
    manual["pricing"]["mode"] = json!("manual");
    save(&fx, &manual).await.unwrap();
    fx.service
        .update_company(&cx, "C-1", cmd(json!({"custom": {"seats": 100}})), None)
        .await
        .unwrap();
    fx.service
        .update_company(&cx, "C-4", cmd(json!({"custom": {"seats": 9}})), None)
        .await
        .unwrap();
    let d1 = deal(&fx, "D-1").await;
    assert_eq!(
        (d1.value_cents, d1.value_one_time_cents),
        (Some(425_000), None)
    );
    let d2 = deal(&fx, "D-2").await;
    assert_eq!(
        (d2.value_cents, d2.value_one_time_cents),
        (None, Some(250_000))
    );
    assert_eq!(deal(&fx, "D-4").await.value_cents, None);
    // In manual mode an amount is typed: a one-time price keeps its kind.
    let typed = fx
        .service
        .update_deal(&cx, "D-2", cmd(json!({"value_cents": 300_000})), None)
        .await
        .unwrap();
    assert_eq!(
        (typed.value_cents, typed.value_one_time_cents),
        (None, Some(300_000))
    );
    // Back to Stripe: every amount is kept, as an override of the same kind.
    save(&fx, &on).await.unwrap();
    let d1 = deal(&fx, "D-1").await;
    assert_eq!(
        (d1.value_cents, d1.value_one_time_cents, d1.value_overridden),
        (Some(425_000), None, true)
    );
    let d2 = deal(&fx, "D-2").await;
    assert_eq!(
        (d2.value_cents, d2.value_one_time_cents, d2.value_overridden),
        (None, Some(300_000), true)
    );
    // A legacy value was frozen too, so it is kept as well (6 seats on the legacy $80).
    let d3 = deal(&fx, "D-3").await;
    assert_eq!((d3.value_cents, d3.value_overridden), (Some(48_000), false));
    // A deal with no value at all stays without one (CP3c: no price, nothing to compute).
    let d4 = deal(&fx, "D-4").await;
    assert_eq!((d4.value_cents, d4.value_is_manual), (None, false));
    // And "Reset to computed" works on a kept amount.
    let reset = fx
        .service
        .update_deal(&cx, "D-1", cmd(json!({"value_cents": null})), None)
        .await
        .unwrap();
    assert_eq!(
        (reset.value_cents, reset.value_overridden),
        (Some(500_000), false)
    );
}

#[tokio::test]
async fn the_preview_counts_what_saving_changes_for_the_deals_the_caller_can_read_and_writes_nothing()
 {
    let fx = stripe_fx().await;
    deals(
        &fx,
        &[
            (85, Some(200)),
            (10, Some(20)),
            (50, Some(60)),
            (5, Some(5)),
            (7, Some(70)),
        ],
    )
    .await;
    save(&fx, &rule(team_offer())).await.unwrap();
    let cx = fx.cx(member(1));
    fx.service
        .update_deal(&cx, "D-1", cmd(json!({"price_id": "price_team"})), None)
        .await
        .unwrap();
    fx.service
        .update_deal(&cx, "D-3", cmd(json!({"value_cents": 77_700})), None)
        .await
        .unwrap();
    let mut by_org = rule(team_offer());
    by_org["pricing"]["counted_field"] = json!({"entity": "company", "key": "org_size"});
    by_org["pricing"]["stage_probabilities"] = json!({"inbound": 50});
    let boss = fx.cx(admin(9));
    let rule_of = |v: &Value| -> wrapt_crm_api::PricingRule { cmd(v["pricing"].clone()) };
    let before_events = fx.events("crm.deal.updated").await.len();
    let preview = fx
        .service
        .preview_pricing(&boss, "sales", rule_of(&by_org))
        .await
        .unwrap();
    // Only D-1 (priced) changes; D-3 is overridden; the deals with no price keep their value.
    assert_eq!(
        (preview.open, preview.changed, preview.kept, preview.gone),
        (5, 1, 1, 0)
    );
    assert_eq!(
        preview.old_total_cents,
        425_000 + 80_000 + 77_700 + 40_000 + 56_000
    );
    assert_eq!(
        preview.new_total_cents,
        1_000_000 + 80_000 + 77_700 + 40_000 + 56_000
    );
    // Weighted: every deal sits in Inbound (10 percent before, 50 after).
    assert_eq!(
        preview.old_weighted_cents,
        (preview.old_total_cents + 5) / 10
    );
    assert_eq!(preview.new_weighted_cents, preview.new_total_cents / 2);
    // It wrote nothing.
    assert_eq!(fx.events("crm.deal.updated").await.len(), before_events);
    assert_eq!(deal(&fx, "D-1").await.value_cents, Some(425_000));
    // The same counts as saving: one deal changes.
    let saved_before = fx.events("crm.deal.updated").await.len();
    save(&fx, &by_org).await.unwrap();
    assert_eq!(fx.events("crm.deal.updated").await.len() - saved_before, 1);
    // A deal the caller cannot read changes none of the counts, though saving recomputes it.
    fx.service
        .update_pipeline(&boss, "sales", cmd(rule(team_offer())), None)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE crm.deal SET visibility = 'restricted', acl_principals = '{}' WHERE number = 5",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let hidden = fx
        .service
        .preview_pricing(&boss, "sales", rule_of(&by_org))
        .await
        .unwrap();
    assert_eq!((hidden.open, hidden.changed, hidden.kept), (4, 1, 1));
    assert_eq!(hidden.old_total_cents, 425_000 + 80_000 + 77_700 + 40_000);
    // Saving leaves the hidden deal (no price) as it was.
    save(&fx, &by_org).await.unwrap();
    assert_eq!(deal_value(&fx, 5).await, Some(56_000));
    // A member may not preview.
    let e = fx
        .service
        .preview_pricing(&fx.cx(member(1)), "sales", rule_of(&by_org))
        .await
        .unwrap_err();
    assert_eq!(e, CrmError::Forbidden);
}

#[tokio::test]
async fn link_deals_links_only_deals_whose_value_the_price_gives_exactly_and_changes_no_value() {
    let fx = stripe_fx().await;
    // The legacy rule is $80 a seat; price_dev gives the same, price_team does not.
    fx.catalog
        .put(per_unit_price("price_dev", "prod_team", 8000, "month"));
    deals(
        &fx,
        &[(60, Some(1)), (7, Some(1)), (30, Some(1)), (9, Some(1))],
    )
    .await;
    // D-5 has no size.
    fx.service
        .create_company(
            &fx.cx(member(1)),
            cmd(json!({"name": "Company 4", "deal": {}})),
        )
        .await
        .unwrap();
    save(&fx, &rule(team_offer())).await.unwrap();
    let cx = fx.cx(member(1));
    let boss = fx.cx(admin(9));
    // D-2 has a typed quantity that differs from its company count; D-3 is overridden; D-4 is
    // closed; D-5 has no size.
    fx.service
        .update_deal(
            &cx,
            "D-2",
            cmd(json!({"quantity": 8, "value_cents": 64_000})),
            None,
        )
        .await
        .unwrap();
    fx.service
        .update_deal(&cx, "D-3", cmd(json!({"value_cents": 240_000})), None)
        .await
        .unwrap();
    fx.service
        .close_deal(&cx, "D-4", cmd(json!({"outcome": "won"})), None)
        .await
        .unwrap();
    let updates = fx.events("crm.deal.updated").await.len();
    let values: Vec<Option<i64>> = {
        let mut v = Vec::new();
        for k in ["D-1", "D-2", "D-3", "D-4", "D-5"] {
            v.push(deal(&fx, k).await.value_cents);
        }
        v
    };
    let keys = ["D-1", "D-2", "D-3", "D-4", "D-5", "D-9"];
    let dry = fx
        .service
        .link_deals(
            &boss,
            "sales",
            cmd(json!({"price_id": "price_dev", "deals": keys, "dry_run": true})),
        )
        .await
        .unwrap();
    assert_eq!(dry.linked, ["D-1", "D-2", "D-3", "D-4"]);
    let none: i64 = fx.scalar("SELECT count(*) FROM crm.deal_price").await;
    assert_eq!(none, 0);
    let out = fx
        .service
        .link_deals(
            &boss,
            "sales",
            cmd(json!({"price_id": "price_dev", "deals": keys})),
        )
        .await
        .unwrap();
    assert_eq!(out.linked, ["D-1", "D-2", "D-3", "D-4"]);
    let skipped: Vec<(&str, &str)> = out
        .skipped
        .iter()
        .map(|s| (s.deal.as_str(), s.reason.as_str()))
        .collect();
    assert_eq!(skipped, [("D-5", "no_quantity"), ("D-9", "not_found")]);
    // The snapshot is recorded, no value moved, and the overridden and closed deals are linked too.
    let after: Vec<Option<i64>> = {
        let mut v = Vec::new();
        for k in ["D-1", "D-2", "D-3", "D-4", "D-5"] {
            v.push(deal(&fx, k).await.value_cents);
        }
        v
    };
    assert_eq!(after, values);
    assert_eq!(deal(&fx, "D-2").await.price.unwrap().price_id, "price_dev");
    assert!(deal(&fx, "D-3").await.value_overridden);
    // The update events say a price was linked, never a value.
    let events = fx.events("crm.deal.updated").await;
    assert_eq!(events.len(), updates + 4);
    for e in &events[updates..] {
        let payload: Value = e.get("payload");
        assert!(payload["changes"].get("value_cents").is_none());
        assert!(payload["changes"]["price_id"]["to"] == "price_dev");
    }
    // A price that is not the same value is left alone; linking again is "already priced".
    let again = fx
        .service
        .link_deals(
            &boss,
            "sales",
            cmd(json!({"price_id": "price_dev", "deals": ["D-1"]})),
        )
        .await
        .unwrap();
    assert_eq!(again.skipped[0].reason, "already_priced");
    // The audit entry exists, the price must be offered, members and agents are refused.
    let audited: i64 = fx
        .scalar("SELECT count(*) FROM audit.entry WHERE action = 'crm.deals_linked'")
        .await;
    assert_eq!(audited, 2);
    fx.catalog
        .put(per_unit_price("price_x", "prod_other", 8000, "month"));
    let e = fx
        .service
        .link_deals(
            &boss,
            "sales",
            cmd(json!({"price_id": "price_x", "deals": ["D-5"]})),
        )
        .await
        .unwrap_err();
    assert_eq!(codes(e), ["crm.price_not_offered"]);
    let e = fx
        .service
        .link_deals(
            &cx,
            "sales",
            cmd(json!({"price_id": "price_dev", "deals": ["D-5"]})),
        )
        .await
        .unwrap_err();
    assert_eq!(e, CrmError::Forbidden);
    let (actor, principal) = agent(1, AgentKind::Thread, true);
    let acx = Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap();
    let e = fx
        .service
        .link_deals(
            &acx,
            "sales",
            cmd(json!({"price_id": "price_dev", "deals": ["D-5"]})),
        )
        .await
        .unwrap_err();
    assert_eq!(e, CrmError::Forbidden);
}
