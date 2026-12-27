//! Deterministic column-lock races and rebalance's immediate-unique-index backstop.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;

#[tokio::test]
async fn rebalance_two_passes_preserve_overlapping_old_order_and_emit_versions() {
    let (test, s, cx) = super::tests::fixture().await;
    let mut tasks = Vec::new();
    for title in ["First", "Second", "Third"] {
        tasks.push(
            s.create(&cx, serde_json::from_value(json!({"title":title})).unwrap())
                .await
                .unwrap(),
        );
    }
    for (task, rank) in tasks.iter().zip([
        "a0".to_owned(),
        format!("a0{}V", "V".repeat(70)),
        "a1".to_owned(),
    ]) {
        sqlx::query("UPDATE tasks.task SET rank=$2 WHERE id=$1")
            .bind(task.id.as_uuid())
            .bind(rank)
            .execute(test.admin())
            .await
            .unwrap();
    }
    s.rebalance_column(TaskStatus::Todo).await.unwrap();
    let rows: Vec<(Uuid, String, i64)> =
        sqlx::query_as("SELECT id,rank,version FROM tasks.task ORDER BY rank")
            .fetch_all(test.admin())
            .await
            .unwrap();
    assert_eq!(
        rows.iter().map(|r| r.0).collect::<Vec<_>>(),
        tasks.iter().map(|t| t.id.as_uuid()).collect::<Vec<_>>()
    );
    assert!(
        rows.iter()
            .all(|r| wrapt_core::rank::is_valid(&r.1) && r.1.len() < 64)
    );
    let updated: i64 =
        sqlx::query_scalar("SELECT count(*) FROM events.outbox WHERE type='tasks.task.updated'")
            .fetch_one(test.admin())
            .await
            .unwrap();
    assert_eq!(updated, rows.iter().filter(|r| r.2 == 2).count() as i64);
    assert!(updated > 0);
}

#[tokio::test]
async fn move_and_rebalance_in_both_lock_orders_complete_without_deadlock() {
    for rebalance_first in [true, false] {
        let (test, s, cx) = super::tests::fixture().await;
        let anchor = s
            .create(
                &cx,
                serde_json::from_value(json!({"title":"Anchor"})).unwrap(),
            )
            .await
            .unwrap();
        let moved = s
            .create(
                &cx,
                serde_json::from_value(json!({"title":"Mover"})).unwrap(),
            )
            .await
            .unwrap();
        let input = MoveTask {
            after: Some(anchor.key.clone()),
            ..Default::default()
        };
        let mut held = s.begin(&cx).await.unwrap();
        repo::column_lock(&mut held, TaskStatus::Todo)
            .await
            .unwrap();
        let (other, caller, key, command) =
            (s.clone(), cx.clone(), moved.key.clone(), input.clone());
        let waiting = tokio::spawn(async move {
            if rebalance_first {
                other
                    .move_task(&caller, &key, command, None)
                    .await
                    .map(|_| ())
            } else {
                other
                    .rebalance_column(TaskStatus::Todo)
                    .await
                    .map_err(TasksError::from)
            }
        });
        tokio::time::timeout(std::time::Duration::from_secs(10),async {
            loop {
                let blocked:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND wait_event='advisory')").fetch_one(test.admin()).await.unwrap();
                if blocked {break} tokio::task::yield_now().await;
            }
        }).await.unwrap();
        if rebalance_first {
            s.rebalance_in(&mut held, &cx, TaskStatus::Todo)
                .await
                .unwrap();
        } else {
            s.move_in(
                &mut held,
                &cx,
                repo::Which::Id(moved.id.as_uuid()),
                input,
                None,
                None,
            )
            .await
            .unwrap();
        }
        held.commit().await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), waiting)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let ranks: Vec<(Uuid, String)> =
            sqlx::query_as("SELECT id,rank FROM tasks.task ORDER BY rank")
                .fetch_all(test.admin())
                .await
                .unwrap();
        assert_eq!(ranks[0].0, anchor.id.as_uuid());
        assert_eq!(ranks[1].0, moved.id.as_uuid());
        assert!(ranks[0].1 < ranks[1].1);
    }
}
