//! The archive reconciler (DT3a A14, plan D14): what the edge archived but ClickHouse lacks is
//! loaded, per part; hours are confirmed only when every pod is accounted for.
//!
//! Needs `WRAPT_TEST_DATABASE_URL`, `WRAPT_TEST_CLICKHOUSE_*` and `WRAPT_TEST_S3_*` (each
//! test skips without them and fails under `CI`). The archive is written with the edge's codec and
//! manifest types into per-test Garage buckets; time is a manual clock.
//! The `World` fixture lives in `support/analytics_world.rs`, shared with the watermark and
//! pipeline tests.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use support::analytics_world::*;
use wrapt_analytics::{ArchiveBucket, ArchiveReadError, ArchiveReader};

#[tokio::test]
async fn a_batch_in_the_archive_but_not_in_clickhouse_is_loaded_once() {
    let Some(w) = world("reconciler_load_once").await else {
        return;
    };
    let parts = three_events(1);
    let entry = w.batch(&pod(1), "2026-10-27T10:00:30Z", 1, &parts).await;
    w.pod_life(&pod(1), H10, 3, &[(1, entry)], true).await;
    w.now("2026-10-27T10:03:00Z");

    let report = w.reconcile().await;
    assert_eq!((report.missing_found, report.parts_loaded), (1, 1));
    assert_eq!(w.events().await, 3);
    assert_eq!(w.missing().await, [("events".to_owned(), true)]);
    // The loaded rows keep their batch id and their receipts exist.
    assert_eq!(
        w.ch_u64(&format!(
            "SELECT count() FROM `{{db}}`.events WHERE batch_id = '{}'",
            uuid(1)
        ))
        .await,
        3
    );

    let again = w.reconcile().await;
    assert_eq!((again.missing_found, again.parts_loaded), (0, 0));
    assert_eq!(w.event_rows().await, 3, "loaded once, not twice");
    let ledger = w.ledger(H10).await.unwrap();
    assert_eq!((ledger.batches, ledger.rows, ledger.missing), (1, 3, 1));
    assert_eq!(
        ledger.status, "open",
        "the hour has not ended 10 minutes ago"
    );
    w.cleanup().await;
}

#[tokio::test]
async fn a_present_batch_is_left_alone() {
    let Some(w) = world("reconciler_present").await else {
        return;
    };
    let parts = three_events(1);
    w.ch_events(&parts.events).await;
    let entry = w.batch(&pod(1), "2026-10-27T10:00:30Z", 1, &parts).await;
    w.pod_life(&pod(1), H10, 3, &[(1, entry)], true).await;
    w.now("2026-10-27T10:03:00Z");

    let report = w.reconcile().await;
    assert_eq!(
        (
            report.missing_found,
            report.parts_loaded,
            report.duplicate_rows
        ),
        (0, 0, 0)
    );
    assert!(w.missing().await.is_empty());
    assert_eq!(w.event_rows().await, 3);
    let ledger = w.ledger(H10).await.unwrap();
    assert_eq!(
        (
            ledger.pods_seen,
            ledger.batches,
            ledger.rows,
            ledger.missing,
            ledger.duplicate_rows
        ),
        (1, 1, 3, 0, 0)
    );
    w.cleanup().await;
}

#[tokio::test]
async fn a_duplicate_load_is_counted() {
    let Some(w) = world("reconciler_duplicate").await else {
        return;
    };
    let parts = three_events(1);
    // The edge's insert was retried after a timeout: ClickHouse holds the batch twice.
    w.ch_events(&parts.events).await;
    w.ch_events(&parts.events).await;
    let entry = w.batch(&pod(1), "2026-10-27T10:00:30Z", 1, &parts).await;
    w.pod_life(&pod(1), H10, 3, &[(1, entry)], true).await;
    w.now("2026-10-27T10:03:00Z");

    let report = w.reconcile().await;
    assert_eq!(report.duplicate_rows, 3);
    assert_eq!(w.ledger(H10).await.unwrap().duplicate_rows, 3);
    assert_eq!(w.event_rows().await, 6, "nothing is deleted or loaded");
    assert_eq!(w.events().await, 3);
    // Counted per run, not accumulated.
    assert_eq!(w.reconcile().await.duplicate_rows, 3);
    assert_eq!(w.ledger(H10).await.unwrap().duplicate_rows, 3);
    w.cleanup().await;
}

#[tokio::test]
async fn events_present_but_consent_records_missing_loads_only_the_consent_part() {
    let Some(w) = world("reconciler_consent_part").await else {
        return;
    };
    let mut parts = three_events(1);
    parts
        .consent
        .push(consent(900, 7, 5, "2026-10-27T10:00:29Z", 1));
    w.ch_events(&parts.events).await;
    let entry = w.batch(&pod(1), "2026-10-27T10:00:30Z", 1, &parts).await;
    w.pod_life(&pod(1), H10, 3, &[(1, entry)], true).await;
    w.now("2026-10-27T10:03:00Z");

    let report = w.reconcile().await;
    assert_eq!((report.missing_found, report.parts_loaded), (1, 1));
    assert_eq!(w.missing().await, [("consent".to_owned(), true)]);
    assert_eq!(w.consent_rows().await, 1);
    assert_eq!(w.event_rows().await, 3, "the events were not loaded again");
    w.cleanup().await;
}

#[tokio::test]
async fn an_evidence_only_batch_is_checked_and_loaded_on_its_consent_part() {
    let Some(w) = world("reconciler_evidence").await else {
        return;
    };
    // Two evidence-only batches (no event rows): one lost, one inserted.
    let lost = Parts {
        consent: vec![consent(901, 7, 5, "2026-10-27T10:00:10Z", 1)],
        ..Parts::default()
    };
    let kept = Parts {
        consent: vec![consent(902, 7, 6, "2026-10-27T10:00:20Z", 2)],
        ..Parts::default()
    };
    w.ch_consent(&kept.consent).await;
    let a = w.batch(&pod(1), "2026-10-27T10:00:10Z", 1, &lost).await;
    let b = w.batch(&pod(1), "2026-10-27T10:00:20Z", 2, &kept).await;
    assert_eq!((a.rows, a.consent_rows), (0, 1));
    w.pod_life(&pod(1), H10, 3, &[(1, a), (1, b)], true).await;
    w.now("2026-10-27T10:03:00Z");

    let report = w.reconcile().await;
    assert_eq!((report.missing_found, report.parts_loaded), (1, 1));
    assert_eq!(w.missing().await, [("consent".to_owned(), true)]);
    assert_eq!(w.consent_rows().await, 2);
    assert_eq!(w.event_rows().await, 0);
    let again = w.reconcile().await;
    assert_eq!(again.missing_found, 0);
    assert_eq!(w.consent_rows().await, 2);
    w.cleanup().await;
}

#[tokio::test]
async fn a_trait_part_is_restored_from_the_pii_object() {
    let Some(w) = world("reconciler_traits").await else {
        return;
    };
    let mut parts = three_events(1);
    parts.pii.push(trait_row(910, 5, "2026-10-27T10:00:30Z", 1));
    w.ch_events(&parts.events).await;
    let entry = w.batch(&pod(1), "2026-10-27T10:00:30Z", 1, &parts).await;
    assert!(entry.pii_key.as_deref().unwrap().starts_with("pii/v1/"));
    w.pod_life(&pod(1), H10, 3, &[(1, entry)], true).await;
    w.now("2026-10-27T10:03:00Z");

    let report = w.reconcile().await;
    assert_eq!((report.missing_found, report.parts_loaded), (1, 1));
    assert_eq!(w.missing().await, [("pii".to_owned(), true)]);
    assert_eq!(w.trait_rows().await, 1);
    let traits: String = w
        .handle
        .client()
        .query_raw(&format!("SELECT traits FROM `{}`.identify_pii_queue", w.db))
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(traits, r#"{"plan":"team"}"#);
    assert_eq!(w.event_rows().await, 3);
    w.reconcile().await;
    assert_eq!(w.trait_rows().await, 1);
    w.cleanup().await;
}

#[tokio::test]
async fn erased_subjects_rows_are_skipped_but_their_consent_record_is_still_loaded() {
    let Some(w) = world("reconciler_erased").await else {
        return;
    };
    // Person 5 was erased after the batch was archived; person 6 was not.
    let parts = Parts {
        events: vec![
            event(11, 7, 5, "2026-10-27T10:00:30Z", 1),
            event(12, 7, 6, "2026-10-27T10:00:30Z", 1),
        ],
        consent: vec![consent(920, 7, 5, "2026-10-27T10:00:29Z", 1)],
        pii: vec![
            trait_row(921, 5, "2026-10-27T10:00:30Z", 1),
            trait_row(922, 6, "2026-10-27T10:00:30Z", 1),
        ],
    };
    let entry = w.batch(&pod(1), "2026-10-27T10:00:30Z", 1, &parts).await;
    w.pod_life(&pod(1), H10, 3, &[(1, entry)], true).await;
    w.erase(5).await;
    w.now("2026-10-27T10:03:00Z");

    let report = w.reconcile().await;
    assert_eq!((report.missing_found, report.parts_loaded), (3, 3));
    assert_eq!(w.events().await, 1, "only person 6's event");
    assert_eq!(w.trait_rows().await, 1, "only person 6's traits");
    assert_eq!(
        w.consent_rows().await,
        1,
        "consent evidence is kept with its anonymous id (ADR-0068)"
    );
    let skipped: u64 = w
        .ch_u64(&format!(
            "SELECT count() FROM `{{db}}`.events WHERE person_id = '{}'",
            uuid(5)
        ))
        .await;
    assert_eq!(skipped, 0);
    // The parts are handled: later runs do not try again.
    assert!(w.missing().await.iter().all(|(_, loaded)| *loaded));
    w.reconcile().await;
    assert_eq!((w.events().await, w.event_rows().await), (1, 1));
    w.cleanup().await;
}

#[tokio::test]
async fn a_crashed_pod_is_repaired_by_prefix_listing_also_after_its_first_archive_put() {
    let Some(w) = world("reconciler_crash").await else {
        return;
    };
    // The pod wrote its registration manifest and one archive object, then died: no per-minute
    // manifest, no `closed`. Another batch of it has only its PII object (it died between the
    // two PUTs), which does not count as archived.
    let mut parts = three_events(1);
    parts.pii.push(trait_row(930, 5, "2026-10-27T10:00:30Z", 1));
    w.batch(&pod(1), "2026-10-27T10:00:30Z", 1, &parts).await;
    w.pii_only(
        &pod(1),
        "2026-10-27T10:00:40Z",
        2,
        vec![trait_row(931, 5, "2026-10-27T10:00:40Z", 2)],
    )
    .await;
    w.manifest(&pod(1), at(H10), 0, vec![]).await;

    // Ten minutes in the pod is only late.
    w.now("2026-10-27T10:10:00Z");
    let early = w.reconcile().await;
    assert_eq!((early.pods_repaired, early.parts_loaded), (0, 0));
    assert_eq!(w.event_rows().await, 0);
    assert_eq!(w.pod_row(&pod(1)).await, (false, false));

    w.now("2026-10-27T10:20:00Z");
    let report = w.reconcile().await;
    assert_eq!(report.pods_repaired, 1);
    assert_eq!(w.events().await, 3);
    assert_eq!(w.trait_rows().await, 1, "the lone PII object is not loaded");
    assert_eq!(w.pod_row(&pod(1)).await, (false, true));
    let parts: Vec<String> = w.missing().await.into_iter().map(|(p, _)| p).collect();
    assert_eq!(parts, ["events", "pii"]);
    w.reconcile().await;
    assert_eq!(w.event_rows().await, 3);
    w.cleanup().await;
}

#[tokio::test]
async fn a_batch_sealed_in_one_hour_and_archived_in_the_next_is_found_after_a_crash() {
    let Some(w) = world("reconciler_boundary").await else {
        return;
    };
    // Sealed 10:59:58 (key hour 10), archived 11:01:10 after retries; the pod's last manifest
    // (minute 11:00, hour 11) was written at 11:01:00 and does not list it; the pod died at 11:01:20.
    let parts = three_events(1);
    w.batch(&pod(1), "2026-10-27T10:59:58Z", 1, &parts).await;
    w.manifest(&pod(1), at("2026-10-27T10:59:00Z"), 0, vec![])
        .await;
    w.manifest(&pod(1), at(H11), 1, vec![]).await;
    w.now("2026-10-27T11:30:00Z");

    let report = w.reconcile().await;
    assert_eq!(report.pods_repaired, 1);
    assert_eq!(w.events().await, 3);
    assert_eq!(w.pod_row(&pod(1)).await, (false, true));
    w.cleanup().await;
}

#[tokio::test]
async fn an_hour_is_confirmed_ten_minutes_after_it_ends_when_nothing_is_missing() {
    let Some(w) = world("reconciler_confirm").await else {
        return;
    };
    let parts = three_events(1);
    w.ch_events(&parts.events).await;
    let entry = w.batch(&pod(1), "2026-10-27T10:00:30Z", 1, &parts).await;
    // The pod keeps writing manifests past the end of hour 10 (minute 11:01), never closes.
    w.pod_life(&pod(1), H10, 62, &[(1, entry)], false).await;

    w.now("2026-10-27T11:09:59Z");
    w.reconcile().await;
    assert_eq!(w.status(H10).await, "open", "10 minutes have not passed");
    w.now("2026-10-27T11:10:00Z");
    let report = w.reconcile().await;
    let ledger = w.ledger(H10).await.unwrap();
    assert_eq!(ledger.status, "confirmed");
    assert_eq!(ledger.confirmed_at, Some(at("2026-10-27T11:10:00Z")));
    assert!(report.hours_confirmed >= 1);
    // The current hour is still open.
    assert_eq!(w.status(H11).await, "open");
    w.cleanup().await;
}

#[tokio::test]
async fn a_closed_pod_needs_no_later_manifest() {
    let Some(w) = world("reconciler_closed").await else {
        return;
    };
    let parts = three_events(1);
    w.ch_events(&parts.events).await;
    let entry = w.batch(&pod(1), "2026-10-27T10:00:30Z", 1, &parts).await;
    w.pod_life(&pod(1), H10, 40, &[(1, entry)], true).await;
    w.now("2026-10-27T11:12:00Z");
    w.reconcile().await;
    assert_eq!(w.status(H10).await, "confirmed");
    assert_eq!(w.pod_row(&pod(1)).await, (true, false));
    w.cleanup().await;
}

#[tokio::test]
async fn an_hour_is_not_confirmed_while_a_pod_seen_in_it_is_unaccounted_for() {
    let Some(w) = world("reconciler_unaccounted").await else {
        return;
    };
    // Manifests up to minute 10:59, then silence: neither closed, nor seen later, nor repaired.
    w.pod_life(&pod(1), H10, 60, &[], false).await;
    w.now("2026-10-27T11:12:00Z");
    w.reconcile().await;
    assert_eq!(w.status(H10).await, "open");
    assert_eq!(w.pod_row(&pod(1)).await, (false, false));

    // Fifteen minutes of silence make it a crash: it is repaired and the hour confirms.
    w.now("2026-10-27T11:30:00Z");
    w.reconcile().await;
    assert_eq!(w.pod_row(&pod(1)).await, (false, true));
    assert_eq!(w.status(H10).await, "confirmed");
    w.cleanup().await;
}

#[tokio::test]
async fn reconcile_state_advances_only_after_a_run_without_errors() {
    let Some(w) = world("reconciler_state").await else {
        return;
    };
    let parts = three_events(1);
    let entry = w.batch(&pod(1), "2026-10-27T10:00:30Z", 1, &parts).await;
    w.pod_life(&pod(1), H10, 3, &[(1, entry)], true).await;
    assert_eq!(w.last_success().await, None);

    w.now("2026-10-27T10:03:00Z");
    w.reconcile().await;
    assert_eq!(w.last_success().await, Some(at("2026-10-27T10:03:00Z")));

    // Another batch arrives that ClickHouse has not got; with ClickHouse gone the run cannot
    // compare it.
    let more = three_events(2);
    let entry = w.batch(&pod(2), "2026-10-27T10:04:30Z", 2, &more).await;
    w.pod_life(&pod(2), "2026-10-27T10:04:00Z", 2, &[(1, entry)], true)
        .await;
    w.now("2026-10-27T10:05:00Z");
    assert!(w.try_reconcile(w.down()).await.is_err());
    assert_eq!(
        w.last_success().await,
        Some(at("2026-10-27T10:03:00Z")),
        "a failed run leaves the state where it was"
    );

    w.now("2026-10-27T10:07:00Z");
    w.reconcile().await;
    assert_eq!(w.last_success().await, Some(at("2026-10-27T10:07:00Z")));
    w.cleanup().await;
}

#[tokio::test]
async fn with_clickhouse_down_the_hours_stay_unconfirmed_and_the_next_run_works_them_off_oldest_first()
 {
    let Some(w) = world("reconciler_outage").await else {
        return;
    };
    for (n, hour, sealed) in [
        (1u128, H10, "2026-10-27T10:00:30Z"),
        (2, H11, "2026-10-27T11:00:30Z"),
    ] {
        let parts = Parts {
            events: vec![event(n * 10, 7, 5, sealed, n)],
            ..Parts::default()
        };
        let entry = w.batch(&pod(n), sealed, n, &parts).await;
        w.pod_life(&pod(n), hour, 5, &[(1, entry)], true).await;
    }
    w.now("2026-10-27T12:20:00Z");

    let started = std::time::Instant::now();
    assert!(w.try_reconcile(w.down()).await.is_err());
    assert!(started.elapsed() < Duration::from_secs(60));
    for hour in [H10, H11] {
        assert_ne!(w.status(hour).await, "confirmed", "{hour}");
    }
    assert_eq!(w.last_success().await, None);
    assert_eq!(w.event_rows().await, 0);

    let report = w.reconcile().await;
    assert_eq!(report.parts_loaded, 2);
    assert_eq!(w.events().await, 2);
    for hour in [H10, H11] {
        assert_eq!(w.status(hour).await, "confirmed", "{hour}");
    }
    // Oldest first: the hour-10 batch went in before the hour-11 batch.
    let order: Vec<String> = w
        .handle
        .client()
        .query_raw(&format!(
            "SELECT toString(batch_id) FROM `{}`.events ORDER BY _inserted_at, received_at",
            w.db
        ))
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(order, [uuid(1).to_string(), uuid(2).to_string()]);
    w.cleanup().await;
}

#[tokio::test]
async fn a_gap_in_a_pods_manifest_sequence_is_repaired_by_listing_while_the_pod_lives() {
    let Some(w) = world("reconciler_gap").await else {
        return;
    };
    // Manifest 2 never made it to the archive; the batch it listed is only an object.
    w.batch(&pod(1), "2026-10-27T10:01:20Z", 1, &three_events(1))
        .await;
    w.manifest(&pod(1), at(H10), 0, vec![]).await;
    w.manifest(&pod(1), at(H10), 1, vec![]).await;
    w.manifest(&pod(1), at("2026-10-27T10:02:00Z"), 3, vec![])
        .await;
    w.now("2026-10-27T10:04:00Z");

    let report = w.reconcile().await;
    assert_eq!((report.pods_repaired, report.parts_loaded), (0, 1));
    assert_eq!(w.events().await, 3);
    assert_eq!(w.pod_row(&pod(1)).await, (false, false), "still alive");
    assert_eq!(
        w.reconcile().await.missing_found,
        0,
        "the gap is handled once"
    );
    w.cleanup().await;
}

#[tokio::test]
async fn manifests_sharing_a_sequence_number_under_different_keys_are_all_read() {
    let Some(w) = world("reconciler_same_seq").await else {
        return;
    };
    // Review M1: a manifest whose PUT landed but whose response was lost, retried in a later
    // minute under another key with more batches: one seq, two objects, two batch lists.
    let a = w
        .batch(&pod(1), "2026-10-27T10:00:30Z", 1, &three_events(1))
        .await;
    let b = w
        .batch(&pod(1), "2026-10-27T10:01:10Z", 2, &three_events(2))
        .await;
    w.manifest(&pod(1), at(H10), 0, vec![]).await;
    w.manifest(&pod(1), at("2026-10-27T10:01:00Z"), 1, vec![a])
        .await;
    w.manifest(&pod(1), at("2026-10-27T10:02:00Z"), 1, vec![b])
        .await;
    w.manifest(&pod(1), at("2026-10-27T10:03:00Z"), 2, vec![])
        .await;
    w.closed_marker(&pod(1), at("2026-10-27T10:04:00Z"), 2)
        .await;
    w.now("2026-10-27T10:05:00Z");

    let report = w.reconcile().await;
    assert_eq!((report.missing_found, report.parts_loaded), (2, 2));
    assert_eq!(w.events().await, 6, "both batches are loaded");
    assert_eq!(w.ledger(H10).await.unwrap().batches, 2);
    w.cleanup().await;
}

/// Fails the first listing of a pod's own prefix (what a repair does), then works.
struct FailsOnePodListing {
    inner: Arc<dyn ArchiveReader>,
    armed: AtomicBool,
}

#[async_trait]
impl ArchiveReader for FailsOnePodListing {
    async fn list(
        &self,
        bucket: ArchiveBucket,
        prefix: &str,
    ) -> Result<Vec<String>, ArchiveReadError> {
        if prefix.contains("pod=") && self.armed.swap(false, Ordering::SeqCst) {
            return Err(ArchiveReadError::Unavailable("listing failed".into()));
        }
        self.inner.list(bucket, prefix).await
    }

    async fn get(&self, bucket: ArchiveBucket, key: &str) -> Result<Vec<u8>, ArchiveReadError> {
        self.inner.get(bucket, key).await
    }
}

#[tokio::test]
async fn a_gap_repair_that_fails_is_retried_by_the_next_run() {
    let Some(w) = world("reconciler_gap_retry").await else {
        return;
    };
    // Review M3: manifest 2 never made it to the archive; the batch it listed is only an object.
    w.batch(&pod(1), "2026-10-27T10:01:20Z", 1, &three_events(1))
        .await;
    w.manifest(&pod(1), at(H10), 0, vec![]).await;
    w.manifest(&pod(1), at(H10), 1, vec![]).await;
    w.manifest(&pod(1), at("2026-10-27T10:02:00Z"), 3, vec![])
        .await;
    w.now("2026-10-27T10:04:00Z");

    let mut deps = w.deps_with(w.handle.clone());
    deps.archive = Some(Arc::new(FailsOnePodListing {
        inner: w.reader.clone(),
        armed: AtomicBool::new(true),
    }));
    let cx = wrapt_core::Ctx::system("reconciler-test", w.t.clock.clone());
    assert!(wrapt_analytics::reconcile(&deps, &cx).await.is_err());
    assert_eq!(w.events().await, 0);
    assert_eq!(w.last_success().await, None);

    let report = wrapt_analytics::reconcile(&deps, &cx).await.unwrap();
    assert_eq!(report.parts_loaded, 1, "the second run rediscovers the gap");
    assert_eq!(w.events().await, 3);
    w.cleanup().await;
}

#[tokio::test]
async fn a_repaired_pod_that_resumes_is_repaired_again_when_it_crashes_later() {
    let Some(w) = world("reconciler_resume").await else {
        return;
    };
    // Review M4: a manifest outage makes the pod look crashed and it is repaired ...
    w.manifest(&pod(1), at(H10), 0, vec![]).await;
    w.now("2026-10-27T10:20:00Z");
    assert_eq!(w.reconcile().await.pods_repaired, 1);
    assert_eq!(w.pod_row(&pod(1)).await, (false, true));

    // ... then the same process resumes writing manifests ...
    w.manifest(&pod(1), at("2026-10-27T10:21:00Z"), 1, vec![])
        .await;
    w.manifest(&pod(1), at("2026-10-27T10:22:00Z"), 2, vec![])
        .await;
    w.now("2026-10-27T10:23:00Z");
    w.reconcile().await;
    assert_eq!(
        w.pod_row(&pod(1)).await,
        (false, false),
        "newer manifests invalidate the repair"
    );

    // ... and crashes with a batch no manifest lists.
    w.batch(&pod(1), "2026-10-27T10:22:30Z", 1, &three_events(1))
        .await;
    w.now("2026-10-27T10:45:00Z");
    let report = w.reconcile().await;
    assert_eq!(report.pods_repaired, 1);
    assert_eq!(w.events().await, 3);
    assert_eq!(w.pod_row(&pod(1)).await, (false, true));
    w.cleanup().await;
}

// -- the load claim (plan `db-external-calls-analytics` D2, tests R1 to R6 and P2) ---------------

use std::sync::Mutex;

use tokio::sync::Notify;
use uuid::Uuid;
use wrapt_analytics::{
    AnalyticsPluginPurge, LeaseTiming, ReconcileGate, ReconcileProbe, reconcile_with,
};
use wrapt_core::Ctx;
use wrapt_plugins_api::{PluginPurge, PurgeCtx};

const BOUND: Duration = Duration::from_secs(30);
/// Lease timing of a short test: the lease runs 2 s and is renewed every 0.5 s.
const SHORT: LeaseTiming = LeaseTiming {
    lease: Duration::from_secs(2),
    renew_every: Duration::from_millis(500),
    grace: Duration::from_millis(500),
    settle_every: Duration::from_millis(200),
    settle_bound: Duration::from_secs(10),
};
const LOAD_BUSY: &str = "an archive load is in flight";

async fn bounded<F: std::future::Future>(what: &str, f: F) -> F::Output {
    match tokio::time::timeout(BOUND, f).await {
        Ok(out) => out,
        Err(_) => panic!("{what} did not finish within 30 s"),
    }
}

/// A gate the test holds a load at: `entered` fires when the load arrives, `open` lets it go.
/// Only the first load that arrives is held; later ones pass.
#[derive(Default)]
struct Gate {
    entered: Notify,
    open: Notify,
    holder: Mutex<Option<Uuid>>,
    used: AtomicBool,
}

impl Gate {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn hook(self: &Arc<Self>) -> ReconcileGate {
        let g = self.clone();
        Arc::new(move |holder| {
            let g = g.clone();
            Box::pin(async move {
                if g.used.swap(true, Ordering::SeqCst) {
                    return;
                }
                *g.holder.lock().unwrap() = Some(holder);
                g.entered.notify_one();
                g.open.notified().await;
            })
        })
    }

    async fn wait_entered(&self) {
        bounded("the load reaching its gate", self.entered.notified()).await;
    }

    fn release(&self) {
        self.open.notify_one();
    }

    fn holder(&self) -> Uuid {
        self.holder.lock().unwrap().expect("the gate held a load")
    }
}

fn prefix(holder: Uuid) -> String {
    format!("analytics-reconcile-{}-", holder.hyphenated())
}

/// A world with one archived batch of three events that ClickHouse lacks.
async fn seeded(name: &str) -> Option<World> {
    let w = world(name).await?;
    let entry = w
        .batch(&pod(1), "2026-10-27T10:00:30Z", 1, &three_events(1))
        .await;
    w.pod_life(&pod(1), H10, 3, &[(1, entry)], true).await;
    w.now("2026-10-27T10:03:00Z");
    Some(w)
}

type Run = tokio::task::JoinHandle<
    Result<wrapt_analytics::ReconcileReport, wrapt_analytics_api::AnalyticsError>,
>;

fn spawn_run(w: &World, probe: ReconcileProbe) -> Run {
    let deps = w.deps_with(w.handle.clone());
    let cx = Ctx::system("reconciler-test", w.t.clock.clone());
    tokio::spawn(async move { reconcile_with(&deps, &cx, &probe).await })
}

fn pg(w: &World) -> &sqlx::PgPool {
    w.t.test.admin()
}

async fn claim_count(w: &World) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM analytics.reconcile_claim")
        .fetch_one(pg(w))
        .await
        .unwrap()
}

async fn ensure_fence_row(w: &World) {
    sqlx::query("INSERT INTO analytics.purge_fence (id) VALUES (true) ON CONFLICT DO NOTHING")
        .execute(pg(w))
        .await
        .unwrap();
}

/// A claim row of a holder that is not in this process.
async fn insert_claim(w: &World, holder: Uuid, lease_seconds: i64) {
    sqlx::query(
        "INSERT INTO analytics.reconcile_claim (id, holder, batch_id, part, claimed_at, lease_until)
         VALUES ($1, $2, $3, 'events', clock_timestamp(),
                 clock_timestamp() + $4 * interval '1 second')",
    )
    .bind(Uuid::now_v7())
    .bind(holder)
    .bind(uuid(1))
    .bind(lease_seconds)
    .execute(pg(w))
    .await
    .unwrap();
}

async fn expire_claim(w: &World) {
    sqlx::query(
        "UPDATE analytics.reconcile_claim SET lease_until = clock_timestamp() - interval '1 second'",
    )
    .execute(pg(w))
    .await
    .unwrap();
}

async fn until<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..200 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{what} did not happen within 10 s");
}

async fn running(w: &World, prefix: &str) -> u64 {
    w.handle
        .client()
        .query_raw(&format!(
            "SELECT count() FROM system.processes WHERE startsWith(query_id, '{prefix}')"
        ))
        .fetch_one::<u64>()
        .await
        .unwrap()
}

/// Starts a `sleep(3)` under `prefix` and returns when ClickHouse runs it.
async fn stray(
    w: &World,
    prefix: &str,
) -> tokio::task::JoinHandle<Result<(), wrapt_clickhouse::ClickHouseError>> {
    let ch = w.handle.tagged(prefix);
    let task = tokio::spawn(async move { ch.execute("SELECT sleep(3) FORMAT Null").await });
    until("the stray query running", || async {
        running(w, prefix).await > 0
    })
    .await;
    task
}

async fn now_micros(w: &World) -> i64 {
    sqlx::query_scalar("SELECT (extract(epoch from clock_timestamp()) * 1000000)::bigint")
        .fetch_one(pg(w))
        .await
        .unwrap()
}

/// How many statements of `prefix` (the settling `KILL` and `SYSTEM` ones excluded) started after
/// `since` (microseconds), in this test's ClickHouse databases.
async fn started_after(w: &World, prefix: &str, since: i64) -> u64 {
    w.handle.execute("SYSTEM FLUSH LOGS").await.unwrap();
    w.ch_u64(&format!(
        "SELECT count() FROM system.query_log
          WHERE startsWith(query_id, '{prefix}') AND type = 'QueryStart'
            AND has(databases, '{{db}}')
            AND query_start_time_microseconds > fromUnixTimestamp64Micro({since})
            AND NOT startsWith(query, 'KILL') AND NOT startsWith(query, 'SYSTEM')"
    ))
    .await
}

fn purge_handler(w: &World) -> AnalyticsPluginPurge {
    let p = &w.t.app.platform;
    let search = Arc::new(wrapt_search::Search::new(wrapt_search::SearchDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        projects: None,
    }));
    AnalyticsPluginPurge::new(w.deps_with(w.handle.clone()), search)
}

// -- R1 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn r1_no_transaction_is_open_while_clickhouse_is_written() {
    let Some(w) = seeded("reconciler_r1").await else {
        return;
    };
    ensure_fence_row(&w).await;
    let gate = Gate::new();
    let run = spawn_run(
        &w,
        ReconcileProbe {
            before_insert: Some(gate.hook()),
            ..ReconcileProbe::default()
        },
    );
    gate.wait_entered().await;
    let mut tx = pg(&w).begin().await.unwrap();
    sqlx::query("SELECT 1 FROM analytics.purge_fence WHERE id FOR UPDATE NOWAIT")
        .execute(&mut *tx)
        .await
        .expect("(b) the purge fence row is free");
    tx.rollback().await.unwrap();
    let idle: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity
          WHERE datname = current_database() AND pid <> pg_backend_pid()
            AND state LIKE 'idle in transaction%'",
    )
    .fetch_one(pg(&w))
    .await
    .unwrap();
    assert_eq!(idle, 0, "(c) no backend idles in a transaction");
    assert_eq!(claim_count(&w).await, 1, "(d) the claim row exists");
    gate.release();
    assert_eq!(
        bounded("the run", run).await.unwrap().unwrap().parts_loaded,
        1
    );
    assert_eq!(claim_count(&w).await, 0);
    w.cleanup().await;
}

// -- R2 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn r2_a_load_claimed_after_the_fence_was_set_never_starts() {
    let Some(w) = seeded("reconciler_r2").await else {
        return;
    };
    // A first run records the part missing and fails its insert: the next run loads it first.
    let failed = bounded(
        "the failing run",
        spawn_run(
            &w,
            ReconcileProbe {
                fail_insert: true,
                ..ReconcileProbe::default()
            },
        ),
    )
    .await
    .unwrap();
    assert!(failed.is_err());
    assert_eq!(w.missing().await, [("events".to_owned(), false)]);
    ensure_fence_row(&w).await;
    sqlx::query("UPDATE analytics.purge_fence SET purging_since = clock_timestamp() WHERE id")
        .execute(pg(&w))
        .await
        .unwrap();
    let answer = bounded("the fenced run", spawn_run(&w, ReconcileProbe::default()))
        .await
        .unwrap();
    assert_eq!(answer, Err(wrapt_analytics_api::AnalyticsError::Disabled));
    assert_eq!(claim_count(&w).await, 0);
    assert_eq!(w.event_rows().await, 0);
    w.cleanup().await;
}

// -- R3 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn r3_a_holder_paused_past_its_lease_does_not_insert() {
    let Some(w) = seeded("reconciler_r3").await else {
        return;
    };
    let gate = Gate::new();
    let run = spawn_run(
        &w,
        ReconcileProbe {
            before_insert: Some(gate.hook()),
            timing: SHORT,
            ..ReconcileProbe::default()
        },
    );
    gate.wait_entered().await;
    let holder = gate.holder();
    // Renewals are refused from now on; a recoverer takes the row over, settles and deletes it.
    expire_claim(&w).await;
    let since = now_micros(&w).await;
    let handler = purge_handler(&w);
    let cx = Ctx::system("purge-test", w.t.clock.clone());
    let recovered = bounded(
        "the recovery",
        handler.purge(PurgeCtx {
            plugin: "analytics",
            cx: &cx,
        }),
    )
    .await;
    if let Err(e) = recovered {
        assert_ne!(e.0, LOAD_BUSY, "{e:?}");
    }
    assert_eq!(claim_count(&w).await, 0, "the recoverer deleted the row");
    // The holder stays paused past its lease: its own deadline has passed when it resumes.
    tokio::time::sleep(SHORT.lease + Duration::from_millis(500)).await;
    gate.release();
    let ended = bounded("the paused load", run).await.unwrap();
    assert!(ended.is_err(), "the holder stopped: {ended:?}");
    assert_eq!(started_after(&w, &prefix(holder), since).await, 0);
    assert_eq!(w.event_rows().await, 0, "no event of the part landed");
    w.cleanup().await;
}

// -- R4 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn r4_a_dead_holder_whose_part_landed_is_recovered_and_the_part_loaded_again() {
    let Some(w) = seeded("reconciler_r4").await else {
        return;
    };
    let failed = bounded(
        "the failing run",
        spawn_run(
            &w,
            ReconcileProbe {
                fail_insert: true,
                ..ReconcileProbe::default()
            },
        ),
    )
    .await
    .unwrap();
    assert!(failed.is_err());
    // The dead holder's insert had landed, its row and a statement of it are still there.
    w.ch_events(&three_events(1).events).await;
    let dead = Uuid::now_v7();
    insert_claim(&w, dead, 120).await;
    let stray = stray(&w, &format!("{}stray-", prefix(dead))).await;
    expire_claim(&w).await;

    let report = bounded("the next run", spawn_run(&w, ReconcileProbe::default()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(report.parts_loaded, 1);
    let ended = bounded("the stray query", stray).await.unwrap();
    assert!(
        ended.is_err(),
        "the dead holder's query was killed: {ended:?}"
    );
    assert_eq!(claim_count(&w).await, 0);
    assert_eq!(w.missing().await, [("events".to_owned(), true)]);
    assert_eq!(
        w.ch_u64(&format!(
            "SELECT count(DISTINCT uuid) FROM `{{db}}`.events WHERE batch_id = '{}'",
            uuid(1)
        ))
        .await,
        3,
        "every event of the part is there once by uuid"
    );
    w.cleanup().await;
}

// -- R5 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn r5_a_failed_or_cancelled_load_settles_and_releases_its_claim() {
    let Some(w) = seeded("reconciler_r5").await else {
        return;
    };
    // An injected insert error, with a statement of the holder still running.
    let gate = Gate::new();
    let run = spawn_run(
        &w,
        ReconcileProbe {
            before_insert: Some(gate.hook()),
            fail_insert: true,
            ..ReconcileProbe::default()
        },
    );
    gate.wait_entered().await;
    let first = stray(&w, &format!("{}stray-", prefix(gate.holder()))).await;
    gate.release();
    assert!(bounded("the failed run", run).await.unwrap().is_err());
    let ended = bounded("the stray query", first).await.unwrap();
    assert!(ended.is_err(), "the holder's query was settled: {ended:?}");
    assert_eq!(claim_count(&w).await, 0, "the row went once settled");
    assert_eq!(w.missing().await, [("events".to_owned(), false)]);
    assert_eq!(w.event_rows().await, 0);

    // The next run loads the part.
    let report = bounded("the next run", spawn_run(&w, ReconcileProbe::default()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(report.parts_loaded, 1);
    assert_eq!(w.missing().await, [("events".to_owned(), true)]);
    w.cleanup().await;
}

#[tokio::test]
async fn r5b_a_cancelled_load_settles_and_deletes_its_row() {
    let Some(w) = seeded("reconciler_r5b").await else {
        return;
    };
    let gate = Gate::new();
    let run = spawn_run(
        &w,
        ReconcileProbe {
            before_insert: Some(gate.hook()),
            ..ReconcileProbe::default()
        },
    );
    gate.wait_entered().await;
    let second = stray(&w, &format!("{}stray-", prefix(gate.holder()))).await;
    run.abort();
    let _ = bounded("the aborted run", run).await;
    until("the cancelled load's row deleted", || async {
        claim_count(&w).await == 0
    })
    .await;
    let ended = bounded("the stray query", second).await.unwrap();
    assert!(
        ended.is_err(),
        "the cancelled load's query was settled: {ended:?}"
    );
    assert_eq!(w.event_rows().await, 0);
    w.cleanup().await;
}

// -- R6 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn r6_a_completed_load_leaves_no_row_and_sets_loaded_at() {
    let Some(w) = seeded("reconciler_r6").await else {
        return;
    };
    let report = bounded("the run", spawn_run(&w, ReconcileProbe::default()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(report.parts_loaded, 1);
    assert_eq!(claim_count(&w).await, 0);
    assert_eq!(w.missing().await, [("events".to_owned(), true)]);
    assert_eq!(w.events().await, 3);
    w.cleanup().await;
}

// -- P2 (the Analytics plugin purge, step 0) -----------------------------------------------------

#[tokio::test]
async fn p2_the_plugin_purge_refuses_a_live_load_claim_and_recovers_a_dead_one() {
    let Some(w) = seeded("reconciler_p2").await else {
        return;
    };
    let handler = purge_handler(&w);
    let cx = Ctx::system("purge-test", w.t.clock.clone());
    let ctx = || PurgeCtx {
        plugin: "analytics",
        cx: &cx,
    };
    let old = Uuid::now_v7();
    insert_claim(&w, old, 120).await;
    let err = bounded("the purge", handler.purge(ctx()))
        .await
        .expect_err("a live claim fails the purge");
    assert_eq!(err.0, LOAD_BUSY, "{err:?}");
    assert_eq!(claim_count(&w).await, 1);

    let stray = stray(&w, &format!("{}stray-", prefix(old))).await;
    expire_claim(&w).await;
    let settled = bounded("the purge", handler.purge(ctx())).await;
    if let Err(e) = settled {
        assert_ne!(e.0, LOAD_BUSY, "{e:?}");
    }
    assert_eq!(claim_count(&w).await, 0, "the dead claim was recovered");
    let ended = bounded("the stray query", stray).await.unwrap();
    assert!(ended.is_err(), "its query was killed: {ended:?}");
    w.cleanup().await;
}

// -- R8 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn r8_an_interrupted_recovery_does_not_lose_the_old_prefix() {
    let Some(w) = seeded("reconciler_r8").await else {
        return;
    };
    let handler = purge_handler(&w);
    let cx = Ctx::system("purge-test", w.t.clock.clone());
    let ctx = || PurgeCtx {
        plugin: "analytics",
        cx: &cx,
    };
    let old = Uuid::now_v7();
    insert_claim(&w, old, 120).await;
    expire_claim(&w).await;
    wrapt_analytics::settle_hold::hold(old);

    // The recovery takes the row over, then is cancelled while it looks at the old prefix: no
    // hand-back runs, the row stays under the recoverer that is gone.
    // Cancel only once the takeover has committed (polled, so a loaded machine cannot race it).
    let watch = async {
        for _ in 0..400 {
            let holder: Option<(Uuid,)> =
                sqlx::query_as("SELECT holder FROM analytics.reconcile_claim")
                    .fetch_optional(pg(&w))
                    .await
                    .unwrap();
            if holder.is_some_and(|(h,)| h != old) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    };
    let took_over = tokio::select! {
        r = handler.purge(ctx()) => panic!("the held recovery finished: {:?}", r.is_ok()),
        t = watch => t,
    };
    assert!(took_over, "the takeover committed");

    // The next recoverer must still settle the original prefix: the row stays while it is unsettled.
    expire_claim(&w).await;
    let err = bounded("the purge", handler.purge(ctx()))
        .await
        .expect_err("the old prefix is still unsettled");
    assert_eq!(err.0, LOAD_BUSY, "{err:?}");
    assert_eq!(claim_count(&w).await, 1, "the claim is not released");

    wrapt_analytics::settle_hold::release(old);
    expire_claim(&w).await;
    let settled = bounded("the purge", handler.purge(ctx())).await;
    if let Err(e) = settled {
        assert_ne!(e.0, LOAD_BUSY, "{e:?}");
    }
    assert_eq!(claim_count(&w).await, 0);
    w.cleanup().await;
}

// -- R7 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn r7_a_recovery_that_cannot_settle_hands_the_row_back_to_the_old_holder() {
    let Some(w) = seeded("reconciler_r7").await else {
        return;
    };
    let handler = purge_handler(&w);
    let cx = Ctx::system("purge-test", w.t.clock.clone());
    let ctx = || PurgeCtx {
        plugin: "analytics",
        cx: &cx,
    };
    let old = Uuid::now_v7();
    insert_claim(&w, old, 120).await;
    expire_claim(&w).await;
    wrapt_analytics::settle_hold::hold(old);

    for _ in 0..2 {
        let err = bounded("the purge", handler.purge(ctx()))
            .await
            .expect_err("an unsettled claim fails the purge");
        assert_eq!(err.0, LOAD_BUSY, "{err:?}");
        let (holder, expired): (Uuid, bool) = sqlx::query_as(
            "SELECT holder, lease_until <= clock_timestamp() FROM analytics.reconcile_claim",
        )
        .fetch_one(pg(&w))
        .await
        .unwrap();
        assert_eq!(holder, old, "the row is the old holder's again");
        assert!(expired, "and expired");
    }

    // Settled at last: the next recoverer proceeds.
    wrapt_analytics::settle_hold::release(old);
    let settled = bounded("the purge", handler.purge(ctx())).await;
    if let Err(e) = settled {
        assert_ne!(e.0, LOAD_BUSY, "{e:?}");
    }
    assert_eq!(claim_count(&w).await, 0);
    w.cleanup().await;
}
