//! The `crm.prices` consumer of `revenue.price.changed` (ADR-0111, CP1 T6).

use serde_json::{Value, json};
use sqlx::Row;
use wrapt_core::Ctx;
use wrapt_crm_api::Deal;
use wrapt_revenue_api::{NotOffered, PriceChange};

use crate::pricing_deals::{patch, rule, with_offer};
use crate::support::{Fx, admin, cmd, member, per_unit_price};

async fn deal(fx: &Fx, key: &str) -> Deal {
    fx.service.deal(&fx.cx(member(1)), key).await.unwrap()
}

async fn hash_of(fx: &Fx, number: i64) -> String {
    sqlx::query_scalar(
        "SELECT p.snapshot_hash FROM crm.deal_price p JOIN crm.deal d ON d.id = p.deal_id WHERE d.number = $1",
    )
    .bind(number)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

/// `D-1` (85 seats), `D-2` (10), `D-3` (overridden), `D-4` (closed won): all on `price_team`.
async fn four_deals() -> Fx {
    let fx = with_offer().await;
    let cx = fx.cx(member(1));
    for (name, seats) in [("Company 2", 10), ("Company 3", 50), ("Company 4", 30)] {
        fx.service
            .create_company(
                &cx,
                cmd(json!({"name": name, "custom": {"seats": seats}, "deal": {}})),
            )
            .await
            .unwrap();
    }
    for key in ["D-1", "D-2", "D-3", "D-4"] {
        patch(&fx, key, json!({"price_id": "price_team"}))
            .await
            .unwrap();
    }
    patch(&fx, "D-3", json!({"value_cents": 77_700}))
        .await
        .unwrap();
    fx.service
        .close_deal(&cx, "D-4", cmd(json!({"outcome": "won"})), None)
        .await
        .unwrap();
    fx
}

#[tokio::test]
async fn a_changed_price_refreshes_every_snapshot_and_recomputes_open_unoverridden_deals() {
    let fx = four_deals().await;
    assert_eq!(deal(&fx, "D-1").await.value_cents, Some(425_000));
    let updates = fx.events("crm.deal.updated").await.len();
    // The price is replaced in the catalog by a $60 one under the same id (a currency option change
    // is the real-world equivalent); Revenue announces it.
    fx.catalog
        .put(per_unit_price("price_team", "prod_team", 6000, "month"));
    fx.price_changed("price_team", PriceChange::Updated).await;
    fx.drain().await;
    assert_eq!(deal(&fx, "D-1").await.value_cents, Some(510_000));
    assert_eq!(deal(&fx, "D-2").await.value_cents, Some(60_000));
    // An overridden deal and a closed one keep their values, yet carry the fresh snapshot.
    assert_eq!(deal(&fx, "D-3").await.value_cents, Some(77_700));
    assert_eq!(deal(&fx, "D-4").await.value_cents, Some(150_000));
    for n in 1..=4 {
        assert_eq!(hash_of(&fx, n).await, "price_team:6000:month:active");
    }
    // One update per changed value, no more.
    let events = fx.events("crm.deal.updated").await;
    assert_eq!(events.len(), updates + 2);
    let payload: Value = events.last().unwrap().get("payload");
    assert_eq!(payload["changes"]["value_cents"]["to"], 60_000);
    assert!(payload["changes"].get("price_id").is_none());
}

#[tokio::test]
async fn an_archived_price_changes_only_its_flag() {
    let fx = four_deals().await;
    let updates = fx.events("crm.deal.updated").await.len();
    let mut archived = per_unit_price("price_team", "prod_team", 5000, "month");
    archived.active = false;
    archived.not_offered = Some(NotOffered::Archived);
    archived.snapshot_hash = "price_team:5000:month:archived".to_owned();
    fx.catalog.put(archived);
    fx.price_changed("price_team", PriceChange::Archived).await;
    fx.drain().await;
    for key in ["D-1", "D-2", "D-3", "D-4"] {
        let d = deal(&fx, key).await;
        assert!(!d.price.unwrap().active_in_stripe, "{key}");
    }
    assert_eq!(deal(&fx, "D-1").await.value_cents, Some(425_000));
    assert_eq!(deal(&fx, "D-2").await.value_cents, Some(50_000));
    assert_eq!(fx.events("crm.deal.updated").await.len(), updates);
    // The amounts of the snapshot are untouched.
    let unit: String = fx
        .scalar("SELECT unit_amount_decimal FROM crm.deal_price LIMIT 1")
        .await;
    assert_eq!(unit, "5000");
}

#[tokio::test]
async fn a_duplicate_delivery_is_a_no_op() {
    let fx = four_deals().await;
    fx.catalog
        .put(per_unit_price("price_team", "prod_team", 6000, "month"));
    fx.price_changed("price_team", PriceChange::Updated).await;
    fx.drain().await;
    let updates = fx.events("crm.deal.updated").await.len();
    let versions: i64 = fx.scalar("SELECT sum(version)::bigint FROM crm.deal").await;
    // Replaying the consumer from the start re-delivers the same event: nothing changes.
    wrapt_testkit::events::replay(&fx.events, fx.test.db(), "crm.prices")
        .await
        .unwrap();
    assert_eq!(fx.events("crm.deal.updated").await.len(), updates);
    assert_eq!(
        fx.scalar::<i64>("SELECT sum(version)::bigint FROM crm.deal")
            .await,
        versions
    );
    assert_eq!(deal(&fx, "D-1").await.value_cents, Some(510_000));
    // A second event for an unchanged hash does nothing either.
    fx.price_changed("price_team", PriceChange::Updated).await;
    fx.drain().await;
    assert_eq!(fx.events("crm.deal.updated").await.len(), updates);
}

#[tokio::test]
async fn a_price_the_pipeline_no_longer_offers_keeps_its_value() {
    let fx = four_deals().await;
    let other = json!([{"product_id": "prod_other", "price_id": null, "quantity_one": false}]);
    fx.service
        .update_pipeline(&fx.cx(admin(9)), "sales", cmd(rule(other)), None)
        .await
        .unwrap();
    // Saving the rule moved nothing: the deals keep their price and value.
    assert_eq!(deal(&fx, "D-1").await.value_cents, Some(425_000));
    assert!(deal(&fx, "D-1").await.price.is_some());
    fx.catalog
        .put(per_unit_price("price_team", "prod_team", 6000, "month"));
    fx.price_changed("price_team", PriceChange::Updated).await;
    fx.drain().await;
    let d = deal(&fx, "D-1").await;
    assert_eq!(d.value_cents, Some(425_000));
    assert_eq!(d.price.unwrap().price_id, "price_team");
    assert_eq!(hash_of(&fx, 1).await, "price_team:5000:month:active");
}

#[tokio::test]
async fn a_price_no_deal_carries_is_handled_and_forgotten() {
    let fx = with_offer().await;
    fx.catalog
        .put(per_unit_price("price_unused", "prod_team", 100, "month"));
    fx.price_changed("price_unused", PriceChange::Created).await;
    fx.drain().await;
    let handled: i64 = fx
        .scalar("SELECT count(*) FROM crm.processed_event WHERE consumer = 'crm.prices'")
        .await;
    assert_eq!(handled, 1);
    let _: Ctx = fx.cx(member(1));
}

#[tokio::test]
async fn a_refresh_never_overwrites_a_price_selected_while_it_waited_for_the_deal() {
    let fx = four_deals().await;
    let before = hash_of(&fx, 1).await;
    // The setup's own events go first, so that the only waiter is the refresh.
    fx.drain().await;
    // A concurrent edit holds D-1 and switches it from A (`price_team`) to B (`price_year`) while
    // the refresh of A has already chosen D-1 and waits for its lock.
    let mut other = fx.test.admin().begin().await.unwrap();
    sqlx::query("SELECT id FROM crm.deal WHERE number = 1 FOR UPDATE")
        .fetch_one(&mut *other)
        .await
        .unwrap();
    fx.catalog
        .put(per_unit_price("price_team", "prod_team", 6000, "month"));
    fx.price_changed("price_team", PriceChange::Updated).await;
    let drain = fx.drain();
    let flip = async {
        let mut waited = false;
        for _ in 0..200 {
            let n: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity WHERE wait_event_type = 'Lock' \
                 AND datname = current_database()",
            )
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
            if n > 0 {
                waited = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(waited, "the refresh never waited for the deal lock");
        sqlx::query(
            "UPDATE crm.deal_price SET stripe_price_id = 'price_year', \
             snapshot_hash = 'price_year:48000:year:active' \
             WHERE deal_id = (SELECT id FROM crm.deal WHERE number = 1)",
        )
        .execute(&mut *other)
        .await
        .unwrap();
        other.commit().await.unwrap();
    };
    tokio::join!(drain, flip);
    let price: String = sqlx::query_scalar(
        "SELECT p.stripe_price_id FROM crm.deal_price p JOIN crm.deal d ON d.id = p.deal_id WHERE d.number = 1",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(price, "price_year");
    assert_eq!(hash_of(&fx, 1).await, "price_year:48000:year:active");
    assert_ne!(before, hash_of(&fx, 1).await);
    // The other deals on A are refreshed as usual.
    assert_eq!(hash_of(&fx, 2).await, "price_team:6000:month:active");
}
