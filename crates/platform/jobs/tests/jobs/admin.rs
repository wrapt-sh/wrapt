//! The admin functions (plan D10, T9): cancel, retry, pause and resume, get and list.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::json;
use sqlx::query;
use support::fixtures::{Guard, WEnv, plus, wenv};
use wrapt_core::time::Clock;
use wrapt_jobs::{JobDraft, JobFilter, JobId, JobState, JobsError};

/// An enqueued job with its kind and queue.
type Listed = (JobId, &'static str, &'static str);

async fn set_state(w: &WEnv, id: JobId, state: &str) {
    query(
        "UPDATE jobs.job SET state = $2, attempt = GREATEST(attempt, 1), \
           finished_at = CASE WHEN $2 IN ('completed', 'cancelled', 'discarded') THEN run_at END \
         WHERE id = $1",
    )
    .bind(id.as_uuid())
    .bind(state)
    .execute(w.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn cancelling_an_available_or_retryable_job_cancels_it_at_once() {
    let w = wenv().await;
    let (db, cx) = (&w.env.db, &w.env.cx);
    let available = w.enqueue_kind("fx.ok").await;
    let retryable = w.enqueue_kind("fx.ok").await;
    set_state(&w, retryable, "retryable").await;
    for id in [available, retryable] {
        support::fixtures::advance(w.clock(), 5);
        assert_eq!(
            w.jobs().cancel(db, cx, id).await.unwrap(),
            JobState::Cancelled
        );
        let row = w.row(id).await;
        assert_eq!(row.state, "cancelled");
        assert_eq!(row.finished_at, Some(w.clock().now()));
    }
    // A cancelled job is never claimed.
    assert_eq!(
        w.worker(&Guard::trusting())
            .run_once()
            .await
            .unwrap()
            .claimed,
        0
    );
}

#[tokio::test]
async fn cancelling_a_final_job_is_an_invalid_state_and_an_unknown_one_is_not_found() {
    let w = wenv().await;
    let (db, cx) = (&w.env.db, &w.env.cx);
    for state in ["completed", "cancelled", "discarded"] {
        let id = w.enqueue_kind("fx.ok").await;
        set_state(&w, id, state).await;
        let e = w.jobs().cancel(db, cx, id).await.unwrap_err();
        assert!(
            matches!(&e, JobsError::InvalidState { state: s } if s.as_str() == state),
            "{state}: {e:?}"
        );
        assert_eq!(w.row(id).await.state, state);
    }
    let e = w.jobs().cancel(db, cx, JobId::new()).await.unwrap_err();
    assert!(matches!(e, JobsError::NotFound), "{e:?}");
}

#[tokio::test]
async fn retrying_a_discarded_job_allows_one_more_attempt_and_the_worker_runs_it() {
    let w = wenv().await;
    let (db, cx) = (&w.env.db, &w.env.cx);
    let id = w
        .enqueue(JobDraft::new("fx.ok", &json!({})).max_attempts(1))
        .await;
    set_state(&w, id, "discarded").await;
    support::fixtures::advance(w.clock(), 3600);
    w.jobs().retry(db, cx, id).await.unwrap();
    let row = w.row(id).await;
    assert_eq!(row.state, "available");
    assert_eq!((row.attempt, row.max_attempts), (1, 2));
    assert_eq!(row.run_at, w.clock().now());
    assert!(row.finished_at.is_none());
    assert!(!row.cancel_requested);
    let r = w.worker(&Guard::trusting()).run_once().await.unwrap();
    assert_eq!((r.claimed, r.completed), (1, 1));
    let row = w.row(id).await;
    assert_eq!((row.state.as_str(), row.attempt), ("completed", 2));
}

#[tokio::test]
async fn retrying_keeps_a_larger_max_attempts_and_clears_a_cancellation_request() {
    let w = wenv().await;
    let (db, cx) = (&w.env.db, &w.env.cx);
    let id = w
        .enqueue(JobDraft::new("fx.ok", &json!({})).max_attempts(9))
        .await;
    set_state(&w, id, "cancelled").await;
    query("UPDATE jobs.job SET cancel_requested = true WHERE id = $1")
        .bind(id.as_uuid())
        .execute(w.admin())
        .await
        .unwrap();
    w.jobs().retry(db, cx, id).await.unwrap();
    let row = w.row(id).await;
    assert_eq!((row.state.as_str(), row.max_attempts), ("available", 9));
    assert!(!row.cancel_requested);
    // A retryable job can be brought forward too.
    let later = w
        .enqueue(JobDraft::new("fx.ok", &json!({})).delay(std::time::Duration::from_secs(600)))
        .await;
    set_state(&w, later, "retryable").await;
    w.jobs().retry(db, cx, later).await.unwrap();
    assert_eq!(w.row(later).await.run_at, w.clock().now());
}

#[tokio::test]
async fn retrying_a_completed_available_or_running_job_is_an_invalid_state() {
    let w = wenv().await;
    let (db, cx) = (&w.env.db, &w.env.cx);
    for state in ["completed", "available", "running"] {
        let id = w.enqueue_kind("fx.ok").await;
        if state != "available" {
            query(
                "UPDATE jobs.job SET state = $2, \
                   worker_id = CASE WHEN $2 = 'running' THEN 'w' END, \
                   lease_until = CASE WHEN $2 = 'running' THEN run_at END WHERE id = $1",
            )
            .bind(id.as_uuid())
            .bind(state)
            .execute(w.admin())
            .await
            .unwrap();
        }
        let before = w.row(id).await;
        let e = w.jobs().retry(db, cx, id).await.unwrap_err();
        assert!(
            matches!(&e, JobsError::InvalidState { state: s } if s.as_str() == state),
            "{state}: {e:?}"
        );
        assert_eq!(w.row(id).await.max_attempts, before.max_attempts);
    }
    let e = w.jobs().retry(db, cx, JobId::new()).await.unwrap_err();
    assert!(matches!(e, JobsError::NotFound), "{e:?}");
}

#[tokio::test]
async fn retrying_an_older_job_with_an_ordering_key_sends_it_behind_its_successors() {
    let w = wenv().await;
    let (db, cx) = (&w.env.db, &w.env.cx);
    let mut ids = Vec::new();
    for _ in 0..3 {
        ids.push(
            w.enqueue(JobDraft::new("fx.ok", &json!({})).ordering_key("K"))
                .await,
        );
    }
    let other = w
        .enqueue(JobDraft::new("fx.ok", &json!({})).ordering_key("L"))
        .await;
    set_state(&w, ids[0], "discarded").await;
    w.jobs().retry(db, cx, ids[0]).await.unwrap();
    assert_eq!(w.row(ids[0]).await.ordering_seq, Some(4));
    assert_eq!(w.row(ids[1]).await.ordering_seq, Some(2));
    assert_eq!(w.row(other).await.ordering_seq, Some(1));
    // Retrying a middle job after its newer neighbours were purged still goes last.
    set_state(&w, ids[1], "discarded").await;
    query("DELETE FROM jobs.job WHERE id = $1")
        .bind(ids[2].as_uuid())
        .execute(w.admin())
        .await
        .unwrap();
    w.jobs().retry(db, cx, ids[1]).await.unwrap();
    assert_eq!(w.row(ids[1]).await.ordering_seq, Some(5));
    // The worker runs the line in the new order: successors first.
    let worker = w.worker(&Guard::trusting());
    let mut order = Vec::new();
    for _ in 0..4 {
        worker.run_once().await.unwrap();
    }
    for run in w.probe.runs() {
        order.push(run.job_id);
    }
    let k: Vec<JobId> = order.into_iter().filter(|id| *id != other).collect();
    assert_eq!(k, vec![ids[0], ids[1]]);
}

#[tokio::test]
async fn pausing_a_queue_stops_claims_until_it_is_resumed() {
    let w = wenv().await;
    let (db, cx) = (&w.env.db, &w.env.cx);
    let id = w
        .enqueue(JobDraft::new("fx.ok", &json!({})).queue("q1"))
        .await;
    let worker = w.worker(&Guard::trusting());
    w.jobs().pause_queue(db, cx, "q1").await.unwrap();
    assert_eq!(worker.run_once().await.unwrap().claimed, 0);
    assert_eq!(w.row(id).await.state, "available");
    // Pausing twice is fine; other queues are unaffected.
    w.jobs().pause_queue(db, cx, "q1").await.unwrap();
    let other = w
        .enqueue(JobDraft::new("fx.ok", &json!({})).queue("q2"))
        .await;
    assert_eq!(worker.run_once().await.unwrap().completed, 1);
    assert_eq!(w.row(other).await.state, "completed");
    w.jobs().resume_queue(db, cx, "q1").await.unwrap();
    assert_eq!(worker.run_once().await.unwrap().completed, 1);
    assert_eq!(w.row(id).await.state, "completed");
    for f in [true, false] {
        let e = if f {
            w.jobs().pause_queue(db, cx, "nope").await
        } else {
            w.jobs().resume_queue(db, cx, "nope").await
        }
        .unwrap_err();
        assert!(matches!(e, JobsError::UnknownQueue(q) if q == "nope"));
    }
}

#[tokio::test]
async fn get_returns_every_column_of_the_row() {
    let w = wenv().await;
    let (db, cx) = (&w.env.db, &w.env.cx);
    let id = w
        .enqueue(
            JobDraft::new("fx.args", &json!({"n": 7}))
                .queue("q1")
                .priority(1)
                .unique_key("u1")
                .ordering_key("K"),
        )
        .await;
    let row = w.jobs().get(db, cx, id).await.unwrap();
    assert_eq!(row.id, id);
    assert_eq!((row.kind.as_str(), row.queue.as_str()), ("fx.args", "q1"));
    assert_eq!(row.state, JobState::Available);
    assert_eq!((row.priority, row.attempt, row.max_attempts), (1, 0, 3));
    assert_eq!(row.args, json!({"n": 7}));
    assert_eq!(row.unique_key.as_deref(), Some("u1"));
    assert_eq!(row.ordering_key.as_deref(), Some("K"));
    assert_eq!(row.run_at, w.clock().now());
    assert_eq!(
        (row.created_at, row.updated_at),
        (w.clock().now(), w.clock().now())
    );
    assert_eq!(row.errors, json!([]));
    assert!(row.progress.is_none() && row.finished_at.is_none());
    assert!(row.worker_id.is_none() && row.lease_until.is_none());
    assert!(row.schedule_name.is_none() && !row.cancel_requested);
    assert!(row.actor["user_id"].as_str().is_some());
    assert_eq!(Some(row.correlation_id), Some(w.env.cx.correlation_id()));
    let e = w.jobs().get(db, cx, JobId::new()).await.unwrap_err();
    assert!(matches!(e, JobsError::NotFound));
    // A running job shows its worker and lease.
    query(
        "UPDATE jobs.job SET state = 'running', worker_id = 'w1', lease_until = $2 WHERE id = $1",
    )
    .bind(id.as_uuid())
    .bind(plus(w.clock(), 120))
    .execute(w.admin())
    .await
    .unwrap();
    let row = w.jobs().get(db, cx, id).await.unwrap();
    assert_eq!(row.state, JobState::Running);
    assert_eq!(row.worker_id.as_deref(), Some("w1"));
    assert_eq!(row.lease_until, Some(plus(w.clock(), 120)));
}

#[tokio::test]
async fn list_filters_and_pages_newest_first() {
    let w = wenv().await;
    let (db, cx) = (&w.env.db, &w.env.cx);
    let mut all = Vec::new();
    for i in 0..7 {
        let (kind, queue) = if i % 2 == 0 {
            ("fx.ok", "q1")
        } else {
            ("fx.fail", "q2")
        };
        all.push((
            w.enqueue(JobDraft::new(kind, &json!({})).queue(queue))
                .await,
            kind,
            queue,
        ));
    }
    set_state(&w, all[0].0, "completed").await;
    set_state(&w, all[3].0, "discarded").await;
    let newest_first = |keep: &dyn Fn(&Listed, usize) -> bool| -> Vec<JobId> {
        let mut ids: Vec<JobId> = all
            .iter()
            .enumerate()
            .filter(|(i, j)| keep(j, *i))
            .map(|(_, j)| j.0)
            .collect();
        ids.sort_by_key(|id| std::cmp::Reverse(id.as_uuid()));
        ids
    };
    let ids = |rows: Vec<wrapt_jobs::JobRow>| rows.into_iter().map(|r| r.id).collect::<Vec<_>>();
    let list = |filter: JobFilter, after: Option<JobId>, limit: u32| {
        let jobs = w.jobs().clone();
        let (db, cx) = (db.clone(), cx.clone());
        async move { jobs.list(&db, &cx, filter, after, limit).await.unwrap() }
    };

    let everything = ids(list(JobFilter::default(), None, 100).await);
    assert_eq!(everything, newest_first(&|_, _| true));
    let q1 = ids(list(
        JobFilter {
            queue: Some("q1".to_owned()),
            ..JobFilter::default()
        },
        None,
        100,
    )
    .await);
    assert_eq!(q1, newest_first(&|j, _| j.2 == "q1"));
    let fails = ids(list(
        JobFilter {
            kind: Some("fx.fail".to_owned()),
            ..JobFilter::default()
        },
        None,
        100,
    )
    .await);
    assert_eq!(fails, newest_first(&|j, _| j.1 == "fx.fail"));
    let discarded = ids(list(
        JobFilter {
            state: Some(JobState::Discarded),
            ..JobFilter::default()
        },
        None,
        100,
    )
    .await);
    assert_eq!(discarded, vec![all[3].0]);
    let combined = ids(list(
        JobFilter {
            queue: Some("q2".to_owned()),
            state: Some(JobState::Available),
            kind: Some("fx.fail".to_owned()),
        },
        None,
        100,
    )
    .await);
    assert_eq!(combined, newest_first(&|j, i| j.2 == "q2" && i != 3));

    // Paging: three at a time, each page starts after the last id of the previous one.
    let want = newest_first(&|_, _| true);
    let first = ids(list(JobFilter::default(), None, 3).await);
    assert_eq!(first, want[..3]);
    let second = ids(list(JobFilter::default(), first.last().copied(), 3).await);
    assert_eq!(second, want[3..6]);
    let third = ids(list(JobFilter::default(), second.last().copied(), 3).await);
    assert_eq!(third, want[6..]);
    assert!(
        list(JobFilter::default(), third.last().copied(), 3)
            .await
            .is_empty()
    );
    // A limit of zero still returns one row.
    assert_eq!(list(JobFilter::default(), None, 0).await.len(), 1);
}

#[tokio::test]
async fn list_never_returns_more_than_a_hundred_rows() {
    let w = wenv().await;
    query(
        "INSERT INTO jobs.job (id, queue, kind, args, state, attempt, max_attempts, run_at, \
           actor, correlation_id, created_at, updated_at) \
         SELECT gen_random_uuid(), 'default', 'fx.ok', '{}', 'available', 0, 3, now(), '{}', \
           gen_random_uuid(), now(), now() FROM generate_series(1, 130)",
    )
    .execute(w.admin())
    .await
    .unwrap();
    let rows = w
        .jobs()
        .list(&w.env.db, &w.env.cx, JobFilter::default(), None, 100_000)
        .await
        .unwrap();
    assert_eq!(rows.len(), 100);
}

#[tokio::test]
async fn queue_counts_and_caller_owned_admin_transactions() {
    let w = wenv().await;
    let id = w.enqueue_kind("fx.ok").await;
    let queues = w.jobs().queue_statuses(&w.env.db, &w.env.cx).await.unwrap();
    let queue = w.jobs().get(&w.env.db, &w.env.cx, id).await.unwrap().queue;
    assert_eq!(
        queues.iter().find(|q| q.name == queue).unwrap().available,
        1
    );
    let mut tx = wrapt_db::Tx::begin(&w.env.db, wrapt_jobs::SCHEMA, &w.env.cx)
        .await
        .unwrap();
    assert!(w.jobs().pause_queue_in(&mut tx, &queue).await.unwrap());
    assert!(!w.jobs().pause_queue_in(&mut tx, &queue).await.unwrap());
    w.jobs().cancel_in(&mut tx, id).await.unwrap();
    w.jobs().retry_in(&mut tx, id).await.unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(w.row(id).await.state, "available");
    assert!(
        !w.jobs()
            .queue_statuses(&w.env.db, &w.env.cx)
            .await
            .unwrap()
            .iter()
            .find(|q| q.name == queue)
            .unwrap()
            .paused
    );
}

#[tokio::test]
async fn cancelling_by_kind_prefix_cancels_waiting_jobs_and_counts_running_ones() {
    let w = wenv().await;
    let (db, cx) = (&w.env.db, &w.env.cx);
    let available = w.enqueue_kind("fx.ok").await;
    let retryable = w.enqueue_kind("fx.ok").await;
    set_state(&w, retryable, "retryable").await;
    let running = w.enqueue_kind("fx.ok").await;
    set_state(&w, running, "running").await;
    let completed = w.enqueue_kind("fx.ok").await;
    set_state(&w, completed, "completed").await;
    let other = w.enqueue_kind("fx.hold").await;

    let report = w
        .jobs()
        .cancel_by_kind_prefix(db, cx, "fx.o")
        .await
        .unwrap();
    assert_eq!((report.cancelled, report.running), (2, 1));
    assert_eq!(w.row(available).await.state, "cancelled");
    assert_eq!(w.row(retryable).await.state, "cancelled");
    assert_eq!(w.row(running).await.state, "running");
    assert_eq!(w.row(completed).await.state, "completed");
    assert_eq!(w.row(other).await.state, "available");

    // Idempotent: nothing left to cancel, the running one is still reported.
    let again = w
        .jobs()
        .cancel_by_kind_prefix(db, cx, "fx.o")
        .await
        .unwrap();
    assert_eq!((again.cancelled, again.running), (0, 1));

    // An empty prefix would match everything and is refused.
    let e = w
        .jobs()
        .cancel_by_kind_prefix(db, cx, "")
        .await
        .unwrap_err();
    assert!(matches!(e, JobsError::Invalid(_)), "{e:?}");
}

#[tokio::test]
async fn cancelling_by_kind_prefix_does_not_lose_a_running_job_that_becomes_available() {
    let w = wenv().await;
    let (db, cx) = (w.env.db.clone(), w.env.cx.clone());
    let waiting = w.enqueue_kind("fx.ok").await;
    let running = w.enqueue_kind("fx.ok").await;
    set_state(&w, running, "running").await;

    // A second transaction holds both rows. The call blocks on the waiting job's lock while the
    // running job snoozes back to `available` and the holder commits.
    let mut holder = w.admin().begin().await.unwrap();
    sqlx::query("SELECT id FROM jobs.job WHERE id = ANY($1) FOR UPDATE")
        .bind(vec![waiting.as_uuid(), running.as_uuid()])
        .fetch_all(&mut *holder)
        .await
        .unwrap();
    let jobs = w.jobs().clone();
    let call = tokio::spawn(async move { jobs.cancel_by_kind_prefix(&db, &cx, "fx.o").await });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(
        !call.is_finished(),
        "the call should wait for the row locks"
    );
    sqlx::query("UPDATE jobs.job SET state = 'available', worker_id = NULL WHERE id = $1")
        .bind(running.as_uuid())
        .execute(&mut *holder)
        .await
        .unwrap();
    holder.commit().await.unwrap();

    let report = call.await.unwrap().unwrap();
    let state = w.row(running).await.state;
    assert!(
        state == "cancelled" || report.running >= 1,
        "the snoozed job was lost: state {state}, report {report:?}"
    );
    assert_eq!(w.row(waiting).await.state, "cancelled");
}

#[tokio::test]
async fn queue_counts_ignore_retained_history() {
    let w = wenv().await;
    let id = w.enqueue_kind("fx.ok").await;
    let queue = w.jobs().get(&w.env.db, &w.env.cx, id).await.unwrap().queue;
    let old = w.enqueue_kind("fx.ok").await;
    set_state(&w, old, "completed").await;
    let queues = w.jobs().queue_statuses(&w.env.db, &w.env.cx).await.unwrap();
    let q = queues.iter().find(|q| q.name == queue).unwrap();
    assert_eq!((q.available, q.running, q.retryable), (1, 0, 0));
}

#[tokio::test]
async fn the_queue_counts_plan_uses_both_partial_job_indexes() {
    let w = wenv().await;
    let mut tx = w.admin().begin().await.unwrap();
    sqlx::raw_sql("SET LOCAL enable_seqscan = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    let plan = wrapt_testkit::explain::explain_with(&mut tx, wrapt_jobs::QUEUE_COUNTS_SQL, |q| {
        q.bind("default")
    })
    .await;
    wrapt_testkit::explain::assert_plan_uses_index(&plan, "job_fetch_idx");
    wrapt_testkit::explain::assert_plan_uses_index(&plan, "job_running_idx");
}

#[tokio::test]
async fn running_count_and_kinds_report_only_running_jobs() {
    let w = wenv().await;
    let (db, cx) = (&w.env.db, &w.env.cx);
    assert_eq!(w.jobs().running_count(db, cx).await.unwrap(), 0);
    assert!(w.jobs().running_kinds(db, cx).await.unwrap().is_empty());

    let running = w.enqueue_kind("fx.ok").await;
    let other = w.enqueue_kind("fx.ok").await;
    let queued = w.enqueue_kind("fx.ok").await;
    set_state(&w, running, "running").await;
    set_state(&w, other, "running").await;
    set_state(&w, queued, "retryable").await;
    assert_eq!(w.jobs().running_count(db, cx).await.unwrap(), 2);
    assert_eq!(w.jobs().running_kinds(db, cx).await.unwrap(), ["fx.ok"]);

    set_state(&w, running, "completed").await;
    set_state(&w, other, "discarded").await;
    assert_eq!(w.jobs().running_count(db, cx).await.unwrap(), 0);
}

#[tokio::test]
async fn any_outstanding_sees_a_job_in_each_state_in_one_statement() {
    let w = wenv().await;
    let (db, cx) = (&w.env.db, &w.env.cx);
    let all = [
        JobState::Available,
        JobState::Running,
        JobState::Retryable,
        JobState::Cancelled,
        JobState::Discarded,
    ];
    assert!(
        !w.jobs()
            .any_outstanding(db, cx, &["fx.ok"], &all)
            .await
            .unwrap()
    );
    let id = w.enqueue_kind("fx.ok").await;
    for state in [
        "available",
        "running",
        "retryable",
        "cancelled",
        "discarded",
    ] {
        set_state(&w, id, state).await;
        assert!(
            w.jobs()
                .any_outstanding(db, cx, &["fx.ok"], &all)
                .await
                .unwrap(),
            "{state}"
        );
        // Another kind, or a state set that leaves this one out, matches nothing.
        assert!(
            !w.jobs()
                .any_outstanding(db, cx, &["fx.other"], &all)
                .await
                .unwrap()
        );
        assert!(
            !w.jobs()
                .any_outstanding(db, cx, &["fx.ok"], &[])
                .await
                .unwrap()
        );
        assert!(!w.jobs().any_outstanding(db, cx, &[], &all).await.unwrap());
    }
    set_state(&w, id, "completed").await;
    assert!(
        !w.jobs()
            .any_outstanding(db, cx, &["fx.ok"], &all)
            .await
            .unwrap()
    );
}
