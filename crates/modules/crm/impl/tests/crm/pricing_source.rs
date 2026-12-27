//! PJ8h T4: a deal's price snapshot keeps the row id of its Revenue source (`deal_price.source_id`)
//! beside the old `source_key`. Old snapshots (key only) still refresh and are backfilled, a write
//! of the previous binary (key only) works, and two same-key sources of two projects refresh the
//! right snapshot.

use serde_json::json;
use uuid::Uuid;
use wrapt_revenue_api::PriceChange;

use crate::pricing_deals::{patch, rule, with_offer};
use crate::support::{Fx, HALCYON, MAIN_SOURCE, admin, cmd, member, member_in, per_unit_price};

const HALCYON_SOURCE: Uuid = Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_0000_0c02);

async fn source_of(fx: &Fx, key: &str) -> Option<Uuid> {
    sqlx::query_scalar(
        "SELECT p.source_id FROM crm.deal_price p JOIN crm.deal d ON d.id = p.deal_id \
         WHERE d.number = $1",
    )
    .bind(key.trim_start_matches("D-").parse::<i64>().unwrap())
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

async fn value_of(fx: &Fx, key: &str) -> Option<i64> {
    fx.service
        .deal(&fx.cx(member(1)), key)
        .await
        .unwrap()
        .value_cents
}

#[tokio::test]
async fn a_snapshot_records_the_source_row_id() {
    let fx = with_offer().await;
    patch(&fx, "D-1", json!({"price_id": "price_team"}))
        .await
        .unwrap();
    assert_eq!(source_of(&fx, "D-1").await, Some(MAIN_SOURCE));
}

#[tokio::test]
async fn an_old_snapshot_with_only_a_source_key_still_refreshes_and_is_backfilled_by_the_refresh() {
    let fx = with_offer().await;
    patch(&fx, "D-1", json!({"price_id": "price_team"}))
        .await
        .unwrap();
    assert_eq!(value_of(&fx, "D-1").await, Some(425_000));
    // Written before the column existed: the key only.
    sqlx::query("UPDATE crm.deal_price SET source_id = NULL")
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.catalog
        .put(per_unit_price("price_team", "prod_team", 6000, "month"));
    fx.price_changed("price_team", PriceChange::Updated).await;
    fx.drain().await;
    assert_eq!(value_of(&fx, "D-1").await, Some(510_000));
    assert_eq!(source_of(&fx, "D-1").await, Some(MAIN_SOURCE));
}

#[tokio::test]
async fn a_write_of_the_previous_binary_with_only_the_key_is_refreshed_and_filled() {
    let fx = with_offer().await;
    fx.service
        .create_company(
            &fx.cx(member(1)),
            cmd(json!({"name": "Company 2", "custom": {"seats": 10}, "deal": {}})),
        )
        .await
        .unwrap();
    patch(&fx, "D-1", json!({"price_id": "price_team"}))
        .await
        .unwrap();
    // The previous binary's INSERT names no `source_id`.
    sqlx::query(
        "INSERT INTO crm.deal_price (deal_id, source_key, stripe_price_id, stripe_product_id, \
         product_name, nickname, currency, billing_scheme, tiers_mode, unit_amount_decimal, tiers, \
         transform_quantity, price_interval, interval_count, price_type, quantity_one, \
         active_in_stripe, snapshot_hash, snapshotted_at) \
         SELECT (SELECT id FROM crm.deal WHERE number = 2), source_key, stripe_price_id, \
         stripe_product_id, product_name, nickname, currency, billing_scheme, tiers_mode, \
         unit_amount_decimal, tiers, transform_quantity, price_interval, interval_count, \
         price_type, quantity_one, active_in_stripe, snapshot_hash, snapshotted_at \
         FROM crm.deal_price LIMIT 1",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(source_of(&fx, "D-2").await, None);
    fx.catalog
        .put(per_unit_price("price_team", "prod_team", 6000, "month"));
    fx.price_changed("price_team", PriceChange::Updated).await;
    fx.drain().await;
    assert_eq!(value_of(&fx, "D-2").await, Some(60_000));
    assert_eq!(source_of(&fx, "D-2").await, Some(MAIN_SOURCE));
}

#[tokio::test]
async fn the_backfill_resolves_old_snapshots_through_the_deals_project_and_resumes() {
    let fx = with_offer().await;
    for name in ["Company 2", "Company 3"] {
        fx.service
            .create_company(
                &fx.cx(member(1)),
                cmd(json!({"name": name, "custom": {"seats": 10}, "deal": {}})),
            )
            .await
            .unwrap();
    }
    for key in ["D-1", "D-2", "D-3"] {
        patch(&fx, key, json!({"price_id": "price_team"}))
            .await
            .unwrap();
    }
    sqlx::query("UPDATE crm.deal_price SET source_id = NULL")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let job = wrapt_crm::DealPriceSourceBackfill::new(fx.deps.clone());
    let cx = fx.system_cx();
    // Cancelled after the first batch of one row: a rerun continues.
    let calls = std::cell::Cell::new(0);
    let first = job
        .run(&cx, 1, || {
            calls.set(calls.get() + 1);
            calls.get() > 1
        })
        .await
        .unwrap();
    assert!(!first.done);
    assert_eq!(first.rows, 1);
    let second = job.run(&cx, 1, || false).await.unwrap();
    assert!(second.done);
    assert_eq!(second.rows, 2);
    for key in ["D-1", "D-2", "D-3"] {
        assert_eq!(source_of(&fx, key).await, Some(MAIN_SOURCE), "{key}");
    }
    // Nothing left: a finished run writes nothing.
    let third = job.run(&cx, 0, || false).await.unwrap();
    assert!(third.done);
    assert_eq!(third.rows, 0);
}

/// Two projects with a source of the same key each (one `price_team` price per source): a change of
/// one source's price refreshes only the deals on that source, by row id, or, for an old snapshot,
/// by the key resolved in the deal's own project.
#[tokio::test]
async fn two_same_key_sources_in_two_projects_refresh_the_right_snapshot() {
    let fx = with_offer().await;
    let (halcyon, _) = fx.two_projects().await;
    fx.project_created(halcyon, "halcyon", "USD").await;
    fx.drain().await;
    let boss = fx.cx(admin(9).with_projects(wrapt_core::principal::ProjectSet::list([halcyon])));
    // The new project has no counted field: a plan counts one unit.
    let mut body =
        rule(json!([{"product_id": "prod_team", "price_id": null, "quantity_one": true}]));
    body["pricing"]["counted_field"] = json!(null);
    fx.service
        .update_pipeline(&boss, "sales-halcyon", cmd(body), None)
        .await
        .unwrap();
    // The halcyon source's `price_team` costs $70, the main source's $50.
    let mut theirs = per_unit_price("price_team", "prod_team", 7000, "month");
    theirs.source_id = Some(HALCYON_SOURCE);
    fx.catalog.put_in(HALCYON, theirs);
    let user = fx.cx(member_in(1, &[halcyon]));
    fx.service
        .create_company(&user, cmd(json!({"name": "Halcyon Co", "deal": {}})))
        .await
        .unwrap();
    let theirs_key: String = fx
        .scalar(
            "SELECT 'D-' || d.number FROM crm.deal d JOIN crm.pipeline p ON p.id = d.pipeline_id \
             WHERE p.slug = 'sales-halcyon'",
        )
        .await;
    fx.service
        .update_deal(
            &user,
            &theirs_key,
            cmd(json!({"price_id": "price_team"})),
            None,
        )
        .await
        .unwrap();
    patch(&fx, "D-1", json!({"price_id": "price_team"}))
        .await
        .unwrap();
    assert_eq!(source_of(&fx, &theirs_key).await, Some(HALCYON_SOURCE));
    assert_eq!(source_of(&fx, "D-1").await, Some(MAIN_SOURCE));
    let ours = value_of(&fx, "D-1").await;
    assert_eq!(ours, Some(425_000));

    // The halcyon source's price drops to $65: only its deal refreshes.
    let mut cheaper = per_unit_price("price_team", "prod_team", 6500, "month");
    cheaper.source_id = Some(HALCYON_SOURCE);
    fx.catalog.put_in(HALCYON, cheaper);
    fx.price_changed_of(HALCYON_SOURCE, "price_team", PriceChange::Updated)
        .await;
    fx.drain().await;
    let unit = |key: String| {
        let fx = &fx;
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT p.unit_amount_decimal FROM crm.deal_price p JOIN crm.deal d \
                 ON d.id = p.deal_id WHERE d.number = $1",
            )
            .bind(key.trim_start_matches("D-").parse::<i64>().unwrap())
            .fetch_one(fx.test.admin())
            .await
            .unwrap()
        }
    };
    assert_eq!(unit(theirs_key.clone()).await, "6500");
    assert_eq!(
        unit("D-1".to_owned()).await,
        "5000",
        "the main source's deal is untouched"
    );
    assert_eq!(value_of(&fx, "D-1").await, ours);

    // The same for old snapshots (key only): resolved in each deal's project.
    sqlx::query("UPDATE crm.deal_price SET source_id = NULL")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let mut cheaper = per_unit_price("price_team", "prod_team", 6000, "month");
    cheaper.source_id = Some(HALCYON_SOURCE);
    fx.catalog.put_in(HALCYON, cheaper);
    fx.price_changed_of(HALCYON_SOURCE, "price_team", PriceChange::Updated)
        .await;
    fx.drain().await;
    assert_eq!(unit(theirs_key.clone()).await, "6000");
    assert_eq!(unit("D-1".to_owned()).await, "5000");
    assert_eq!(source_of(&fx, &theirs_key).await, Some(HALCYON_SOURCE));
}
