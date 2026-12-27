//! The weighted value and the read shape of every surface (ADR-0111, CP1 T7): board columns,
//! cards, the Home summary, company rows, the deal and its summary, the MCP tools and the CSV
//! export all say the same thing about the same deal.

use serde_json::{Value, json};
use wrapt_core::Ctx;
use wrapt_crm::LateCrm;
use wrapt_crm_api::{Board, ExportEntity};
use wrapt_mcp_api::ToolCall;

use crate::pricing_deals::{patch, rule, team_offer, with_offer};
use crate::support::{
    DROP_PER_UNIT, Fx, admin, cmd, member, one_time_price, per_unit_price, restore_legacy_pipeline,
};

/// `with_offer` (D-1, 85 seats, legacy value) plus five more companies:
/// D-1 picks the $50 price: $4,250/mo, inbound 10 %, weighted $425.
/// D-2 typed $10.05/mo: weighted $1.01 (100.5 rounds half up).
/// D-3 a one-time $2,500 setup price, no monthly value.
/// D-4 no value at all.
/// D-5 typed $7.00/mo, closed won; D-6 typed $9.00/mo, closed lost.
pub async fn world() -> Fx {
    let fx = with_offer().await;
    fx.catalog
        .put(one_time_price("price_setup", "prod_setup", 250_000));
    let mut offer = team_offer();
    offer
        .as_array_mut()
        .unwrap()
        .push(json!({"product_id": "prod_setup", "price_id": null, "quantity_one": true}));
    let mut rule = crate::pricing_deals::rule(offer);
    rule["pricing"]["include_one_time"] = json!(true);
    fx.service
        .update_pipeline(&fx.cx(admin(9)), "sales", cmd(rule), None)
        .await
        .unwrap();
    let cx = fx.cx(member(1));
    for name in [
        "Tessellate AI",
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
    patch(&fx, "D-1", json!({"price_id": "price_team"}))
        .await
        .unwrap();
    patch(&fx, "D-2", json!({"value_cents": 1005}))
        .await
        .unwrap();
    patch(&fx, "D-3", json!({"price_id": "price_setup"}))
        .await
        .unwrap();
    patch(&fx, "D-5", json!({"value_cents": 700}))
        .await
        .unwrap();
    patch(&fx, "D-6", json!({"value_cents": 900}))
        .await
        .unwrap();
    fx.service
        .close_deal(&cx, "D-5", cmd(json!({"outcome": "won"})), None)
        .await
        .unwrap();
    fx.service
        .close_deal(&cx, "D-6", cmd(json!({"outcome": "lost"})), None)
        .await
        .unwrap();
    fx
}

/// The only pipeline's slug: `sales` on a fresh instance, `sales` on the owner's state
/// (`restore_legacy_pipeline` renames it back).
async fn slug(fx: &Fx) -> String {
    sqlx::query_scalar("SELECT slug FROM crm.pipeline")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn board(fx: &Fx) -> Board {
    fx.service
        .board(&fx.cx(member(1)), &slug(fx).await, None, None)
        .await
        .unwrap()
}

fn tool(fx: &Fx, cx: &Ctx, name: &str, args: Value) -> impl Future<Output = Value> {
    let spec = wrapt_crm::mcp_tools(LateCrm::clone(&fx.late))
        .into_iter()
        .find(|t| t.name == name)
        .unwrap();
    let call = ToolCall {
        cx: cx.clone(),
        args,
    };
    async move { (spec.handler)(call).await.unwrap().value }
}

#[tokio::test]
async fn columns_carry_total_weighted_one_time_and_without_value() {
    let fx = world().await;
    let b = board(&fx).await;
    let inbound = &b.stages[0];
    assert_eq!(inbound.count, 4);
    assert_eq!(inbound.total_cents, 425_000 + 1_005);
    // 10 % of 4,250.00 and half up on 10.05.
    assert_eq!(inbound.weighted_cents, 42_500 + 101);
    assert_eq!(inbound.one_time_cents, 250_000);
    assert_eq!(inbound.without_value, 1);
    // The old fields keep their meaning beside the new ones.
    assert_eq!(inbound.value_cents, inbound.total_cents);
    // Other open stages are empty.
    assert_eq!(b.stages[1].total_cents, 0);
    assert_eq!(b.stages[1].weighted_cents, 0);
    // A won column counts in full, a lost one not at all.
    let won = b.stages.iter().find(|s| s.key == "won").unwrap();
    assert_eq!((won.total_cents, won.weighted_cents), (700, 700));
    let lost = b.stages.iter().find(|s| s.key == "lost").unwrap();
    assert_eq!(
        (lost.total_cents, lost.weighted_cents, lost.one_time_cents),
        (0, 0, 0)
    );
}

#[tokio::test]
async fn cards_and_the_deal_carry_the_price_value_and_the_weighted_value() {
    let fx = world().await;
    let b = board(&fx).await;
    let card = |key: &str| {
        b.stages
            .iter()
            .flat_map(|s| s.cards.iter())
            .find(|c| c.deal == key)
            .unwrap()
            .clone()
    };
    let d1 = card("D-1");
    assert_eq!(d1.value_cents, Some(425_000));
    assert_eq!(d1.computed_value_cents, Some(425_000));
    assert_eq!(d1.weighted_value_cents, Some(42_500));
    assert!(!d1.value_overridden);
    assert_eq!(d1.price.as_ref().unwrap().price_id, "price_team");
    assert_eq!(card("D-2").weighted_value_cents, Some(101));
    let d3 = card("D-3");
    assert_eq!(d3.value_one_time_cents, Some(250_000));
    assert_eq!(d3.value_cents, None);
    assert_eq!(d3.weighted_value_cents, None);
    // A closed deal has no weighted value.
    assert_eq!(card("D-5").weighted_value_cents, None);
    assert_eq!(card("D-6").weighted_value_cents, None);
    // The deal itself agrees with its card.
    let cx = fx.cx(member(1));
    let deal = fx.service.deal(&cx, "D-1").await.unwrap();
    assert_eq!(deal.weighted_value_cents, d1.weighted_value_cents);
    assert_eq!(deal.value_cents, d1.value_cents);
    assert_eq!(
        fx.service
            .deal(&cx, "D-5")
            .await
            .unwrap()
            .weighted_value_cents,
        None
    );
}

#[tokio::test]
async fn the_home_summary_matches_the_board() {
    let fx = world().await;
    let b = board(&fx).await;
    let s = fx
        .service
        .pipeline_summary(&fx.cx(member(1)), "sales")
        .await
        .unwrap();
    for (s, c) in s.stages.iter().zip(&b.stages) {
        assert_eq!(s.total_cents, c.total_cents, "{}", s.key);
        assert_eq!(s.weighted_cents, c.weighted_cents, "{}", s.key);
        assert_eq!(s.one_time_cents, c.one_time_cents, "{}", s.key);
        assert_eq!(s.without_value, c.without_value, "{}", s.key);
        assert_eq!(s.value_cents, c.value_cents, "{}", s.key);
    }
    // The pipeline figures add the open stages only (the header line of the screen).
    assert_eq!(s.open_count, 4);
    assert_eq!(s.total_cents, 426_005);
    assert_eq!(s.weighted_cents, 42_601);
    assert_eq!(s.one_time_cents, 250_000);
    assert_eq!(s.without_value, 1);
}

#[tokio::test]
async fn a_column_continuation_carries_the_totals_too() {
    let fx = world().await;
    let cx = fx.cx(member(1));
    let first = fx
        .service
        .board_column(&cx, "sales", "inbound", None, None, Some(1))
        .await
        .unwrap();
    assert!(first.next_cursor.is_some());
    let next = fx
        .service
        .board_column(
            &cx,
            "sales",
            "inbound",
            None,
            first.next_cursor.as_deref(),
            Some(1),
        )
        .await
        .unwrap();
    for c in [&first, &next] {
        assert_eq!((c.total_cents, c.weighted_cents), (426_005, 42_601));
        assert_eq!((c.one_time_cents, c.without_value), (250_000, 1));
    }
}

#[tokio::test]
async fn every_surface_agrees_about_the_same_deals() {
    let fx = world().await;
    let cx = fx.cx(member(1));
    let b = board(&fx).await;
    let company = fx.service.company(&cx, "C-1").await.unwrap();
    let open = company.deal.as_ref().unwrap();
    let summary = &company.deals[0];
    assert_eq!(summary.weighted_value_cents, Some(42_500));
    assert_eq!(summary.value_one_time_cents, None);
    assert_eq!(summary.value_cents, open.value_cents);
    assert_eq!(open.weighted_value_cents, Some(42_500));
    let rows = tool(&fx, &cx, "crm.search", json!({"text": "kestrel"})).await;
    let row = &rows["items"][0];
    assert_eq!(row["value_cents"], 425_000);
    assert_eq!(row["weighted_value_cents"], 42_500);
    let setup = tool(&fx, &cx, "crm.search", json!({"text": "larkspur"})).await;
    assert_eq!(setup["items"][0]["value_one_time_cents"], 250_000);
    assert!(setup["items"][0]["weighted_value_cents"].is_null());
    // The deal list and the MCP board give the same cards.
    let deals = tool(
        &fx,
        &cx,
        "crm.search",
        json!({"kind": "deal", "q": "stage:inbound"}),
    )
    .await;
    let d1 = deals["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["deal"] == "D-1")
        .unwrap();
    assert_eq!(d1["weighted_value_cents"], 42_500);
    assert_eq!(d1["computed_value_cents"], 425_000);
    let mcp = tool(&fx, &cx, "crm.search", json!({"view": "board"})).await;
    let col = &mcp["board"]["stages"][0];
    let own = &b.stages[0];
    // The board answer carries the pricing rule as the service gives it.
    assert_eq!(
        mcp["board"]["pricing"],
        serde_json::to_value(&b.pipeline.pricing).unwrap()
    );
    assert_eq!(mcp["board"]["pricing"]["counted_field"]["key"], "seats");
    assert!(
        !mcp["board"]["pricing"]["offer"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(col["total_cents"], own.total_cents);
    assert_eq!(col["weighted_cents"], own.weighted_cents);
    assert_eq!(col["one_time_cents"], own.one_time_cents);
    assert_eq!(col["without_value"], own.without_value);
    assert_eq!(col["value_cents"], own.value_cents);
    // CP3b: the deprecated count is gone; the board keeps its currency, the project's.
    assert!(col.get("without_seats").is_none());
    assert_eq!(mcp["board"]["currency"], "USD");
    let card = col["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["deal"] == "D-1")
        .unwrap();
    assert_eq!(card["weighted_value_cents"], 42_500);
    let got = tool(&fx, &cx, "crm.get_company", json!({"company": "C-1"})).await;
    assert_eq!(got["deal"]["weighted_value_cents"], 42_500);
    assert_eq!(got["deal"]["value_cents"], 425_000);
    assert_eq!(got["deals"][0]["weighted_value_cents"], 42_500);
}

#[tokio::test]
async fn the_csv_has_price_quantity_one_time_and_weighted_columns() {
    let fx = world().await;
    let csv = fx
        .service
        .export(&fx.cx(member(1)), ExportEntity::Deals)
        .await
        .unwrap();
    let lines: Vec<&str> = csv.split("\r\n").filter(|l| !l.is_empty()).collect();
    assert!(
        lines[0].contains(",Value (USD),Price,Quantity,One-time (USD),Weighted (USD),Next action,"),
        "{}",
        lines[0]
    );
    let row = |key: &str| {
        *lines
            .iter()
            .find(|l| l.starts_with(&format!("{key},")))
            .unwrap()
    };
    // The quantity is the one the value was computed from (the counted field here).
    assert!(
        row("D-1").contains(",4250.00,Product prod_team,85,,425.00,"),
        "{}",
        row("D-1")
    );
    assert!(
        row("D-3").contains(",,Product prod_setup,1,2500.00,,"),
        "{}",
        row("D-3")
    );
    assert!(row("D-2").contains(",10.05,,,,1.01"), "{}", row("D-2"));
}

#[tokio::test]
async fn reads_work_while_the_catalog_is_down() {
    let fx = world().await;
    fx.catalog.set_down(true);
    let b = board(&fx).await;
    assert_eq!(b.stages[0].weighted_cents, 42_601);
    let cx = fx.cx(member(1));
    let d = fx.service.deal(&cx, "D-1").await.unwrap();
    assert_eq!(d.weighted_value_cents, Some(42_500));
    let mcp = tool(&fx, &cx, "crm.search", json!({"view": "board"})).await;
    assert_eq!(mcp["board"]["stages"][0]["weighted_cents"], 42_601);
}

#[tokio::test]
async fn a_manual_pipeline_never_reports_an_override() {
    let fx = with_offer().await;
    let cx = fx.cx(member(1));
    patch(&fx, "D-1", json!({"price_id": "price_team"}))
        .await
        .unwrap();
    patch(&fx, "D-1", json!({"value_cents": 123_000}))
        .await
        .unwrap();
    assert!(fx.service.deal(&cx, "D-1").await.unwrap().value_overridden);
    let mut manual = rule(team_offer());
    manual["pricing"]["mode"] = json!("manual");
    fx.service
        .update_pipeline(&fx.cx(admin(9)), "sales", cmd(manual), None)
        .await
        .unwrap();
    // The value is typed on a manual pipeline: nothing is "overridden", on the deal or the card.
    let d = fx.service.deal(&cx, "D-1").await.unwrap();
    assert!(!d.value_overridden);
    assert_eq!(d.value_cents, Some(123_000));
    let board = fx.service.board(&cx, "sales", None, None).await.unwrap();
    assert!(!board.stages[0].cards[0].value_overridden);
}

#[tokio::test]
async fn the_deal_and_the_card_explain_what_stripe_bills() {
    let fx = with_offer().await;
    let cx = fx.cx(member(1));
    // A yearly graduated price: 10 units at $10, the rest at $8.
    let mut tiered = per_unit_price("price_tiered", "prod_team", 0, "year");
    tiered.billing_scheme = "tiered".to_owned();
    tiered.tiers_mode = Some("graduated".to_owned());
    tiered.unit_amount_decimal = None;
    tiered.tiers = vec![
        wrapt_revenue_api::CatalogTier {
            up_to: Some(10),
            unit_amount_decimal: Some("1000".to_owned()),
            flat_amount_decimal: None,
        },
        wrapt_revenue_api::CatalogTier {
            up_to: None,
            unit_amount_decimal: Some("800".to_owned()),
            flat_amount_decimal: None,
        },
    ];
    fx.catalog.put(tiered);
    // A per-unit price whose quantity is divided by 5 and rounded up.
    let mut packs = per_unit_price("price_packs", "prod_team", 1000, "month");
    packs.transform_quantity = Some(wrapt_revenue_api::TransformQuantity {
        divide_by: 5,
        round: "up".to_owned(),
    });
    fx.catalog.put(packs);
    fx.service
        .create_company(
            &cx,
            cmd(json!({"name": "Larkspur Labs", "custom": {"seats": 12}, "deal": {}})),
        )
        .await
        .unwrap();
    patch(
        &fx,
        "D-1",
        json!({"price_id": "price_tiered", "quantity": 15}),
    )
    .await
    .unwrap();
    patch(&fx, "D-2", json!({"price_id": "price_packs"}))
        .await
        .unwrap();
    let d1 = fx.service.deal(&cx, "D-1").await.unwrap();
    // 10 x 1000 + 5 x 800 a year, and one twelfth of it a month.
    assert_eq!(
        (d1.effective_quantity, d1.billed_cents),
        (Some(15), Some(14_000))
    );
    assert_eq!(d1.value_cents, Some(1_167));
    let price = d1.price.as_ref().unwrap();
    assert_eq!(price.tiers.len(), 2);
    assert_eq!(
        (
            price.tiers[0].up_to,
            price.tiers[0].unit_amount_decimal.as_deref()
        ),
        (Some(10), Some("1000"))
    );
    assert_eq!(price.tiers[1].up_to, None);
    assert!(price.transform_quantity.is_none());
    let d2 = fx.service.deal(&cx, "D-2").await.unwrap();
    // 12 seats in packs of 5, rounded up: 3 packs at $10.
    assert_eq!(
        (d2.effective_quantity, d2.billed_cents),
        (Some(12), Some(3_000))
    );
    let t = d2
        .price
        .as_ref()
        .unwrap()
        .transform_quantity
        .as_ref()
        .unwrap();
    assert_eq!((t.divide_by, t.round.as_str()), (5, "up"));
    // The cards carry the same, with no catalog read.
    let reads = fx.catalog.reads();
    let board = fx.service.board(&cx, "sales", None, None).await.unwrap();
    assert_eq!(fx.catalog.reads(), reads);
    let card = |key: &str| {
        board
            .stages
            .iter()
            .flat_map(|c| &c.cards)
            .find(|c| c.deal == key)
            .unwrap()
    };
    assert_eq!(
        (card("D-1").effective_quantity, card("D-1").billed_cents),
        (d1.effective_quantity, d1.billed_cents)
    );
    assert_eq!(
        (card("D-2").effective_quantity, card("D-2").billed_cents),
        (d2.effective_quantity, d2.billed_cents)
    );
    assert_eq!(card("D-1").price, d1.price);
}

/// CP3a characterization: the board totals and the `Pipeline` DTO of a stripe pipeline with mixed
/// deals equal a JSON frozen from the behaviour before the cleanup, and a recompute changes no
/// stored value. `world()` gives a priced deal (D-1), an override (D-2, typed), a one-time-only
/// deal (D-3), a valueless one (D-4), a won (D-5) and a lost (D-6); D-7 is unlinked on the stripe
/// pipeline with a typed amount (before CP3c it took the legacy per-unit rate).
#[tokio::test]
async fn the_board_and_the_pipeline_dto_are_frozen_and_a_recompute_keeps_every_value() {
    let fx = world().await;
    let cx = fx.cx(member(1));
    fx.service
        .create_company(
            &cx,
            cmd(json!({"name": "Legacy Rate Co", "custom": {"seats": 7}, "deal": {}})),
        )
        .await
        .unwrap();
    // CP3c: a deal with no price has no value; type the amount the legacy rate used to give.
    let d7 = fx.service.deal(&cx, "D-7").await.unwrap();
    assert_eq!(d7.value_cents, None);
    patch(&fx, "D-7", json!({"value_cents": 7 * 8000}))
        .await
        .unwrap();

    let b = board(&fx).await;
    let mut pipeline = serde_json::to_value(&b.pipeline).unwrap();
    pipeline.as_object_mut().unwrap().remove("id");
    let stages: Vec<Value> = b
        .stages
        .iter()
        .map(|s| {
            json!({
                "key": s.key, "count": s.count, "value_cents": s.value_cents,
                "total_cents": s.total_cents, "weighted_cents": s.weighted_cents,
                "one_time_cents": s.one_time_cents, "without_value": s.without_value,
            })
        })
        .collect();
    let actual = json!({"pipeline": pipeline, "stages": stages});
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/crm/pricing_frozen.json");
    if std::env::var_os("FREEZE_PRICING_JSON").is_some() {
        std::fs::write(path, serde_json::to_string_pretty(&actual).unwrap() + "\n").unwrap();
    }
    let frozen: Value = serde_json::from_str(include_str!("pricing_frozen.json")).unwrap();
    assert_eq!(actual, frozen);

    // A recompute (saving the same rule) leaves every stored value where it was.
    let values = |fx: &Fx| {
        let fx = fx.test.admin().clone();
        async move {
            sqlx::query_as::<_, (i64, Option<i64>, Option<i64>)>(
                "SELECT number, value_cents, value_one_time_cents FROM crm.deal ORDER BY number",
            )
            .fetch_all(&fx)
            .await
            .unwrap()
        }
    };
    let before = values(&fx).await;
    assert_eq!(before.len(), 7);
    let mut same = rule(team_offer());
    same["pricing"]["include_one_time"] = json!(true);
    let mut offer = team_offer();
    offer
        .as_array_mut()
        .unwrap()
        .push(json!({"product_id": "prod_setup", "price_id": null, "quantity_one": true}));
    let mut same = rule(offer);
    same["pricing"]["include_one_time"] = json!(true);
    fx.service
        .update_pipeline(&fx.cx(admin(9)), "sales", cmd(same), None)
        .await
        .unwrap();
    assert_eq!(values(&fx).await, before);
}

/// CP3c characterization: the first pipeline (`per_unit` at 8000 a seat, the seed's rule,
/// with the counted field) holds a manual value (D-7, 90000 typed on a company of 15 seats),
/// a priced deal, an override, a one-time-only deal, a valueless one, a won and a lost. The board
/// totals, every card's stored amounts, weighted value, quantity and override flag, and the
/// `Pipeline` DTO equal a JSON frozen from the behaviour before the legacy rate was dropped, and a
/// recompute changes no stored value. The pipeline is rebuilt as it stood before CP3c release 2
/// and the drop migration runs first; the frozen JSON differs from release 1's recording in the
/// pipeline's `value_mode` only (`per_unit` became `stripe`), which the test proves. The
/// `computed_*` and `billed` of an unpriced deal are intended differences and are not frozen
/// (`legacy_rate.rs`).
#[tokio::test]
async fn the_owners_per_unit_pipeline_is_frozen_and_a_recompute_keeps_every_value() {
    let fx = world().await;
    let cx = fx.cx(member(1));
    fx.service
        .create_company(
            &cx,
            cmd(json!({"name": "Hollis Freight", "custom": {"seats": 15}, "deal": {}})),
        )
        .await
        .unwrap();
    patch(&fx, "D-7", json!({"value_cents": 90_000}))
        .await
        .unwrap();
    // The owner's stored state, as it stood before release 2: the seed's mode and rate. The
    // migration that drops them runs, and everything frozen below is what it leaves.
    restore_legacy_pipeline(fx.test.admin()).await;
    sqlx::raw_sql(DROP_PER_UNIT)
        .execute(fx.test.admin())
        .await
        .unwrap();
    // A company-size change: the typed deal keeps its amount, the priced one follows its price.
    fx.service
        .update_company(&cx, "C-7", cmd(json!({"custom": {"seats": 16}})), None)
        .await
        .unwrap();

    let b = board(&fx).await;
    let mut pipeline = serde_json::to_value(&b.pipeline).unwrap();
    let object = pipeline.as_object_mut().unwrap();
    object.remove("id");
    let stages: Vec<Value> = b
        .stages
        .iter()
        .map(|s| {
            json!({
                "key": s.key, "count": s.count, "value_cents": s.value_cents,
                "total_cents": s.total_cents, "weighted_cents": s.weighted_cents,
                "one_time_cents": s.one_time_cents, "without_value": s.without_value,
            })
        })
        .collect();
    let cards: Vec<Value> = b
        .stages
        .iter()
        .flat_map(|s| s.cards.iter())
        .map(|c| {
            let mut card = json!({
                "deal": c.deal, "value_cents": c.value_cents,
                "value_one_time_cents": c.value_one_time_cents,
                "weighted_value_cents": c.weighted_value_cents,
                "value_overridden": c.value_overridden, "quantity": c.quantity,
                "effective_quantity": c.effective_quantity,
            });
            if c.price.is_some() {
                card["computed_value_cents"] = json!(c.computed_value_cents);
                card["computed_one_time_cents"] = json!(c.computed_one_time_cents);
                card["billed_cents"] = json!(c.billed_cents);
            }
            card
        })
        .collect();
    let actual = json!({"pipeline": pipeline, "stages": stages, "cards": cards});
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/crm/pricing_owner_frozen.json"
    );
    if std::env::var_os("FREEZE_PRICING_JSON").is_some() {
        std::fs::write(path, serde_json::to_string_pretty(&actual).unwrap() + "\n").unwrap();
    }
    let frozen: Value = serde_json::from_str(include_str!("pricing_owner_frozen.json")).unwrap();
    assert_eq!(actual, frozen);
    // Release 2 changes exactly one frozen value, the pipeline's stored mode: everything else
    // equals what release 1 recorded for the owner's `per_unit` pipeline.
    let mut release_1: Value =
        serde_json::from_str(include_str!("pricing_owner_frozen_release_1.json")).unwrap();
    assert_eq!(release_1["pipeline"]["value_mode"], "per_unit");
    assert_eq!(frozen["pipeline"]["value_mode"], "stripe");
    release_1["pipeline"]
        .as_object_mut()
        .unwrap()
        .remove("value_mode");
    let mut rest = frozen.clone();
    rest["pipeline"]
        .as_object_mut()
        .unwrap()
        .remove("value_mode");
    assert_eq!(rest, release_1);
    // The manual value and its quantity.
    let d7 = fx.service.deal(&cx, "D-7").await.unwrap();
    assert_eq!((d7.value_cents, d7.value_is_manual), (Some(90_000), true));
    assert_eq!(d7.effective_quantity, Some(16));

    // A recompute (saving the rule) leaves every stored value where it was.
    let values = |fx: &Fx| {
        let pool = fx.test.admin().clone();
        async move {
            sqlx::query_as::<_, (i64, Option<i64>, Option<i64>)>(
                "SELECT number, value_cents, value_one_time_cents FROM crm.deal ORDER BY number",
            )
            .fetch_all(&pool)
            .await
            .unwrap()
        }
    };
    let before = values(&fx).await;
    assert_eq!(before.len(), 7);
    let mut offer = team_offer();
    offer
        .as_array_mut()
        .unwrap()
        .push(json!({"product_id": "prod_setup", "price_id": null, "quantity_one": true}));
    let mut same = rule(offer);
    same["pricing"]["include_one_time"] = json!(true);
    fx.service
        .update_pipeline(&fx.cx(admin(9)), &slug(&fx).await, cmd(same), None)
        .await
        .unwrap();
    assert_eq!(values(&fx).await, before);
}
