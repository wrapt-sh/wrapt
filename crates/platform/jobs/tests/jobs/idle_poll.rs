//! An idle worker poll costs one statement in one transaction (performance plan PF-04): no
//! advisory lock and no claim `UPDATE` when nothing is due. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::fixtures::{Guard, fast, wenv};
use wrapt_jobs::WorkerConfig;
use wrapt_testkit::statements::{begin_count, capture};

/// Old behaviour: the advisory lock and the claim statement, 2 statements in 1 transaction.
#[tokio::test]
async fn an_idle_poll_of_an_empty_queue_is_one_statement() {
    let w = wenv().await;
    let worker = w.worker_with(
        &Guard::trusting(),
        WorkerConfig {
            queues: vec!["default".to_owned()],
            ..fast()
        },
    );
    let cap = capture();
    let report = worker.run_once().await.unwrap();
    let statements = cap.finish();
    assert_eq!(report.claimed, 0);
    assert_eq!(statements.len(), 2, "{statements:#?}"); // the probe and its COMMIT
    assert_eq!(begin_count(&statements), 1, "{statements:#?}");
    assert!(
        statements
            .iter()
            .all(|s| !s.contains("pg_advisory_xact_lock")),
        "{statements:#?}"
    );
}

/// A due job is still claimed (the probe only skips empty polls).
#[tokio::test]
async fn a_due_job_is_claimed_after_the_probe() {
    let w = wenv().await;
    let id = w.enqueue_kind("fx.ok").await;
    let worker = w.worker_with(
        &Guard::trusting(),
        WorkerConfig {
            queues: vec!["default".to_owned()],
            ..fast()
        },
    );
    let report = worker.run_once().await.unwrap();
    assert_eq!((report.claimed, report.completed), (1, 1));
    assert_eq!(w.row(id).await.state, "completed");
}
