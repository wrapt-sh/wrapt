//! G1: causation traversal stays bounded and resolves audit links under its own role.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;
use serde_json::json;
use sqlx::AssertSqlSafe;
use uuid::Uuid;
use wrapt_events::causation;
use wrapt_testkit::TestDb;

async fn event(test: &TestDb, n: u128, cause: Option<u128>) {
    sqlx::query(AssertSqlSafe("INSERT INTO events.outbox \
        (id,type,schema_version,module,actor,subject_ref,subject_id,payload,acl,causation_id,correlation_id,feed_seq) \
        VALUES ($1,'tasks.task.updated',1,'tasks',$2,'T-1',$3,'{}',$4,$5,$6,$7)"))
        .bind(Uuid::from_u128(n)).bind(json!({"type":"user","user_id":Uuid::from_u128(10)}))
        .bind(Uuid::from_u128(11)).bind(json!({"visibility":"org","principals":[],"data_class":null}))
        .bind(cause.map(Uuid::from_u128)).bind(Uuid::from_u128(12)).bind(i64::try_from(n).unwrap())
        .execute(test.admin()).await.unwrap();
}

#[tokio::test]
async fn ancestors_are_root_first_effects_feed_order_and_audit_links_resolve() {
    let test = TestDb::new().await.unwrap();
    for (n, cause) in [
        (1, None),
        (2, Some(1)),
        (3, Some(2)),
        (5, Some(3)),
        (4, Some(3)),
    ] {
        event(&test, n, cause).await;
    }
    sqlx::query(AssertSqlSafe("INSERT INTO audit.entry (id,category,action,actor,outcome,event_id) VALUES ($1,'domain_write','tasks.task.updated','{}','success',$2)"))
        .bind(Uuid::from_u128(20)).bind(Uuid::from_u128(1)).execute(test.admin()).await.unwrap();
    let chain = causation::chain(test.db(), &support::ctx(), Uuid::from_u128(3))
        .await
        .unwrap();
    assert_eq!(chain.event.unwrap().id, Uuid::from_u128(3));
    assert_eq!(
        chain
            .causes
            .iter()
            .map(|r| r.id.as_u128())
            .collect::<Vec<_>>(),
        [1, 2]
    );
    assert_eq!(
        chain
            .effects
            .iter()
            .map(|r| r.id.as_u128())
            .collect::<Vec<_>>(),
        [4, 5]
    );
    assert_eq!(chain.causes[0].audit_entry_id, Some(Uuid::from_u128(20)));
    assert_eq!(chain.causes[1].audit_entry_id, None);
    let expired = causation::chain(test.db(), &support::ctx(), Uuid::nil())
        .await
        .unwrap();
    assert!(expired.event.is_none());
    assert!(expired.causes.is_empty() && expired.effects.is_empty());
    test.close().await.unwrap();
}

#[tokio::test]
async fn cycles_depth_and_effect_limits_are_bounded() {
    let test = TestDb::new().await.unwrap();
    for n in 1..=30 {
        event(&test, n, Some(if n == 1 { 30 } else { n - 1 })).await;
    }
    let chain = causation::chain(test.db(), &support::ctx(), Uuid::from_u128(30))
        .await
        .unwrap();
    assert_eq!(chain.causes.len(), 25);
    assert!(!chain.causes.iter().any(|e| e.id == Uuid::from_u128(30)));
    event(&test, 31, Some(32)).await;
    event(&test, 32, Some(31)).await;
    let cycle = causation::chain(test.db(), &support::ctx(), Uuid::from_u128(31))
        .await
        .unwrap();
    assert_eq!(cycle.causes.len(), 1);
    for n in 100..160 {
        event(&test, n, Some(31)).await;
    }
    let effects = causation::chain(test.db(), &support::ctx(), Uuid::from_u128(31))
        .await
        .unwrap()
        .effects;
    assert_eq!(effects.len(), 50);
    assert_eq!(effects[0].id, Uuid::from_u128(32));
    test.close().await.unwrap();
}
