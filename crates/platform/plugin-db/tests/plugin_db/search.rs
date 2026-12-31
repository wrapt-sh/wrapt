//! The queue of records whose documents the search index reads again.

use sqlx::PgPool;
use uuid::Uuid;

use crate::support::*;

async fn queue(pool: &PgPool, module: &str, ids: &[Uuid]) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT wrapt_api_v1.search_queue($1, $2)")
        .bind(module)
        .bind(ids)
        .execute(pool)
        .await
        .map(drop)
}

type Row = (String, Uuid, bool, Vec<String>, i64);

async fn waiting(w: &World) -> Vec<Row> {
    sqlx::query_as(
        "SELECT module, entity_id, itself, events, attempts FROM search.queue ORDER BY 1, 2",
    )
    .fetch_all(w.db.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn a_record_waits_once_and_starts_again_when_it_changed() {
    let w = world().await;
    let task = record(&w.tasks, "T", "Plan the launch").await;
    queue(&w.tasks, "tasks", &[task, task]).await.unwrap();
    assert_eq!(
        waiting(&w).await,
        [("tasks".to_owned(), task, true, vec![], 0)]
    );
    let turn = "SELECT turn FROM search.queue";
    let before: Uuid = sqlx::query_scalar(turn)
        .fetch_one(w.db.admin())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE search.queue SET attempts = 3, due_at = 'infinity', last_error = 'timeout'",
    )
    .execute(w.db.admin())
    .await
    .unwrap();
    for event in ["tasks.task.moved", "tasks.task.moved", "tasks.task.updated"] {
        sqlx::query("SELECT wrapt_api_v1.search_queue('tasks', $1, $2)")
            .bind([task])
            .bind(event)
            .execute(&w.tasks)
            .await
            .unwrap();
    }
    let events = ["tasks.task.moved", "tasks.task.updated"].map(str::to_owned);
    assert_eq!(
        waiting(&w).await,
        [("tasks".to_owned(), task, true, events.to_vec(), 0)]
    );
    let (after, due): (Uuid, bool) =
        sqlx::query_as("SELECT turn, due_at <= clock_timestamp() FROM search.queue")
            .fetch_one(w.db.admin())
            .await
            .unwrap();
    assert!(before != after && due);
}

#[tokio::test]
async fn a_plugin_queues_only_its_own_records() {
    let w = world().await;
    let task = record(&w.tasks, "T", "Plan the launch").await;
    let note = record(&w.notes, "N", "Secret").await;
    for (module, ids) in [
        ("tasks", vec![note]),
        ("tasks", vec![task, note]),
        ("tasks", vec![Uuid::now_v7()]),
        ("notes", vec![note]),
        ("notes", vec![task]),
    ] {
        assert_eq!(
            code(queue(&w.tasks, module, &ids).await),
            REFUSED,
            "{module}"
        );
    }
    assert_eq!(waiting(&w).await, []);
    let read = sqlx::query("SELECT * FROM search.queue")
        .execute(&w.tasks)
        .await;
    assert_eq!(code(read), REFUSED);
}
