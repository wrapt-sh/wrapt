//! The tombstone ledger (plan D7, D10): two objects outside Postgres, written
//! before any handler job exists.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::Value;
use support::builder;
use wrapt_privacy::StoreBucket;
use wrapt_privacy::seal;
use wrapt_privacy_api::{Phase, RequestStatus, RequestType};

#[tokio::test]
async fn the_ledger_job_writes_both_objects_and_only_then_starts_the_handlers() {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let (b, _beta) = b.module("beta", Phase::Derived);
    let w = b.build().await;
    let request = w.verified(RequestType::Erasure).await;
    assert!(w.jobs_of("privacy.handle_request").await.is_empty());
    assert!(w.store.keys(StoreBucket::Ledger).is_empty());

    // Run exactly the ledger job: it is due now; the handler jobs it creates are not run yet.
    let ledger = w.privacy.write_ledger(request.id).await;
    ledger.unwrap();

    let id = request.id;
    let tomb: Value = serde_json::from_slice(
        &w.store
            .bytes(StoreBucket::Ledger, &format!("tombstones/{id}.json"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(tomb["request_id"], id.to_string());
    assert_eq!(tomb["mode"], "delete");
    assert_eq!(tomb["subject_kind"], "external_person");
    assert_eq!(tomb["hashes"].as_array().unwrap().len(), 1);
    assert_eq!(tomb["hashes"][0]["kind"], "email");
    let hex = tomb["hashes"][0]["hash_hex"].as_str().unwrap();
    assert_eq!(hex.len(), 64);
    let raw = String::from_utf8(
        w.store
            .bytes(StoreBucket::Ledger, &format!("tombstones/{id}.json"))
            .unwrap(),
    )
    .unwrap();
    assert!(
        !raw.to_lowercase().contains("rowan"),
        "the ledger holds hashes only: {raw}"
    );

    let sealed = w
        .store
        .bytes(StoreBucket::Replay, &format!("replay/{id}.json"))
        .unwrap();
    assert!(
        !String::from_utf8_lossy(&sealed)
            .to_lowercase()
            .contains("rowan")
    );
    let replay: Value = serde_json::from_slice(&seal::open(&w.pepper, &sealed).unwrap()).unwrap();
    assert_eq!(replay["request_id"], id.to_string());
    assert_eq!(replay["mode"], "delete");
    assert_eq!(
        replay["identifiers"]["emails"][0],
        "rowan.vale@wrapt.example"
    );
    assert_eq!(replay["identifiers"]["names"][0], "Rowan Vale");
    assert_eq!(replay["identifiers"]["handles"][0], "@rowan");

    // Only now do the tasks and the phase-1 job exist.
    assert_eq!(
        w.unique_keys("privacy.handle_request").await,
        vec![format!("privacy.task:{id}:alpha:0")]
    );
    assert_eq!(w.status(id).await, "in_progress");
    let detail = w.privacy.get(&w.admin(), id).await.unwrap();
    assert!(detail.request.ledger_written_at.is_some());
    assert_eq!(detail.request.status, RequestStatus::InProgress);
    assert_eq!(detail.tasks.len(), 2);
    assert_eq!(alpha.erase_calls(), 0);
}

#[tokio::test]
async fn a_failed_ledger_write_starts_no_handler_and_the_retry_starts_them() {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let w = b.build().await;
    let request = w.verified(RequestType::Erasure).await;
    w.store.set_fail_puts(true);

    let report = w.drain_now().await;
    assert_eq!(report.retried, 1, "the ledger job retries: {report:?}");
    assert!(w.jobs_of("privacy.handle_request").await.is_empty());
    assert_eq!(
        w.count("SELECT count(*) FROM privacy.request_task").await,
        0
    );
    assert_eq!(w.status(request.id).await, "verified");
    assert_eq!(alpha.erase_calls(), 0);
    assert_eq!(alpha.find_calls(), 0);

    w.store.set_fail_puts(false);
    w.drain().await;
    assert_eq!(w.status(request.id).await, "completed");
    assert_eq!(alpha.erase_calls(), 1);
    assert!(
        w.store
            .bytes(
                StoreBucket::Ledger,
                &format!("tombstones/{}.json", request.id)
            )
            .is_some()
    );
}

#[tokio::test]
async fn the_ledger_job_is_idempotent() {
    let (b, _alpha) = builder().module("alpha", Phase::Source);
    let w = b.build().await;
    let request = w.verified(RequestType::Erasure).await;
    w.privacy.write_ledger(request.id).await.unwrap();
    let before = w
        .count("SELECT count(*) FROM jobs.job WHERE kind = 'privacy.handle_request'")
        .await;
    w.privacy.write_ledger(request.id).await.unwrap();
    w.privacy.write_ledger(request.id).await.unwrap();
    assert_eq!(
        w.count("SELECT count(*) FROM jobs.job WHERE kind = 'privacy.handle_request'")
            .await,
        before
    );
    assert_eq!(
        w.count("SELECT count(*) FROM privacy.request_task").await,
        1
    );
}
