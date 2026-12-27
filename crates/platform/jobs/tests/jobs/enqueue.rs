//! `Jobs::enqueue` in a module's transaction (plan T4).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::Duration;

use jiff::SignedDuration;
use serde_json::{Value, json};
use sqlx::{Row, query, query_scalar};
use support::{Env, env};
use wrapt_core::HasErrorCode;
use wrapt_core::time::Clock;
use wrapt_db::Tx;
use wrapt_fixture_widgets::SCHEMA as WIDGETS;
use wrapt_jobs::{Enqueued, JobDraft, JobId, JobsError};

async fn enqueue(env: &Env, draft: JobDraft) -> Result<Enqueued, JobsError> {
    let mut tx = Tx::begin(&env.db, WIDGETS, &env.cx).await.unwrap();
    let out = env.jobs.enqueue(&mut tx, draft).await?;
    tx.commit().await.unwrap();
    Ok(out)
}

async fn count(env: &Env) -> i64 {
    query_scalar("SELECT count(*) FROM jobs.job")
        .fetch_one(env.test.admin())
        .await
        .unwrap()
}

async fn seq(env: &Env, id: JobId) -> Option<i64> {
    query_scalar("SELECT ordering_seq FROM jobs.job WHERE id = $1")
        .bind(id.as_uuid())
        .fetch_one(env.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn enqueue_writes_one_row_with_every_column() {
    let env = env().await;
    let Enqueued::New(id) = enqueue(&env, JobDraft::new("fx.ok", &json!({"widget": 7})))
        .await
        .unwrap()
    else {
        panic!("expected a new job")
    };
    let row = sqlx::query(
        "SELECT queue, kind, args, state, priority, attempt, max_attempts, run_at::text AS run_at, \
           unique_key, ordering_key, ordering_seq, schedule_name, progress, lease_until::text AS lease_until, \
           worker_id, cancel_requested, actor, errors, correlation_id, created_at::text AS created_at, \
           updated_at::text AS updated_at, finished_at::text AS finished_at FROM jobs.job WHERE id = $1",
    )
    .bind(id.as_uuid())
    .fetch_one(env.test.admin())
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>("queue"), "default");
    assert_eq!(row.get::<String, _>("kind"), "fx.ok");
    assert_eq!(row.get::<Value, _>("args"), json!({"widget": 7}));
    assert_eq!(row.get::<String, _>("state"), "available");
    assert_eq!(row.get::<i16, _>("priority"), 2);
    assert_eq!(row.get::<i64, _>("attempt"), 0);
    assert_eq!(row.get::<i64, _>("max_attempts"), 3);
    assert_eq!(row.get::<String, _>("run_at"), "2026-10-20 13:06:11+00");
    for nullable in [
        "unique_key",
        "ordering_key",
        "schedule_name",
        "lease_until",
        "worker_id",
        "finished_at",
    ] {
        assert_eq!(row.get::<Option<String>, _>(nullable), None, "{nullable}");
    }
    assert_eq!(row.get::<Option<i64>, _>("ordering_seq"), None);
    assert_eq!(row.get::<Option<Value>, _>("progress"), None);
    assert!(!row.get::<bool, _>("cancel_requested"));
    assert_eq!(
        row.get::<Value, _>("actor"),
        serde_json::to_value(env.cx.actor()).unwrap()
    );
    assert_eq!(row.get::<Value, _>("errors"), json!([]));
    assert_eq!(
        row.get::<uuid::Uuid, _>("correlation_id"),
        env.cx.correlation_id().as_uuid()
    );
    assert_eq!(row.get::<String, _>("created_at"), "2026-10-20 13:06:11+00");
    assert_eq!(row.get::<String, _>("updated_at"), "2026-10-20 13:06:11+00");
}

#[tokio::test]
async fn a_rolled_back_transaction_leaves_no_job() {
    let env = env().await;
    let mut tx = Tx::begin(&env.db, WIDGETS, &env.cx).await.unwrap();
    env.jobs
        .enqueue(
            &mut tx,
            JobDraft::new("fx.ok", &json!({}))
                .unique_key("k")
                .ordering_key("o"),
        )
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(count(&env).await, 0);
    // The unique key is free again.
    let out = enqueue(&env, JobDraft::new("fx.ok", &json!({})).unique_key("k"))
        .await
        .unwrap();
    assert!(matches!(out, Enqueued::New(_)));
}

#[tokio::test]
async fn bad_drafts_are_refused() {
    let env = env().await;
    let ok = || JobDraft::new("fx.ok", &json!({}));
    assert!(matches!(
        enqueue(&env, JobDraft::new("fx.nope", &json!({}))).await,
        Err(JobsError::UnknownKind(k)) if k == "fx.nope"
    ));
    assert!(matches!(
        enqueue(&env, ok().queue("nowhere")).await,
        Err(JobsError::UnknownQueue(q)) if q == "nowhere"
    ));
    assert!(matches!(
        enqueue(&env, ok().priority(5)).await,
        Err(JobsError::Invalid(_))
    ));
    assert!(matches!(
        enqueue(&env, ok().max_attempts(0)).await,
        Err(JobsError::Invalid(_))
    ));
    for not_object in [json!([1, 2]), json!("s"), json!(3), json!(null)] {
        assert!(matches!(
            enqueue(&env, JobDraft::new("fx.ok", &not_object)).await,
            Err(JobsError::Invalid(_))
        ));
    }
    let big = json!({"blob": "x".repeat(64 * 1024)});
    let e = enqueue(&env, JobDraft::new("fx.ok", &big))
        .await
        .unwrap_err();
    assert!(matches!(e, JobsError::Invalid(_)), "{e}");
    assert_eq!(e.error_code(), wrapt_core::ErrorCode::ValidationFailed);
    let almost = json!({"blob": "x".repeat(60 * 1024)});
    enqueue(&env, JobDraft::new("fx.ok", &almost))
        .await
        .unwrap();
    let long = "k".repeat(201);
    assert!(matches!(
        enqueue(&env, ok().unique_key(&long)).await,
        Err(JobsError::Invalid(_))
    ));
    assert!(matches!(
        enqueue(&env, ok().ordering_key(&long)).await,
        Err(JobsError::Invalid(_))
    ));
    assert!(matches!(
        enqueue(&env, ok().unique_key("")).await,
        Err(JobsError::Invalid(_))
    ));
    enqueue(&env, ok().unique_key(&"k".repeat(200)))
        .await
        .unwrap();
    // Nothing from the refused drafts was written.
    assert_eq!(count(&env).await, 2);
}

#[tokio::test]
async fn an_unserialisable_args_value_is_refused() {
    use std::collections::BTreeMap;
    let env = env().await;
    // A map with non-string keys cannot become a JSON object.
    let bad: BTreeMap<(u8, u8), u8> = BTreeMap::from([((1, 2), 3)]);
    assert!(matches!(
        enqueue(&env, JobDraft::new("fx.ok", &bad)).await,
        Err(JobsError::Invalid(_))
    ));
}

#[tokio::test]
async fn delay_and_run_at_set_the_run_time_and_the_queue_and_priority_apply() {
    let env = env().await;
    let a = enqueue(
        &env,
        JobDraft::new("fx.ok", &json!({})).delay(Duration::from_secs(90)),
    )
    .await
    .unwrap()
    .id();
    let at = env
        .clock
        .now()
        .as_jiff()
        .checked_add(SignedDuration::from_hours(5))
        .unwrap();
    let b = enqueue(
        &env,
        JobDraft::new("fx.ok", &json!({}))
            .run_at(at.into())
            .queue("bulk")
            .priority(0)
            .max_attempts(9),
    )
    .await
    .unwrap()
    .id();
    let run_at = |id: JobId| {
        let pool = env.test.admin().clone();
        async move {
            sqlx::query_as::<_, (String, String, i16, i64)>(
                "SELECT run_at::text, queue, priority, max_attempts FROM jobs.job WHERE id = $1",
            )
            .bind(id.as_uuid())
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert_eq!(
        run_at(a).await,
        (
            "2026-10-20 13:07:41+00".to_owned(),
            "default".to_owned(),
            2,
            3
        )
    );
    assert_eq!(
        run_at(b).await,
        ("2026-10-20 18:06:11+00".to_owned(), "bulk".to_owned(), 0, 9)
    );
}

#[tokio::test]
async fn the_unique_key_dedupes_while_the_first_job_is_pending_or_running() {
    let env = env().await;
    let pool = env.test.admin();
    let draft = || JobDraft::new("fx.ok", &json!({})).unique_key("same");
    let first = match enqueue(&env, draft()).await.unwrap() {
        Enqueued::New(id) => id,
        other @ Enqueued::Existing(_) => panic!("{other:?}"),
    };
    for state in ["available", "retryable", "running"] {
        query("UPDATE jobs.job SET state = $1 WHERE id = $2")
            .bind(state)
            .bind(first.as_uuid())
            .execute(pool)
            .await
            .unwrap();
        assert_eq!(
            enqueue(&env, draft()).await.unwrap(),
            Enqueued::Existing(first),
            "{state}"
        );
    }
    assert_eq!(count(&env).await, 1);
    query("UPDATE jobs.job SET state = 'completed', finished_at = now() WHERE id = $1")
        .bind(first.as_uuid())
        .execute(pool)
        .await
        .unwrap();
    let second = enqueue(&env, draft()).await.unwrap();
    assert!(matches!(second, Enqueued::New(id) if id != first));
    assert_eq!(count(&env).await, 2);
}

#[tokio::test]
async fn two_transactions_enqueueing_one_key_end_with_one_job() {
    let env = env().await;
    let draft = || JobDraft::new("fx.ok", &json!({})).unique_key("race");
    let mut tx1 = Tx::begin(&env.db, WIDGETS, &env.cx).await.unwrap();
    let first = env.jobs.enqueue(&mut tx1, draft()).await.unwrap();
    let Enqueued::New(first_id) = first else {
        panic!("{first:?}")
    };
    // The second enqueue waits on the first's uncommitted row.
    let (jobs, db, cx) = (env.jobs.clone(), env.db.clone(), env.cx.clone());
    let second = tokio::spawn(async move {
        let mut tx2 = Tx::begin(&db, WIDGETS, &cx).await.unwrap();
        let out = jobs.enqueue(&mut tx2, draft()).await.unwrap();
        tx2.commit().await.unwrap();
        out
    });
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        !second.is_finished(),
        "the second enqueue waits for the first transaction"
    );
    tx1.commit().await.unwrap();
    let out = tokio::time::timeout(Duration::from_secs(30), second)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out, Enqueued::Existing(first_id));
    assert_eq!(count(&env).await, 1);
}

#[tokio::test]
async fn a_holder_that_finishes_between_the_conflict_and_the_select_is_retried() {
    let env = env().await;
    let pool = env.test.admin();
    // The job the draft collides with. `attempt = 99` marks it for the trigger below.
    query(
        "INSERT INTO jobs.job (id, queue, kind, args, state, attempt, run_at, unique_key, actor, \
           correlation_id, created_at, updated_at) \
         VALUES (gen_random_uuid(), 'default', 'fx.ok', '{}', 'available', 99, now(), 'race', '{}', \
           gen_random_uuid(), now(), now())",
    )
    .execute(pool)
    .await
    .unwrap();
    // A statement-level trigger runs at the end of the module's INSERT, even when the insert did
    // nothing, and completes the holder: the conflicting insert is followed by a select that
    // finds no pending job, so the enqueue must insert again.
    sqlx::raw_sql(
        "CREATE FUNCTION public.finish_holder() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER AS $f$ \
         BEGIN \
           IF current_setting('role') = 'harness_fx_widgets' THEN \
             UPDATE jobs.job SET state = 'completed', finished_at = now() \
             WHERE unique_key = 'race' AND state = 'available' AND attempt = 99; \
           END IF; \
           RETURN NULL; \
         END $f$; \
         CREATE TRIGGER finish_holder AFTER INSERT ON jobs.job FOR EACH STATEMENT EXECUTE FUNCTION public.finish_holder();",
    )
    .execute(pool)
    .await
    .unwrap();
    let out = enqueue(&env, JobDraft::new("fx.ok", &json!({})).unique_key("race"))
        .await
        .unwrap();
    assert!(matches!(out, Enqueued::New(_)), "{out:?}");
    let states: Vec<(String, i64)> = sqlx::query_as(
        "SELECT state, attempt FROM jobs.job WHERE unique_key = 'race' ORDER BY attempt DESC",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(
        states,
        [("completed".to_owned(), 99), ("available".to_owned(), 0)]
    );
}

#[tokio::test]
async fn ordering_positions_follow_commit_order_and_jobs_without_a_key_have_none() {
    let env = env().await;
    let draft = |key: &str| JobDraft::new("fx.ok", &json!({})).ordering_key(key);
    let a = enqueue(&env, draft("K")).await.unwrap().id();
    let b = enqueue(&env, draft("K")).await.unwrap().id();
    let c = enqueue(&env, draft("K")).await.unwrap().id();
    let other = enqueue(&env, draft("L")).await.unwrap().id();
    let plain = enqueue(&env, JobDraft::new("fx.ok", &json!({})))
        .await
        .unwrap()
        .id();
    assert_eq!(
        [seq(&env, a).await, seq(&env, b).await, seq(&env, c).await],
        [Some(1), Some(2), Some(3)]
    );
    assert_eq!(seq(&env, other).await, Some(1));
    assert_eq!(seq(&env, plain).await, None);
}

#[tokio::test]
async fn an_open_transaction_holds_the_key_so_the_next_position_follows_its_commit() {
    let env = env().await;
    let draft = || JobDraft::new("fx.ok", &json!({})).ordering_key("K");
    let mut tx1 = Tx::begin(&env.db, WIDGETS, &env.cx).await.unwrap();
    let first = env.jobs.enqueue(&mut tx1, draft()).await.unwrap().id();
    let (jobs, db, cx) = (env.jobs.clone(), env.db.clone(), env.cx.clone());
    let second = tokio::spawn(async move {
        let mut tx2 = Tx::begin(&db, WIDGETS, &cx).await.unwrap();
        let id = jobs.enqueue(&mut tx2, draft()).await.unwrap().id();
        tx2.commit().await.unwrap();
        id
    });
    // The key's other keys are not blocked.
    enqueue(
        &env,
        JobDraft::new("fx.ok", &json!({})).ordering_key("other"),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        !second.is_finished(),
        "the second enqueuer waits for the open transaction"
    );
    tx1.commit().await.unwrap();
    let second = tokio::time::timeout(Duration::from_secs(30), second)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(seq(&env, first).await, Some(1));
    assert_eq!(seq(&env, second).await, Some(2));
}

#[tokio::test]
async fn after_purging_the_newest_rows_a_new_job_still_goes_behind_every_retained_one() {
    let env = env().await;
    let draft = || JobDraft::new("fx.ok", &json!({})).ordering_key("K");
    let mut ids = Vec::new();
    for _ in 0..3 {
        ids.push(enqueue(&env, draft()).await.unwrap().id());
    }
    // Purge the job with the highest position, and finish the first.
    query("DELETE FROM jobs.job WHERE id = $1")
        .bind(ids[2].as_uuid())
        .execute(env.test.admin())
        .await
        .unwrap();
    query("UPDATE jobs.job SET state = 'completed', finished_at = now() WHERE id = $1")
        .bind(ids[0].as_uuid())
        .execute(env.test.admin())
        .await
        .unwrap();
    let fresh = enqueue(&env, draft()).await.unwrap().id();
    // Positions of purged rows may repeat, but a new job is above every retained row.
    let max_retained: i64 = query_scalar(
        "SELECT max(ordering_seq) FROM jobs.job WHERE ordering_key = 'K' AND id <> $1",
    )
    .bind(fresh.as_uuid())
    .fetch_one(env.test.admin())
    .await
    .unwrap();
    assert_eq!(max_retained, 2);
    assert!(seq(&env, fresh).await.unwrap() > max_retained);
}

#[tokio::test]
async fn an_ordered_enqueue_in_a_stricter_isolation_level_is_refused() {
    let env = env().await;
    for level in ["REPEATABLE READ", "SERIALIZABLE"] {
        let mut tx = Tx::begin(&env.db, WIDGETS, &env.cx).await.unwrap();
        query(sqlx::AssertSqlSafe(format!(
            "SET TRANSACTION ISOLATION LEVEL {level}"
        )))
        .execute(&mut *tx)
        .await
        .unwrap();
        let err = env
            .jobs
            .enqueue(
                &mut tx,
                JobDraft::new("fx.ok", &json!({})).ordering_key("K"),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(&err, JobsError::Invalid(m) if m.contains("READ COMMITTED")),
            "{level}: {err}"
        );
        // Without an ordering key the isolation level does not matter.
        env.jobs
            .enqueue(&mut tx, JobDraft::new("fx.ok", &json!({})))
            .await
            .unwrap();
        tx.rollback().await.unwrap();
    }
    assert_eq!(count(&env).await, 0);
}
