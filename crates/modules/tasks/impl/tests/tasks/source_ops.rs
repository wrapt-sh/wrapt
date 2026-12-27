//! `set_source_acl` and `cancel_by_source`: what a source module (Campaigns) asks of Tasks.

use crate::support::{Fx, create, member, user};
use serde_json::json;
use wrapt_core::Ctx;
use wrapt_tasks_api::{SourceAcl, TaskStatus, TaskVisibility, TasksError};

fn system(fx: &Fx) -> Ctx {
    Ctx::system("tasks.source_ops", fx.clock.clone())
}

async fn task_of(fx: &Fx, source: &str, patch: serde_json::Value) -> wrapt_tasks_api::Task {
    let cx = fx.cx(member(1));
    let mut input = create("Starter task");
    if let Some(a) = patch.get("assignee") {
        input.assignee_id = serde_json::from_value(a.clone()).unwrap();
    }
    let task = fx.service.create(&cx, input).await.unwrap();
    sqlx::query("UPDATE tasks.task SET source_ref = $2 WHERE number = $1")
        .bind(task.key.trim_start_matches("T-").parse::<i64>().unwrap())
        .bind(source)
        .execute(fx.test.admin())
        .await
        .unwrap();
    task
}

fn restricted(ids: &[u128]) -> SourceAcl {
    SourceAcl {
        visibility: TaskVisibility::Restricted,
        principals: ids.iter().map(|n| user(*n).as_uuid()).collect(),
    }
}

#[tokio::test]
async fn the_source_acl_narrows_a_task_and_org_restores_it() {
    let fx = Fx::new().await;
    let task = task_of(&fx, "MC-1", json!({"assignee": user(4)})).await;
    let sys = system(&fx);

    let narrowed = fx
        .service
        .set_source_acl(&sys, &task.key, "MC-1", restricted(&[1, 2]))
        .await
        .unwrap();
    assert_eq!(narrowed.visibility, TaskVisibility::Restricted);
    assert!(
        narrowed.assignee_id.is_none(),
        "a reader who lost access is unassigned"
    );
    assert!(matches!(
        fx.service.get(&fx.cx(member(4)), &task.key).await,
        Err(TasksError::NotFound)
    ));
    assert!(fx.service.get(&fx.cx(member(2)), &task.key).await.is_ok());

    let events = fx.events("tasks.task.visibility_changed").await.len();
    fx.service
        .set_source_acl(&sys, &task.key, "MC-1", restricted(&[2, 1]))
        .await
        .unwrap();
    assert_eq!(
        fx.events("tasks.task.visibility_changed").await.len(),
        events,
        "repeating the same ACL changes nothing"
    );

    let org = SourceAcl {
        visibility: TaskVisibility::Org,
        principals: vec![],
    };
    fx.service
        .set_source_acl(&sys, &task.key, "MC-1", org)
        .await
        .unwrap();
    assert!(fx.service.get(&fx.cx(member(4)), &task.key).await.is_ok());
}

#[tokio::test]
async fn the_source_acl_is_platform_only_and_only_for_the_tasks_own_source() {
    let fx = Fx::new().await;
    let task = task_of(&fx, "MC-1", json!({})).await;
    assert!(matches!(
        fx.service
            .set_source_acl(&fx.cx(member(1)), &task.key, "MC-1", restricted(&[1]))
            .await,
        Err(TasksError::Forbidden)
    ));
    assert!(matches!(
        fx.service
            .set_source_acl(&system(&fx), &task.key, "MC-2", restricted(&[1]))
            .await,
        Err(TasksError::Invalid(_))
    ));
}

#[tokio::test]
async fn cancel_by_source_cancels_open_tasks_of_that_source_only() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let open = task_of(&fx, "MC-1", json!({})).await;
    let started = task_of(&fx, "MC-1", json!({})).await;
    let done = task_of(&fx, "MC-1", json!({})).await;
    let other = task_of(&fx, "MC-2", json!({})).await;
    let patch = |status: &str| serde_json::from_value(json!({"status": status})).unwrap();
    fx.service
        .update(&cx, &started.key, patch("in_progress"), None)
        .await
        .unwrap();
    fx.service
        .update(&cx, &done.key, patch("done"), None)
        .await
        .unwrap();

    let sys = system(&fx);
    let out = fx
        .service
        .cancel_by_source(&sys, "MC-1", user(2))
        .await
        .unwrap();
    assert_eq!((out.canceled, out.open), (2, 0));
    for (t, want) in [
        (&open, TaskStatus::Canceled),
        (&started, TaskStatus::Canceled),
        (&done, TaskStatus::Done),
        (&other, TaskStatus::Todo),
    ] {
        let got = fx.service.get(&cx, &t.key).await.unwrap();
        assert_eq!(got.status, want, "{}", t.key);
    }
    let by: uuid::Uuid = sqlx::query_scalar("SELECT updated_by FROM tasks.task WHERE number = $1")
        .bind(open.key.trim_start_matches("T-").parse::<i64>().unwrap())
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        by,
        user(2).as_uuid(),
        "cancelled as the person who stopped it"
    );

    let again = fx
        .service
        .cancel_by_source(&sys, "MC-1", user(2))
        .await
        .unwrap();
    assert_eq!((again.canceled, again.open), (0, 0));
    assert!(matches!(
        fx.service.cancel_by_source(&cx, "MC-1", user(1)).await,
        Err(TasksError::Forbidden)
    ));
}

#[tokio::test]
async fn cancel_by_source_withdraws_untriaged_suggestions() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut input = create("Suggested starter task");
    input.mode = Some(wrapt_tasks_api::Mode::Suggest);
    let task = fx.service.create(&cx, input).await.unwrap();
    assert_eq!(task.status, TaskStatus::Suggested);
    sqlx::query("UPDATE tasks.task SET source_ref = 'MC-1' WHERE number = $1")
        .bind(task.key.trim_start_matches("T-").parse::<i64>().unwrap())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let out = fx
        .service
        .cancel_by_source(&system(&fx), "MC-1", user(1))
        .await
        .unwrap();
    assert_eq!((out.canceled, out.open), (1, 0));
}

#[tokio::test]
async fn the_tasks_of_a_source_include_archived_ones_and_leave_out_deleted_ones() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let live = task_of(&fx, "MC-1", json!({})).await;
    let archived = task_of(&fx, "MC-1", json!({})).await;
    let deleted = task_of(&fx, "MC-1", json!({})).await;
    let other = task_of(&fx, "MC-2", json!({})).await;
    fx.service.archive(&cx, &archived.key, None).await.unwrap();
    fx.service.delete(&cx, &deleted.key, None).await.unwrap();

    let sys = system(&fx);
    let keys = fx.service.source_task_keys(&sys, "MC-1").await.unwrap();
    assert_eq!(keys, [live.key.clone(), archived.key.clone()]);
    assert!(!keys.contains(&other.key));
    assert!(matches!(
        fx.service.source_task_keys(&cx, "MC-1").await,
        Err(TasksError::Forbidden)
    ));
    // An archived task takes the source's access like any other.
    let narrowed = fx
        .service
        .set_source_acl(&sys, &archived.key, "MC-1", restricted(&[1]))
        .await
        .unwrap();
    assert_eq!(narrowed.visibility, TaskVisibility::Restricted);
    assert!(matches!(
        fx.service.get(&fx.cx(member(4)), &archived.key).await,
        Err(TasksError::NotFound)
    ));
}

#[tokio::test]
async fn cancel_by_source_rechecks_the_task_under_its_lock() {
    let fx = Fx::new().await;
    let open = task_of(&fx, "MC-1", json!({})).await;
    let number = open.key.trim_start_matches("T-").parse::<i64>().unwrap();
    // Someone holds the task while the cancel runs: the cancel has selected it as open and
    // waits for the lock; the holder completes the task and lets go.
    let mut hold = fx.test.admin().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM tasks.task WHERE number = $1 FOR UPDATE")
        .bind(number)
        .fetch_one(&mut *hold)
        .await
        .unwrap();
    let service = fx.service.clone();
    let sys = system(&fx);
    let cancel = tokio::spawn(async move { service.cancel_by_source(&sys, "MC-1", user(2)).await });
    let mut waiting = false;
    for _ in 0..200 {
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE wait_event_type = 'Lock' AND datname = current_database()",
        )
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
        if n > 0 {
            waiting = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(waiting, "the cancel never reached the task's lock");
    sqlx::query(
        "UPDATE tasks.task SET status = 'done', completed_at = now(), version = version + 1 WHERE number = $1",
    )
    .bind(number)
    .execute(&mut *hold)
    .await
    .unwrap();
    hold.commit().await.unwrap();
    let out = cancel.await.unwrap().unwrap();
    assert_eq!(
        (out.canceled, out.open),
        (0, 0),
        "a finished task is not touched"
    );
    let got = fx.service.get(&fx.cx(member(1)), &open.key).await.unwrap();
    assert_eq!(got.status, TaskStatus::Done);
}
