//! The apply ledger: one row per proposal and operation, the fence and the recorded result.

use serde_json::json;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_outreach::testkit::apply_ledger as ledger;

use crate::support::Fx;

async fn tx(fx: &Fx) -> Tx {
    let cx = Ctx::system("outreach.tests", fx.clock.clone());
    Tx::begin(fx.test.db(), wrapt_outreach::SCHEMA, &cx)
        .await
        .unwrap()
}

#[tokio::test]
async fn lock_creates_the_row_and_record_is_replayed_after_commit() {
    let fx = Fx::new().await;
    let id = Uuid::now_v7();
    let mut t = tx(&fx).await;
    assert_eq!(ledger::lock(&mut t, id, "apply").await.unwrap(), (0, None));
    ledger::record(&mut t, id, "apply", &json!({"send_request": "x"}))
        .await
        .unwrap();
    t.commit().await.unwrap();
    let mut t = tx(&fx).await;
    assert_eq!(
        ledger::recorded(&mut t, id, "apply").await.unwrap(),
        Some(json!({"send_request": "x"}))
    );
    let (fenced, result) = ledger::lock(&mut t, id, "apply").await.unwrap();
    assert_eq!((fenced, result), (0, Some(json!({"send_request": "x"}))));
    assert_eq!(
        ledger::recorded(&mut t, Uuid::now_v7(), "apply")
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn the_fence_only_rises() {
    let fx = Fx::new().await;
    let id = Uuid::now_v7();
    let mut t = tx(&fx).await;
    ledger::lock(&mut t, id, "apply").await.unwrap();
    ledger::fence(&mut t, id, "apply", 3).await.unwrap();
    ledger::fence(&mut t, id, "apply", 1).await.unwrap();
    assert_eq!(ledger::lock(&mut t, id, "apply").await.unwrap().0, 3);
    // Operations are independent rows.
    assert_eq!(ledger::lock(&mut t, id, "revert").await.unwrap().0, 0);
}
