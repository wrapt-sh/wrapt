//! Pipeline pricing and deal prices through the composed app (ADR-0111, CP1 T4 to T6): the rule's
//! `If-Match` and `Idempotency-Key`, its validation problem, the admin-only preview and linking,
//! and the catalog being unavailable for picking only. The composed app has no ClickHouse, so the
//! real Revenue catalog answers "unavailable".
use super::fixture::World;
use crate::support::TOM;
use serde_json::{Value, json};

const PIPELINE: &str = "/api/v1/crm/pipelines/{slug}";
const URI: &str = "/api/v1/crm/pipelines/sales";

fn pricing(offer: &Value) -> Value {
    json!({"pricing": {
        "mode": "stripe",
        "counted_field": {"entity": "company", "key": "seats"},
        "unit_label": "seat",
        "unit_label_plural": "seats",
        "include_one_time": false,
        "offer": offer,
        "stage_probabilities": {"inbound": 15},
    }})
}

fn offer() -> Value {
    json!([{"product_id": "prod_team", "price_id": null, "quantity_one": false}])
}

async fn patch_rule(w: &World, if_match: &str, key: &str) -> super::fixture::Reply {
    w.send(
        &w.maya,
        "PATCH",
        PIPELINE,
        URI,
        &[("If-Match", if_match), ("Idempotency-Key", key)],
        Some(pricing(&offer())),
    )
    .await
}

#[tokio::test]
async fn the_rule_is_saved_with_if_match_and_a_replay_does_nothing_twice() {
    let w = World::new().await;
    let current = w.get(&w.maya, PIPELINE, URI).await;
    assert_eq!(current.0, 200, "{}", current.1);
    // A fresh installation assumes no pricing model.
    assert_eq!(current.1["pricing"]["mode"], "manual");
    assert_eq!(current.1["pricing"]["counted_field"], Value::Null);
    let version = current.1["version"].as_i64().unwrap();
    let etag = format!("\"{version}\"");
    let key = uuid::Uuid::now_v7().to_string();
    let first = patch_rule(&w, &etag, &key).await;
    assert_eq!(first.status, 200, "{}", first.body);
    assert_eq!(first.body["pricing"]["mode"], "stripe");
    assert_eq!(first.body["pricing"]["unit_label"], "seat");
    assert_eq!(first.body["pricing"]["offer"][0]["product_id"], "prod_team");
    assert_eq!(first.body["pricing"]["stage_probabilities"]["inbound"], 15);
    assert_eq!(
        first.header("etag"),
        Some(format!("\"{}\"", version + 1).as_str())
    );
    // The same key and request is not saved twice: the platform answers that the original
    // request completed (a pipeline is not a graph entity, so its body is not replayed).
    let again = patch_rule(&w, &etag, &key).await;
    assert_eq!(again.status, 409, "{}", again.body);
    assert_eq!(again.body["completed_status"], 200);
    let audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit.entry WHERE action = 'crm.pipeline_updated'",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(audits, 1);
    // A stale version is a 412.
    let stale = w
        .send(
            &w.maya,
            "PATCH",
            PIPELINE,
            URI,
            &[("If-Match", &etag)],
            Some(pricing(&offer())),
        )
        .await;
    assert_eq!(stale.status, 412, "{}", stale.body);
}

#[tokio::test]
async fn an_invalid_rule_is_a_422_with_its_code_and_a_member_is_refused() {
    let w = World::new().await;
    let r = w
        .send(
            &w.maya,
            "PATCH",
            PIPELINE,
            URI,
            &[],
            Some(pricing(&json!([]))),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(r.body["errors"][0]["code"], "crm.pricing_invalid");
    assert_eq!(r.body["errors"][0]["pointer"], "/pricing/offer");
    let r = w
        .send(&w.tom, "PATCH", PIPELINE, URI, &[], Some(pricing(&offer())))
        .await;
    assert_eq!(r.status, 403, "{}", r.body);
    // Nothing was saved.
    let (_, p) = w.get(&w.maya, PIPELINE, URI).await;
    assert_eq!(p["pricing"]["offer"], json!([]));
}

#[tokio::test]
async fn preview_and_link_are_admin_only_and_the_catalog_gates_linking() {
    let w = World::new().await;
    let preview = "/api/v1/crm/pipelines/{slug}:previewPricing";
    let uri = "/api/v1/crm/pipelines/sales:previewPricing";
    w.company(json!({"name": "Alpha", "deal": {}, "custom": {"seats": 10}}))
        .await;
    let (s, b) = w
        .call(&w.maya, "POST", preview, uri, Some(pricing(&offer())))
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(
        (b["open"].as_u64(), b["changed"].as_u64()),
        (Some(1), Some(0))
    );
    let (s, b) = w
        .call(&w.tom, "POST", preview, uri, Some(pricing(&offer())))
        .await;
    assert_eq!(s, 403, "{b}");
    let link = "/api/v1/crm/pipelines/{slug}:linkDeals";
    let uri = "/api/v1/crm/pipelines/sales:linkDeals";
    let body = json!({"price_id": "price_team", "deals": ["D-1"]});
    let (s, b) = w.call(&w.tom, "POST", link, uri, Some(body.clone())).await;
    assert_eq!(s, 403, "{b}");
    // Without a catalog an admin's link is "unavailable", not a wrong answer.
    let (s, b) = w.call(&w.maya, "POST", link, uri, Some(body)).await;
    assert_eq!(s, 503, "{b}");
    let _ = TOM;
}

#[tokio::test]
async fn picking_a_price_is_503_without_a_catalog_while_the_board_and_other_changes_work() {
    let w = World::new().await;
    w.company(json!({"name": "Alpha", "deal": {}, "custom": {"seats": 10}}))
        .await;
    let deal = "/api/v1/deals/{key}";
    let (s, b) = w
        .call(
            &w.maya,
            "PATCH",
            deal,
            "/api/v1/deals/D-1",
            Some(json!({"price_id": "price_team"})),
        )
        .await;
    assert_eq!(s, 503, "{b}");
    // The board, the deal and a quantity change do not call the catalog.
    let (s, board) = w
        .get(
            &w.maya,
            "/api/v1/crm/pipelines/{slug}/board",
            "/api/v1/crm/pipelines/sales/board",
        )
        .await;
    assert_eq!(s, 200, "{board}");
    let (s, b) = w
        .call(
            &w.maya,
            "PATCH",
            deal,
            "/api/v1/deals/D-1",
            Some(json!({"quantity": 4})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["quantity"], 4);
    // No price and no typed value: the quantity is kept, nothing is computed from it (CP3c).
    assert_eq!(b["value_cents"], Value::Null, "{b}");
    assert_eq!(b["price"], Value::Null);
}
