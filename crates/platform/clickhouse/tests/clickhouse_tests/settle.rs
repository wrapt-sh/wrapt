//! `settled` and `ClickHouse::tagged` (plan D0). Need `WRAPT_TEST_CLICKHOUSE_*`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use wrapt_clickhouse::settle::settled;
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_clickhouse::{ClickHouse, Databases};

fn prefix(tag: &str) -> String {
    format!("{tag}-{}-", uuid::Uuid::now_v7().simple())
}

async fn running(ch: &ClickHouse, prefix: &str) -> u64 {
    ch.client()
        .query_raw(&format!(
            "SELECT count() FROM system.processes WHERE startsWith(query_id, '{prefix}')"
        ))
        .fetch_one::<u64>()
        .await
        .unwrap()
}

#[tokio::test]
async fn settled_is_false_while_a_query_of_the_prefix_runs_and_true_after() {
    let Some(t) = TestClickHouse::require("settled_false_then_true") else {
        return;
    };
    let ch = t.handle(Databases::default());
    let p = prefix("settle-run");
    let tagged = ch.tagged(&p);
    let job = tokio::spawn(async move { tagged.execute("SELECT sleep(3) FORMAT Null").await });
    let mut waited = 0;
    while running(&ch, &p).await == 0 {
        waited += 1;
        assert!(waited < 100, "the query never started");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!settled(&ch, &p).await.unwrap(), "the query still runs");
    let mut tries = 0;
    while !settled(&ch, &p).await.unwrap() {
        tries += 1;
        assert!(tries < 100, "never settled");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let _ = job.await;
    assert_eq!(running(&ch, &p).await, 0);
}

#[tokio::test]
async fn settled_is_true_for_a_prefix_nothing_uses() {
    let Some(t) = TestClickHouse::require("settled_true_unused") else {
        return;
    };
    let ch = t.handle(Databases::default());
    assert!(settled(&ch, &prefix("settle-none")).await.unwrap());
}

#[tokio::test]
async fn settled_refuses_a_prefix_that_is_not_plain() {
    let Some(t) = TestClickHouse::require("settled_refuses_prefix") else {
        return;
    };
    let ch = t.handle(Databases::default());
    for bad in ["", "a'b", "a b", "A-1", "x');--", "é"] {
        assert!(settled(&ch, bad).await.is_err(), "{bad:?}");
    }
}

#[tokio::test]
async fn tagged_gives_every_call_a_fresh_query_id_with_the_prefix() {
    let Some(t) = TestClickHouse::require("tagged_fresh_ids") else {
        return;
    };
    let ch = t.handle(Databases::default());
    let p = prefix("tagged");
    let tagged = ch.tagged(&p);
    tagged.execute("SELECT 1 FORMAT Null").await.unwrap();
    tagged.execute("SELECT 2 FORMAT Null").await.unwrap();
    let _ = tagged
        .client()
        .query_raw("SELECT 3 FORMAT Null")
        .execute()
        .await;
    // An untagged handle is unchanged.
    ch.execute("SELECT 4 FORMAT Null").await.unwrap();
    ch.execute("SYSTEM FLUSH LOGS").await.unwrap();
    let ids: Vec<String> = ch
        .client()
        .query_raw(&format!(
            "SELECT DISTINCT query_id FROM system.query_log \
             WHERE startsWith(query_id, '{p}') AND type = 'QueryFinish' ORDER BY query_id"
        ))
        .fetch_all::<String>()
        .await
        .unwrap();
    assert_eq!(ids.len(), 3, "{ids:?}");
    assert!(ids.iter().all(|i| i.len() > p.len()));
}
