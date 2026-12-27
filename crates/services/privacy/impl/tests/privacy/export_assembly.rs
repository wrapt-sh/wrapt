//! An access export whose assembly exhausts its job attempts must not leave the request stuck:
//! the request is recorded as failed and `:retry` restarts the assembly.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::builder;
use wrapt_privacy_api::{Phase, RequestStatus, RequestType};

#[tokio::test]
async fn exhausted_assembly_attempts_fail_the_request_and_retry_completes_it() {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let w = b.build().await;
    alpha.exports_plain(2);
    // Every attempt to write the assembled document fails; the handler parts are written fine.
    w.store.set_fail_puts_ending_with(Some("/export.json"));
    let request = w.verified(RequestType::Access).await;
    w.drain().await;

    let (status, outcome): (String, Option<String>) =
        sqlx::query_as("SELECT status, outcome FROM privacy.request WHERE id = $1")
            .bind(request.id)
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(status, "failed", "assembly exhausted its attempts");
    assert!(
        outcome
            .as_deref()
            .is_some_and(|o| o.starts_with("export assembly failed")),
        "{outcome:?}"
    );
    assert_eq!(w.task_status(request.id, "alpha").await, "done");
    assert!(
        w.privacy.export(&w.admin(), request.id).await.is_err(),
        "nothing to download yet"
    );

    // Storage is back: the admin retries the failed request.
    w.store.set_fail_puts_ending_with(None);
    let retried = w.privacy.retry(&w.admin(), request.id).await.unwrap();
    assert_eq!(retried.status, RequestStatus::InProgress);
    w.drain().await;
    assert_eq!(w.status(request.id).await, "completed");
    let download = w.privacy.export(&w.admin(), request.id).await.unwrap();
    assert_eq!(download.request_id, request.id);
    let outcome: Option<String> =
        sqlx::query_scalar("SELECT outcome FROM privacy.request WHERE id = $1")
            .bind(request.id)
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(outcome, None, "the failure note is cleared by the retry");
}
