//! A run's content ACL and its content come from one snapshot. A run that is queued
//! when the reader checks the ACL has none; if `prepare` commits the owner-only ACL and the
//! first private content between the check and the content query, a second statement under
//! READ COMMITTED would return it to a reader who is not on the ACL.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;
use wrapt_loops::{Hooks, SyncHook};

use super::support::{Fx, digest_def, member, user};

/// Commits, once, what `prepare` commits when it starts the run.
fn prepare_commits(pool: Arc<OnceLock<PgPool>>) -> SyncHook {
    let done = Arc::new(AtomicBool::new(false));
    Arc::new(move |run_id: Uuid| {
        let pool = pool.clone();
        let done = done.clone();
        Box::pin(async move {
            if done.swap(true, Ordering::SeqCst) {
                return;
            }
            let pool = pool.get().expect("the pool is set").clone();
            sqlx::query(
                "UPDATE loops.run SET status = 'running', started_at = now(), content_acl = $2
                 WHERE id = $1",
            )
            .bind(run_id)
            .bind(vec![user(1).as_uuid()])
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO loops.run_event (run_id, seq, at, kind, payload)
                 VALUES ($1, 1, now(), 'private', $2)",
            )
            .bind(run_id)
            .bind(json!({"secret": "owner only"}))
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO loops.output (id, run_id, kind, idempotency_key, state, preview,
                                           created_at, updated_at)
                 VALUES ($1, $2, 'run_report', $3, 'recorded', $4, now(), now())",
            )
            .bind(Uuid::now_v7())
            .bind(run_id)
            .bind(format!("race-{run_id}"))
            .bind(json!({"secret": "owner only"}))
            .execute(&pool)
            .await
            .unwrap();
        })
    })
}

async fn racing_fx() -> (Fx, String) {
    let pool = Arc::new(OnceLock::new());
    let f = Fx::with_hooks(Hooks {
        after_run_check: Some(prepare_commits(pool.clone())),
        ..Hooks::default()
    })
    .await;
    pool.set(f.test.admin().clone()).unwrap();
    let key = f.create("Fictional digest", digest_def()).await.loop_.key;
    f.publish(&key).await;
    f.drain().await;
    // A queued run: nothing has been drained since.
    f.service
        .run(
            &f.cx(member(1)),
            &key,
            wrapt_loops_api::RunLoop {
                mode: wrapt_loops_api::RunMode::Normal,
                version: wrapt_loops_api::RunVersion::Current,
            },
        )
        .await
        .unwrap();
    (f, key)
}

#[tokio::test]
async fn a_run_that_starts_between_the_acl_check_and_the_log_read_leaks_no_events() {
    let (f, key) = racing_fx().await;
    let other = f.cx(member(2));
    let events = f
        .service
        .run_events(&other, &key, 1, None, None)
        .await
        .unwrap();
    assert!(events.is_empty(), "leaked: {events:?}");
}

#[tokio::test]
async fn a_run_that_starts_between_the_acl_check_and_the_preview_read_leaks_no_previews() {
    let (f, key) = racing_fx().await;
    let other = f.cx(member(2));
    let detail = f.service.get_run(&other, &key, 1).await.unwrap();
    assert_eq!(detail.outputs.len(), 0, "the snapshot predates the output");
    // And a reader who is on the ACL sees it once the run has started.
    let owner = f.cx(member(1));
    let detail = f.service.get_run(&owner, &key, 1).await.unwrap();
    assert_eq!(detail.outputs.len(), 1);
}
