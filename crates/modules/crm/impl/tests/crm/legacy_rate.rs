//! CP3c (ADR-0111 "CP3c", ADR-0003 expand/contract): the legacy per-unit rate is gone (release 2
//! dropped `crm.pipeline.unit_price_cents`). A deal with no price has no computed value; its
//! stored value, typed or inherited, is never recomputed or cleared. Needs
//! `WRAPT_TEST_DATABASE_URL`.

use serde_json::{Value, json};
use wrapt_crm_api::{Board, CrmError, Deal};

use crate::pricing_deals::{patch, rule, team_offer, with_offer};
use crate::support::{Fx, admin, cmd, member};

async fn save(fx: &Fx, pricing: Value) -> Result<wrapt_crm_api::Pipeline, CrmError> {
    fx.service
        .update_pipeline(&fx.cx(admin(9)), "sales", cmd(pricing), None)
        .await
}

async fn deal(fx: &Fx, key: &str) -> Deal {
    fx.service.deal(&fx.cx(member(1)), key).await.unwrap()
}

async fn board(fx: &Fx) -> Board {
    fx.service
        .board(&fx.cx(member(1)), "sales", None, None)
        .await
        .unwrap()
}

async fn set_mode(fx: &Fx, mode: &str) {
    sqlx::query("UPDATE crm.pipeline SET value_mode = $1 WHERE slug = 'sales'")
        .bind(mode)
        .execute(fx.test.admin())
        .await
        .unwrap();
}

/// D-1 holds a stored value, no price, not manual: what an unconverted fallback deal looks like.
async fn make_fallback(fx: &Fx, cents: i64) {
    sqlx::query("UPDATE crm.deal SET value_cents = $1, value_is_manual = false WHERE number = 1")
        .bind(cents)
        .execute(fx.test.admin())
        .await
        .unwrap();
}

/// Every deal-touching and pipeline-touching path, once.
async fn battery(fx: &Fx) {
    let cx = fx.cx(member(1));
    board(fx).await;
    deal(fx, "D-1").await;
    fx.service.pipelines(&cx).await.unwrap();
    fx.service.pipeline(&cx, "sales").await.unwrap();
    fx.service
        .update_company(&cx, "C-1", cmd(json!({"custom": {"seats": 90}})), None)
        .await
        .unwrap();
    fx.service
        .create_company(
            &cx,
            cmd(json!({"name": "Larkspur Labs", "custom": {"seats": 7}, "deal": {}})),
        )
        .await
        .unwrap();
    patch(fx, "D-1", json!({"price_id": "price_team"}))
        .await
        .unwrap();
    patch(fx, "D-2", json!({"value_cents": 1005}))
        .await
        .unwrap();
    save(fx, rule(team_offer())).await.unwrap();
    fx.service
        .close_deal(&cx, "D-1", cmd(json!({"outcome": "won"})), None)
        .await
        .unwrap();
    fx.service
        .reopen_deal(&cx, "D-1", cmd(json!({"stage": "demo"})), None)
        .await
        .unwrap();
    patch(fx, "D-1", json!({"value_cents": null}))
        .await
        .unwrap();
    board(fx).await;
}

/// Every deal-touching and pipeline-touching path runs against the schema without the rate.
#[tokio::test]
async fn every_path_runs_without_the_legacy_rate_column() {
    let fx = with_offer().await;
    let column: bool = fx
        .scalar(
            "SELECT EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema = 'crm' \
             AND table_name = 'pipeline' AND column_name = 'unit_price_cents')",
        )
        .await;
    assert!(!column);
    battery(&fx).await;
}

/// T2.2: a new deal with no price has no value, on a `manual` and on a `stripe` pipeline; a
/// typed value or a picked price gives one.
#[tokio::test]
async fn a_deal_with_no_price_has_no_value() {
    for mode in ["manual", "stripe"] {
        let fx = with_offer().await;
        set_mode(&fx, mode).await;
        let cx = fx.cx(member(1));
        let d = fx
            .service
            .create_company(
                &cx,
                cmd(json!({"name": "Larkspur Labs", "custom": {"seats": 7}, "deal": {}})),
            )
            .await
            .unwrap();
        let _ = d;
        let d2 = deal(&fx, "D-2").await;
        assert_eq!(d2.value_cents, None, "{mode}");
        assert_eq!(d2.computed_value_cents, None, "{mode}");
        assert_eq!(d2.billed_cents, None, "{mode}");
        let d1 = deal(&fx, "D-1").await;
        assert_eq!(d1.value_cents, None, "{mode}: the fixture's deal");
        let typed = patch(&fx, "D-2", json!({"value_cents": 1234}))
            .await
            .unwrap();
        assert_eq!(
            (typed.value_cents, typed.value_is_manual),
            (Some(1234), true),
            "{mode}"
        );
        // A manual pipeline takes no price.
        if mode == "stripe" {
            let priced = patch(&fx, "D-1", json!({"price_id": "price_team"}))
                .await
                .unwrap();
            assert_eq!(priced.value_cents, Some(425_000), "{mode}");
        }
    }
}

/// T2.3: a fallback deal keeps its value through a company-size change, a close and reopen, a rule
/// save and a reload.
#[tokio::test]
async fn a_fallback_deal_keeps_its_value_and_is_not_recomputed() {
    let fx = with_offer().await;
    make_fallback(&fx, 510_000).await;
    let cx = fx.cx(member(1));
    fx.service
        .update_company(&cx, "C-1", cmd(json!({"custom": {"seats": 100}})), None)
        .await
        .unwrap();
    assert_eq!(deal(&fx, "D-1").await.value_cents, Some(510_000));
    fx.service
        .close_deal(&cx, "D-1", cmd(json!({"outcome": "lost"})), None)
        .await
        .unwrap();
    let reopened = fx
        .service
        .reopen_deal(&cx, "D-1", cmd(json!({"stage": "demo"})), None)
        .await
        .unwrap();
    assert_eq!(reopened.value_cents, Some(510_000));
    let mut again = rule(team_offer());
    again["pricing"]["include_one_time"] = json!(true);
    save(&fx, again).await.unwrap();
    let d = deal(&fx, "D-1").await;
    assert_eq!((d.value_cents, d.value_is_manual), (Some(510_000), false));
    let b = board(&fx).await;
    let card = b
        .stages
        .iter()
        .flat_map(|s| s.cards.iter())
        .find(|c| c.deal == "D-1")
        .unwrap();
    assert_eq!(card.value_cents, Some(510_000));
    assert_eq!(card.computed_value_cents, None);
    let stored: Option<i64> = fx
        .scalar("SELECT value_cents FROM crm.deal WHERE number = 1")
        .await;
    assert_eq!(stored, Some(510_000));
}

/// T2.4 (D2): clearing the amount of an unpriced typed deal on a Stripe pipeline changes nothing;
/// on a priced deal it restores the price's value; on a manual pipeline it clears.
#[tokio::test]
async fn clearing_an_unpriced_typed_value_is_a_no_op_off_manual() {
    let fx = with_offer().await;
    patch(&fx, "D-1", json!({"value_cents": 1005}))
        .await
        .unwrap();
    let d = patch(&fx, "D-1", json!({"value_cents": null}))
        .await
        .unwrap();
    assert_eq!((d.value_cents, d.value_is_manual), (Some(1005), true));
    let stored = deal(&fx, "D-1").await;
    assert_eq!(
        (stored.value_cents, stored.value_is_manual),
        (Some(1005), true)
    );
    // A priced deal restores its price's value.
    patch(&fx, "D-1", json!({"price_id": "price_team"}))
        .await
        .unwrap();
    patch(&fx, "D-1", json!({"value_cents": 99})).await.unwrap();
    let d = patch(&fx, "D-1", json!({"value_cents": null}))
        .await
        .unwrap();
    assert_eq!((d.value_cents, d.value_is_manual), (Some(425_000), false));
    // A manual pipeline clears.
    let mut manual = rule(team_offer());
    manual["pricing"]["mode"] = json!("manual");
    save(&fx, manual).await.unwrap();
    patch(&fx, "D-1", json!({"value_cents": 777}))
        .await
        .unwrap();
    let d = patch(&fx, "D-1", json!({"value_cents": null}))
        .await
        .unwrap();
    assert_eq!(d.value_cents, None);
}

/// T2.4b (D5): an unpriced deal with a known count keeps its effective quantity on the deal, the
/// board card and the CSV; a manual pipeline's stays empty.
#[tokio::test]
async fn an_unpriced_deal_keeps_its_effective_quantity() {
    let fx = with_offer().await;
    let d = deal(&fx, "D-1").await;
    assert_eq!((d.value_cents, d.effective_quantity), (None, Some(85)));
    let b = board(&fx).await;
    let card = b
        .stages
        .iter()
        .flat_map(|s| s.cards.iter())
        .find(|c| c.deal == "D-1")
        .unwrap();
    assert_eq!(card.effective_quantity, Some(85));
    let csv = fx
        .service
        .export(&fx.cx(member(1)), wrapt_crm_api::ExportEntity::Deals)
        .await
        .unwrap();
    let line = csv.split("\r\n").find(|l| l.starts_with("D-1,")).unwrap();
    assert!(line.contains(",,,85,"), "{line}");
    let mut manual = rule(team_offer());
    manual["pricing"]["mode"] = json!("manual");
    save(&fx, manual).await.unwrap();
    assert_eq!(deal(&fx, "D-1").await.effective_quantity, None);
    let b = board(&fx).await;
    let card = b
        .stages
        .iter()
        .flat_map(|s| s.cards.iter())
        .find(|c| c.deal == "D-1")
        .unwrap();
    assert_eq!(card.effective_quantity, None);
}

// ------------------------------------------------------------------------------- the guard (T3)

/// T3: the start-up guard counts a live, unpriced, non-manual deal with a monthly value on a
/// non-manual pipeline, and nothing else.
#[tokio::test]
async fn the_guard_counts_only_fallback_priced_deals() {
    let fx = with_offer().await;
    let cx = fx.cx(member(1));
    for name in [
        "Larkspur Labs",
        "Quillfeather",
        "Brindle Works",
        "Oakham Data",
    ] {
        fx.service
            .create_company(&cx, cmd(json!({"name": name, "deal": {}})))
            .await
            .unwrap();
    }
    let amounts = wrapt_crm::stored_amounts(fx.deps.clone());
    // Nothing has a stored value yet.
    sqlx::query("UPDATE crm.deal SET value_cents = NULL, value_one_time_cents = NULL")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(amounts.fallback_priced_deals().await.unwrap(), 0);
    // D-1 is the fallback deal; D-2 is typed (manual), D-3 has a price, D-4 is deleted, D-5 has
    // no monthly value (a one-time one only).
    sqlx::raw_sql(
        "UPDATE crm.deal SET value_cents = 5000 WHERE number IN (1, 2, 3, 4); \
         UPDATE crm.deal SET value_is_manual = true WHERE number = 2; \
         UPDATE crm.deal SET deleted_at = now() WHERE number = 4; \
         UPDATE crm.deal SET value_one_time_cents = 900 WHERE number = 5",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    patch(&fx, "D-3", json!({"price_id": "price_team"}))
        .await
        .unwrap();
    assert_eq!(amounts.fallback_priced_deals().await.unwrap(), 1);
    // Setting D-1 manual leaves none.
    patch(&fx, "D-1", json!({"value_cents": 5000}))
        .await
        .unwrap();
    assert_eq!(amounts.fallback_priced_deals().await.unwrap(), 0);
    // A deal on a manual pipeline is never counted.
    make_fallback(&fx, 5000).await;
    assert_eq!(amounts.fallback_priced_deals().await.unwrap(), 1);
    set_mode(&fx, "manual").await;
    assert_eq!(amounts.fallback_priced_deals().await.unwrap(), 0);
}
