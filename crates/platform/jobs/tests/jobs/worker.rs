//! The worker's happy path (plan T6): claim, run, record.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use support::fixtures::{Guard, advance, plus, wenv};
use wrapt_core::HasErrorCode;
use wrapt_core::actor::Actor;
use wrapt_core::time::Clock;
use wrapt_jobs::metrics::Outcome;
use wrapt_jobs::{JobDraft, Jobs, WorkerConfig};

#[tokio::test]
async fn run_once_runs_an_available_job_and_completes_it() {
    let w = wenv().await;
    let id = w.enqueue_kind("fx.ok").await;
    let before = w.clock().now();
    let report = w.worker(&Guard::trusting()).run_once().await.unwrap();
    assert_eq!((report.claimed, report.completed), (1, 1));
    let row = w.row(id).await;
    assert_eq!(row.state, "completed");
    assert_eq!(row.attempt, 1);
    assert_eq!(row.finished_at, Some(before));
    assert_eq!((row.lease_until, row.worker_id), (None, None));
    assert_eq!(row.errors, json!([]));
    let snap = w.jobs().metrics().snapshot();
    assert_eq!(
        snap.attempts_total[&("fx.ok".to_owned(), Outcome::Completed)],
        1
    );
    assert_eq!(snap.duration_seconds["fx.ok"].count, 1);
    // Nothing left to do.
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
async fn the_handler_sees_the_job_actor_correlation_id_and_a_deadline() {
    let w = wenv().await;
    let id = w.enqueue_kind("fx.ok").await;
    let correlation: uuid::Uuid =
        sqlx::query_scalar("SELECT correlation_id FROM jobs.job WHERE id = $1")
            .bind(id.as_uuid())
            .fetch_one(w.admin())
            .await
            .unwrap();
    let guard = Guard::trusting();
    w.worker(&guard).run_once().await.unwrap();
    let runs = w.probe.runs();
    assert_eq!(runs.len(), 1);
    let run = &runs[0];
    assert_eq!(run.job_id, id);
    assert_eq!(
        (run.kind.as_str(), run.queue.as_str()),
        ("fx.ok", "default")
    );
    assert_eq!((run.attempt, run.max_attempts), (1, 3));
    assert_eq!(&run.actor, w.env.cx.actor());
    assert_eq!(run.correlation_id.as_uuid(), correlation);
    assert_eq!(run.deadline, Some(plus(w.clock(), 30)));
    assert_eq!(guard.calls(), 1);
}

#[tokio::test]
async fn a_job_that_is_not_yet_due_waits_for_the_clock() {
    let w = wenv().await;
    let id = w
        .enqueue(JobDraft::new("fx.ok", &json!({})).delay(Duration::from_secs(60)))
        .await;
    let worker = w.worker(&Guard::trusting());
    assert_eq!(worker.run_once().await.unwrap().claimed, 0);
    assert_eq!(w.row(id).await.state, "available");
    advance(w.clock(), 59);
    assert_eq!(worker.run_once().await.unwrap().claimed, 0);
    advance(w.clock(), 1);
    assert_eq!(worker.run_once().await.unwrap().completed, 1);
}

#[tokio::test]
async fn lower_priority_numbers_run_first() {
    let w = wenv().await;
    let mut ids = Vec::new();
    for p in [4_u8, 2, 0, 3, 1] {
        ids.push((
            p,
            w.enqueue(JobDraft::new("fx.ok", &json!({})).priority(p))
                .await,
        ));
    }
    // One job per round, so the order of claims is visible.
    let worker = w.worker_with(
        &Guard::trusting(),
        WorkerConfig {
            local_concurrency: 1,
            ..support::fixtures::fast()
        },
    );
    for _ in 0..5 {
        assert_eq!(worker.run_once().await.unwrap().completed, 1);
    }
    ids.sort_by_key(|(p, _)| *p);
    let expected: Vec<_> = ids.iter().map(|(_, id)| *id).collect();
    let ran: Vec<_> = w.probe.runs().iter().map(|r| r.job_id).collect();
    assert_eq!(ran, expected);
}

#[tokio::test]
async fn set_progress_stores_the_json() {
    let w = wenv().await;
    let id = w.enqueue_kind("fx.progress").await;
    w.worker(&Guard::trusting()).run_once().await.unwrap();
    let row = w.row(id).await;
    assert_eq!(row.state, "completed");
    assert_eq!(row.progress, Some(json!({"pct": 40, "note": "half"})));
}

#[tokio::test]
async fn a_kind_this_binary_does_not_know_is_released_for_a_minute_without_using_the_attempt() {
    let w = wenv().await;
    let id = w.enqueue_kind("fx.ok").await;
    // A binary that registered no kinds.
    let other = Jobs::builder(w.clock().clone()).build().unwrap();
    let worker = other.worker(
        w.env.db.clone(),
        support::system_cx(w.clock().clone()),
        Guard::trusting(),
        support::fixtures::fast(),
    );
    let report = worker.run_once().await.unwrap();
    assert_eq!((report.claimed, report.released), (1, 1));
    let row = w.row(id).await;
    assert_eq!(row.state, "available");
    assert_eq!(row.attempt, 0);
    assert_eq!(row.run_at, plus(w.clock(), 60));
    assert_eq!(row.errors, json!([]));
    assert_eq!(w.probe.runs().len(), 0);
    // Not claimed again until the minute has passed; a binary that knows the kind takes it.
    assert_eq!(worker.run_once().await.unwrap().claimed, 0);
    advance(w.clock(), 60);
    assert_eq!(
        w.worker(&Guard::trusting())
            .run_once()
            .await
            .unwrap()
            .completed,
        1
    );
    assert_eq!(w.row(id).await.attempt, 1);
}

#[tokio::test]
async fn a_worker_can_serve_only_the_queues_it_is_told_to() {
    let w = wenv().await;
    let on_default = w.enqueue_kind("fx.ok").await;
    let on_q1 = w
        .enqueue(JobDraft::new("fx.ok", &json!({})).queue("q1"))
        .await;
    let worker = w.worker_with(
        &Guard::trusting(),
        WorkerConfig {
            queues: vec!["q1".to_owned()],
            ..support::fixtures::fast()
        },
    );
    assert_eq!(worker.run_once().await.unwrap().completed, 1);
    assert_eq!(w.row(on_q1).await.state, "completed");
    assert_eq!(w.row(on_default).await.state, "available");

    let bad = w.worker_with(
        &Guard::trusting(),
        WorkerConfig {
            queues: vec!["nope".to_owned()],
            ..support::fixtures::fast()
        },
    );
    let err = bad.run_once().await.unwrap_err();
    assert_eq!(err.error_code(), wrapt_core::ErrorCode::ValidationFailed);
}

#[tokio::test]
async fn each_attempt_runs_in_a_span_with_the_job_fields() {
    // The span's fields are what the traces show; here it is enough that an attempt runs inside
    // a `job.run` span with the documented field names.
    use std::sync::Mutex;
    use tracing_subscriber::layer::SubscriberExt;

    type Seen = Vec<(String, Vec<String>)>;
    #[derive(Clone, Default)]
    struct Spans(Arc<Mutex<Seen>>);
    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Spans {
        fn on_new_span(
            &self,
            attrs: &tracing::span::Attributes<'_>,
            _id: &tracing::span::Id,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let fields = attrs
                .metadata()
                .fields()
                .iter()
                .map(|f| f.name().to_owned())
                .collect();
            self.0
                .lock()
                .unwrap()
                .push((attrs.metadata().name().to_owned(), fields));
        }
    }
    let spans = Spans::default();
    let _guard =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(spans.clone()));
    let w = wenv().await;
    w.enqueue_kind("fx.ok").await;
    w.worker(&Guard::trusting()).run_once().await.unwrap();
    let seen = spans.0.lock().unwrap().clone();
    let (_, fields) = seen
        .iter()
        .find(|(name, _)| name == "job.run")
        .expect("a job.run span");
    for f in ["kind", "queue", "attempt", "job_id", "correlation_id"] {
        assert!(fields.iter().any(|x| x == f), "{f} in {fields:?}");
    }
    let _ = Actor::System {
        user_id: wrapt_core::id::UserId::new(),
        component: "x".into(),
    };
}
