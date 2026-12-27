//! A12: batching, acknowledgements, manifests and back-pressure against fake sinks (plan DT3 D4
//! to D6). Time is paused: the clock follows tokio's, so the 500 ms seal, the minute manifests
//! and the ten-minute retry window run in virtual time. Fictional data only.

#![allow(clippy::unwrap_used, clippy::expect_used, unused_must_use)]

use crate::rows;
use crate::support::sinks;

use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use rows::{consent, event, forward, id, pii, rows as events_only};
use sinks::{FakeSink, FakeStore};
use tokio::time::sleep;
use wrapt_analytics_ingest::archive::{self, Record};
use wrapt_analytics_ingest::manifest::ClosedMarker;
use wrapt_collect::batch::{BrowserAdmission, Ingestor, Pressure, PressureLevel, Rows, ServerAck};
use wrapt_collect::clock::Clock;
use wrapt_collect::config::BatchConfig;
use wrapt_collect::limits::allowed_rate;
use wrapt_collect::sinks::{ArchiveBucket, Table};

/// 2026-10-27 10:00:20 UTC, in Unix ms.
const START: &str = "2026-10-27T10:00:20Z";

fn ms(at: &str) -> i64 {
    at.parse::<Timestamp>().unwrap().as_millisecond()
}

fn cfg() -> BatchConfig {
    BatchConfig {
        max_age_ms: 500,
        max_rows: 1000,
        max_bytes: 1_000_000,
        queue_bytes: 100_000_000,
        retry_window_secs: 600,
        retry_initial_ms: 200,
        retry_max_ms: 5_000,
        sink_timeout_secs: 30,
        shutdown_grace_secs: 30,
    }
}

struct Rig {
    ingestor: Ingestor,
    sink: Arc<FakeSink>,
    store: Arc<FakeStore>,
}

fn rig(cfg: BatchConfig) -> Rig {
    let sink = Arc::new(FakeSink::default());
    let store = Arc::new(FakeStore::default());
    let ingestor = Ingestor::start(
        cfg,
        "collect",
        Clock::starting_at(START.parse().unwrap()),
        sink.clone(),
        store.clone(),
    );
    Rig {
        ingestor,
        sink,
        store,
    }
}

fn one_event(n: u128) -> Rows {
    events_only(vec![event(n, 7, ms(START))])
}

async fn wait(d: Duration) {
    sleep(d).await;
}

// ---- sealing ----------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_batch_seals_after_the_age_limit() {
    let r = rig(cfg());
    assert_eq!(
        r.ingestor.submit_browser(one_event(1)),
        BrowserAdmission::Accepted
    );
    wait(Duration::from_millis(499)).await;
    assert!(r.sink.inserted().is_empty());
    wait(Duration::from_millis(10)).await;
    assert_eq!(r.sink.inserted_into(Table::Events).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_batch_seals_at_the_row_limit() {
    let r = rig(BatchConfig {
        max_rows: 3,
        ..cfg()
    });
    r.ingestor
        .submit_browser(events_only(vec![event(1, 7, 1), event(2, 7, 1)]));
    wait(Duration::from_millis(10)).await;
    assert!(
        r.sink.inserted().is_empty(),
        "two rows stay below the limit"
    );
    r.ingestor.submit_browser(one_event(3));
    wait(Duration::from_millis(10)).await;
    let inserted = r.sink.inserted_into(Table::Events);
    assert_eq!(inserted.len(), 1);
    assert_eq!(inserted[0].rows, 3);
}

#[tokio::test(start_paused = true)]
async fn a_batch_seals_at_the_byte_limit() {
    let one = one_event(1).approx_bytes();
    let r = rig(BatchConfig {
        max_bytes: one * 2,
        ..cfg()
    });
    r.ingestor.submit_browser(one_event(1));
    wait(Duration::from_millis(10)).await;
    assert!(r.sink.inserted().is_empty());
    r.ingestor.submit_browser(one_event(2));
    wait(Duration::from_millis(10)).await;
    assert_eq!(r.sink.inserted_into(Table::Events).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn every_row_carries_the_batch_id() {
    let r = rig(cfg());
    let request = Rows {
        events: vec![event(1, 7, ms(START)), event(2, 7, ms(START))],
        consent_records: vec![consent(3, 7, ms(START))],
        identify_rows: vec![pii(4, ms(START))],
        forward_rows: vec![forward(5)],
    };
    assert_eq!(r.ingestor.submit_server(request).await, ServerAck::Durable);
    let inserted = r.sink.inserted();
    let batch_id = inserted[0].batch_id;
    assert_eq!(
        inserted.iter().map(|i| i.table).collect::<Vec<_>>(),
        vec![
            Table::Events,
            Table::ConsentRecords,
            Table::IdentifyPiiQueue,
            Table::ForwardContext
        ],
        "one insert per table, events first"
    );
    for i in &inserted {
        assert_eq!(i.batch_id, batch_id);
        if i.table != Table::ForwardContext {
            assert!(
                i.row_batch_ids.iter().all(|b| *b == batch_id),
                "{:?}",
                i.table
            );
            assert_eq!(i.row_batch_ids.len(), i.rows);
        }
    }
    assert_ne!(batch_id, uuid::Uuid::nil());
}

#[tokio::test(start_paused = true)]
async fn two_pods_started_together_have_different_ids() {
    let a = rig(cfg());
    let b = rig(cfg());
    assert_ne!(a.ingestor.pod(), b.ingestor.pod());
    assert!(a.ingestor.pod().starts_with("collect-"));
}

// ---- archive objects and manifests ------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn the_registration_manifest_is_written_before_the_first_archive_object() {
    let r = rig(cfg());
    assert_eq!(
        r.ingestor.submit_server(one_event(1)).await,
        ServerAck::Durable
    );
    wait(Duration::from_secs(1)).await;
    let puts = r.store.puts();
    assert!(puts[0].key.starts_with("manifests/"), "{}", puts[0].key);
    assert!(puts[0].key.ends_with("-0.json"));
    let registration =
        wrapt_analytics_ingest::manifest::Manifest::from_bytes(&puts[0].body).unwrap();
    assert_eq!(registration.seq, 0);
    assert!(registration.batches.is_empty());
    assert_eq!(registration.pod, r.ingestor.pod());
    assert!(puts.iter().any(|p| p.key.starts_with("events/v1/")));
}

#[tokio::test(start_paused = true)]
async fn no_archive_object_is_written_while_the_registration_fails() {
    let r = rig(cfg());
    r.store.fail_manifests(true);
    // ClickHouse is up, so the request is durable without the archive.
    assert_eq!(
        r.ingestor.submit_server(one_event(1)).await,
        ServerAck::Durable
    );
    // A browser batch keeps retrying; none of the attempts may write an object.
    r.ingestor.submit_browser(one_event(2));
    wait(Duration::from_secs(30)).await;
    assert!(r.store.attempts() > 2, "the registration is retried");
    assert!(r.store.puts().is_empty(), "{:?}", r.store.puts());
    // Recovery: the registration comes first, then the objects.
    r.store.fail_manifests(false);
    wait(Duration::from_secs(30)).await;
    let puts = r.store.puts();
    assert!(puts[0].key.ends_with("-0.json"));
    assert!(puts.iter().any(|p| p.key.starts_with("events/v1/")));
}

#[tokio::test(start_paused = true)]
async fn the_archive_holds_events_and_consent_records_and_the_pii_object_only_with_traits() {
    let r = rig(cfg());
    // A batch without traits.
    r.ingestor.submit_server(one_event(1)).await;
    wait(Duration::from_secs(1)).await;
    assert!(r.store.puts_under("pii/").is_empty());
    // A batch with traits.
    let with_traits = Rows {
        events: vec![event(10, 7, ms(START))],
        consent_records: vec![consent(11, 7, ms(START))],
        identify_rows: vec![pii(12, ms(START))],
        ..Rows::default()
    };
    assert_eq!(
        r.ingestor.submit_server(with_traits).await,
        ServerAck::Durable
    );
    wait(Duration::from_secs(1)).await;

    let pii_puts = r.store.puts_under("pii/");
    assert_eq!(pii_puts.len(), 1);
    assert_eq!(pii_puts[0].bucket, ArchiveBucket::Pii);
    let pii_records = archive::decode(&pii_puts[0].body).unwrap();
    assert!(matches!(pii_records.as_slice(), [Record::Pii(p)] if p.uuid == id(12)));

    let object_puts = r.store.puts_under("events/");
    assert_eq!(object_puts.len(), 2);
    assert!(
        object_puts
            .iter()
            .all(|p| p.bucket == ArchiveBucket::Events)
    );
    let records = archive::decode(&object_puts[1].body).unwrap();
    assert_eq!(records.len(), 2);
    assert!(matches!(&records[0], Record::Event(e) if e.uuid == id(10)));
    assert!(matches!(&records[1], Record::Consent(c) if c.uuid == id(11)));
    // The PII object is written before the event object of the same batch.
    let order: Vec<String> = r.store.puts().into_iter().map(|p| p.key).collect();
    let pii_at = order.iter().position(|k| k.starts_with("pii/")).unwrap();
    let object_at = order
        .iter()
        .position(|k| {
            k.starts_with("events/")
                && k.ends_with(&format!("{}.ndjson.zst", records_batch(&records)))
        })
        .unwrap();
    assert!(pii_at < object_at);
    // The keys share the batch id; the PII bytes are not in the event object.
    assert!(
        pii_puts[0]
            .key
            .ends_with(&format!("{}.ndjson.zst", records_batch(&records)))
    );
    // The trait values are not in the event object.
    assert!(records.iter().all(|r| !matches!(r, Record::Pii(_))));
}

fn records_batch(records: &[Record]) -> uuid::Uuid {
    match &records[0] {
        Record::Event(e) => e.batch_id,
        _ => unreachable!(),
    }
}

#[tokio::test(start_paused = true)]
async fn minute_manifests_are_written_also_when_empty_with_sequence_numbers() {
    let r = rig(cfg());
    // 10:00:20 start: a batch at once, then three minute boundaries pass.
    r.ingestor.submit_server(one_event(1)).await;
    wait(Duration::from_secs(60 + 60 + 60)).await;
    let manifests = r.store.manifests();
    let seqs: Vec<u64> = manifests.iter().map(|m| m.seq).collect();
    assert_eq!(seqs, vec![0, 1, 2, 3], "{manifests:?}");
    assert!(manifests.iter().all(|m| m.pod == r.ingestor.pod()));
    // The batch is listed in the manifest of the minute it was archived in (10:00).
    assert_eq!(
        manifests[1].minute,
        "2026-10-27T10:00:00Z".parse::<Timestamp>().unwrap()
    );
    assert_eq!(manifests[1].batches.len(), 1);
    let listed = &manifests[1].batches[0];
    assert_eq!(listed.rows, 1);
    assert_eq!(listed.rows_by_property.get(&7), Some(&1));
    assert_eq!(listed.consent_rows, 0);
    assert!(listed.pii_key.is_none());
    assert!(listed.key.starts_with("events/v1/dt=2026-10-27/hh=10/pod="));
    // Empty minutes follow.
    assert_eq!(
        manifests[2].minute,
        "2026-10-27T10:01:00Z".parse::<Timestamp>().unwrap()
    );
    assert!(manifests[2].batches.is_empty());
    assert!(manifests[3].batches.is_empty());
    assert!(manifests[3].pending_since.is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_manifest_reports_the_oldest_pending_receive_time_per_property() {
    let r = rig(cfg());
    // Archive objects fail, manifests work; ClickHouse is down too: the batch stays pending.
    r.store.fail_objects(true);
    r.sink.set_down(true);
    let received = ms("2026-10-27T10:00:10Z");
    r.ingestor.submit_browser(events_only(vec![
        event(1, 7, received),
        event(2, 7, received + 5_000),
        event(3, 9, received + 7_000),
    ]));
    wait(Duration::from_secs(61)).await;
    let manifests = r.store.manifests();
    let first = manifests.iter().find(|m| m.seq == 1).unwrap();
    assert!(first.batches.is_empty());
    assert_eq!(
        first.pending_since.get(&7).copied(),
        Some(Timestamp::from_millisecond(received).unwrap())
    );
    assert_eq!(
        first.pending_since.get(&9).copied(),
        Some(Timestamp::from_millisecond(received + 7_000).unwrap())
    );
}

#[tokio::test(start_paused = true)]
async fn a_failed_manifest_keeps_its_batches_for_the_next_one_and_the_sequence_does_not_skip() {
    let r = rig(cfg());
    r.ingestor.submit_server(one_event(1)).await;
    wait(Duration::from_secs(1)).await;
    r.store.fail_manifests(true);
    wait(Duration::from_secs(60)).await;
    r.store.fail_manifests(false);
    wait(Duration::from_secs(60)).await;
    let manifests = r.store.manifests();
    let seqs: Vec<u64> = manifests.iter().map(|m| m.seq).collect();
    assert_eq!(seqs, vec![0, 1], "{manifests:?}");
    assert_eq!(manifests[1].batches.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_manifest_whose_put_persisted_but_errored_is_retried_with_the_same_key_and_body() {
    let r = rig(cfg());
    r.ingestor.submit_server(one_event(1)).await; // batch A, archived at 10:00:20
    wait(Duration::from_secs(1)).await;
    r.store.persist_then_fail_manifests(1);
    wait(Duration::from_secs(60)).await; // the 10:01 tick: seq 1 is stored, the answer is lost
    r.ingestor.submit_server(one_event(2)).await; // batch B, archived after the first attempt
    wait(Duration::from_secs(120)).await; // the retry, then the next manifest
    let puts: Vec<_> = r
        .store
        .puts_under("manifests/")
        .into_iter()
        .filter(|p| p.key.ends_with(".json"))
        .collect();
    let seq_of = |p: &sinks::Put| {
        wrapt_analytics_ingest::manifest::Manifest::from_bytes(&p.body)
            .unwrap()
            .seq
    };
    let seq1: Vec<_> = puts.iter().filter(|p| seq_of(p) == 1).collect();
    let mut keys: Vec<_> = seq1.iter().map(|p| p.key.clone()).collect();
    keys.dedup();
    assert_eq!(
        keys.len(),
        1,
        "seq 1 was written under several keys: {keys:?}"
    );
    assert!(seq1.len() >= 2, "the retry did not happen");
    assert!(
        seq1.iter().all(|p| p.body == seq1[0].body),
        "the body changed"
    );
    let manifests = r.store.manifests();
    let mut listed: Vec<uuid::Uuid> = Vec::new();
    for m in manifests.iter().filter(|m| m.seq >= 1) {
        for b in &m.batches {
            if !listed.contains(&b.batch_id) {
                listed.push(b.batch_id);
            }
        }
    }
    assert_eq!(
        listed.len(),
        2,
        "a batch is missing from the manifests: {manifests:?}"
    );
    let seq1_batches = wrapt_analytics_ingest::manifest::Manifest::from_bytes(&seq1[0].body)
        .unwrap()
        .batches
        .len();
    assert_eq!(
        seq1_batches, 1,
        "the retried manifest must keep its original batches"
    );
}

#[tokio::test(start_paused = true)]
async fn graceful_shutdown_flushes_and_writes_the_final_manifest_and_the_closed_marker() {
    let r = rig(cfg());
    r.ingestor.submit_browser(one_event(1));
    // The batch is still open (the age limit has not passed).
    r.ingestor.shutdown().await;
    assert_eq!(r.sink.inserted_into(Table::Events).len(), 1);
    let puts = r.store.puts();
    let last = puts.last().unwrap();
    assert!(last.key.ends_with("/closed"), "{}", last.key);
    let marker: ClosedMarker = serde_json::from_slice(&last.body).unwrap();
    assert_eq!(marker.pod, r.ingestor.pod());
    let manifests = r.store.manifests();
    let final_manifest = manifests.last().unwrap();
    assert_eq!(marker.last_seq, final_manifest.seq);
    assert_eq!(final_manifest.batches.len(), 1);
    assert!(final_manifest.pending_since.is_empty());
    // After shutdown nothing is accepted.
    assert_eq!(
        r.ingestor.submit_browser(one_event(2)),
        BrowserAdmission::Dropped
    );
    assert_eq!(
        r.ingestor.submit_server(one_event(3)).await,
        ServerAck::Unavailable
    );
}

#[tokio::test(start_paused = true)]
async fn an_archive_write_that_completes_after_the_shutdown_deadline_leaves_the_pod_unclosed() {
    let r = rig(BatchConfig {
        shutdown_grace_secs: 10,
        ..cfg()
    });
    wait(Duration::from_secs(1)).await; // the registration manifest is written
    r.store.slow_objects(25_000);
    r.ingestor.submit_browser(one_event(1));
    r.ingestor.shutdown().await; // the grace (10 s) ends while the archive PUT (25 s) is running
    wait(Duration::from_secs(60)).await; // the PUT completes later
    let puts = r.store.puts();
    assert!(
        !puts.iter().any(|p| p.key.ends_with("/closed")),
        "a pod with an archive write in flight must stay eligible for repair: {:?}",
        puts.iter().map(|p| &p.key).collect::<Vec<_>>()
    );
    let manifests = r.store.manifests();
    assert!(
        manifests.iter().all(|m| m.batches.is_empty()),
        "the final manifest must not claim the unfinished batch: {manifests:?}"
    );
    assert!(
        puts.iter().any(|p| p.key.starts_with("events/")),
        "the late archive object is in the store, for the repair to find"
    );
}

#[tokio::test(start_paused = true)]
async fn deliveries_finishing_inside_the_grace_are_listed_and_the_pod_is_closed() {
    let r = rig(BatchConfig {
        shutdown_grace_secs: 10,
        ..cfg()
    });
    wait(Duration::from_secs(1)).await;
    r.store.slow_objects(3_000);
    r.ingestor.submit_browser(one_event(1));
    r.ingestor.shutdown().await;
    let puts = r.store.puts();
    assert!(puts.last().unwrap().key.ends_with("/closed"));
    let manifests = r.store.manifests();
    assert_eq!(manifests.last().unwrap().batches.len(), 1, "{manifests:?}");
}

// ---- acknowledgements -------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_server_request_is_durable_when_either_sink_took_the_batch() {
    // ClickHouse down, archive up.
    let r = rig(cfg());
    r.sink.set_down(true);
    assert_eq!(
        r.ingestor.submit_server(one_event(1)).await,
        ServerAck::Durable
    );
    assert_eq!(r.store.puts_under("events/").len(), 1);
    // Archive down, ClickHouse up.
    let r = rig(cfg());
    r.store.set_down(true);
    assert_eq!(
        r.ingestor.submit_server(one_event(2)).await,
        ServerAck::Durable
    );
    assert_eq!(r.sink.inserted_into(Table::Events).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_server_request_gets_503_when_both_sinks_are_down() {
    let r = rig(cfg());
    r.sink.set_down(true);
    r.store.set_down(true);
    assert_eq!(
        r.ingestor.submit_server(one_event(1)).await,
        ServerAck::Unavailable
    );
    // Nothing landed, so the batch was refused rather than retried for ten minutes.
    wait(Duration::from_secs(700)).await;
    assert_eq!(r.ingestor.counters().batches_dropped, 1);
    assert_eq!(r.ingestor.pressure().queued_bytes, 0);
}

#[tokio::test(start_paused = true)]
async fn a_partly_inserted_unarchived_batch_keeps_retrying_its_archive_write() {
    let r = rig(cfg());
    r.store.set_down(true);
    r.sink.fail_table(Table::ConsentRecords, true);
    let request = Rows {
        events: vec![event(1, 7, ms(START))],
        consent_records: vec![consent(2, 7, ms(START))],
        ..Rows::default()
    };
    // Events landed, consent did not, nothing archived: not durable.
    assert_eq!(
        r.ingestor.submit_server(request).await,
        ServerAck::Unavailable
    );
    wait(Duration::from_secs(20)).await;
    assert!(r.store.puts().is_empty());
    assert!(r.store.attempts() > 1, "the archive write is retried");
    // The archive recovers: the object is written (the reconciler repairs consent from it).
    r.store.set_down(false);
    wait(Duration::from_secs(20)).await;
    let objects = r.store.puts_under("events/");
    assert_eq!(objects.len(), 1);
    assert_eq!(archive::decode(&objects[0].body).unwrap().len(), 2);
    assert_eq!(r.ingestor.counters().archive_batches_ok, 1);
}

#[tokio::test(start_paused = true)]
async fn a_browser_batch_is_retried_for_ten_minutes_and_then_dropped() {
    let r = rig(cfg());
    r.sink.set_down(true);
    r.store.set_down(true);
    assert_eq!(
        r.ingestor.submit_browser(one_event(1)),
        BrowserAdmission::Accepted
    );
    wait(Duration::from_secs(9 * 60)).await;
    assert_eq!(r.ingestor.counters().batches_dropped, 0);
    assert!(r.sink.attempts() > 10, "retried with backoff");
    assert!(r.ingestor.pressure().queued_bytes > 0);
    wait(Duration::from_secs(2 * 60)).await;
    let counters = r.ingestor.counters();
    assert_eq!(counters.batches_dropped, 1);
    assert_eq!(counters.rows_dropped, 1);
    assert_eq!(r.ingestor.pressure().queued_bytes, 0);
    let attempts = r.sink.attempts();
    wait(Duration::from_secs(60)).await;
    assert_eq!(r.sink.attempts(), attempts, "no attempt after the drop");
}

#[tokio::test(start_paused = true)]
async fn a_browser_batch_that_recovers_inside_the_window_lands() {
    let r = rig(cfg());
    r.sink.set_down(true);
    r.store.set_down(true);
    r.ingestor.submit_browser(one_event(1));
    wait(Duration::from_secs(5 * 60)).await;
    r.sink.set_down(false);
    r.store.set_down(false);
    wait(Duration::from_secs(10)).await;
    assert_eq!(r.sink.inserted_into(Table::Events).len(), 1);
    assert_eq!(r.store.puts_under("events/").len(), 1);
    assert_eq!(r.ingestor.counters().batches_dropped, 0);
}

// ---- back-pressure ----------------------------------------------------------------------

#[test]
fn pressure_levels_follow_the_thresholds() {
    let at = |used| {
        Pressure {
            queued_bytes: used,
            capacity_bytes: 100,
        }
        .level()
    };
    assert_eq!(at(0), PressureLevel::Normal);
    assert_eq!(at(49), PressureLevel::Normal);
    assert_eq!(at(50), PressureLevel::Limiting);
    assert_eq!(at(79), PressureLevel::Limiting);
    assert_eq!(at(80), PressureLevel::RefuseServer);
    assert_eq!(at(99), PressureLevel::RefuseServer);
    assert_eq!(at(100), PressureLevel::Full);
}

#[test]
fn the_per_key_rate_is_the_larger_of_the_floor_and_three_times_the_peak() {
    assert_eq!(allowed_rate(0.0), 2_000);
    assert_eq!(allowed_rate(500.0), 2_000);
    assert_eq!(allowed_rate(1_000.0), 3_000);
    assert_eq!(allowed_rate(f64::NAN), 2_000);
}

/// A rig whose sinks are down so queued rows stay queued, with room for exactly ten rows.
fn full_queue_rig() -> (Rig, u64) {
    let size = one_event(1).approx_bytes();
    let r = rig(BatchConfig {
        queue_bytes: size * 10,
        ..cfg()
    });
    r.sink.set_down(true);
    r.store.set_down(true);
    (r, size)
}

#[tokio::test(start_paused = true)]
async fn server_requests_get_429_above_80_percent_and_browser_rows_drop_at_100_percent() {
    let (r, _) = full_queue_rig();
    for n in 0..7 {
        assert_eq!(
            r.ingestor.submit_browser(one_event(n)),
            BrowserAdmission::Accepted
        );
    }
    assert_eq!(r.ingestor.pressure().level(), PressureLevel::Limiting);
    for n in 7..10 {
        assert_eq!(
            r.ingestor.submit_browser(one_event(n)),
            BrowserAdmission::Accepted
        );
    }
    assert_eq!(r.ingestor.pressure().level(), PressureLevel::Full);
    assert_eq!(
        r.ingestor.submit_server(one_event(101)).await,
        ServerAck::Overloaded {
            retry_after_secs: 5
        }
    );
    assert_eq!(
        r.ingestor.submit_browser(one_event(102)),
        BrowserAdmission::Dropped
    );
    let counters = r.ingestor.counters();
    assert_eq!(counters.server_requests_overloaded, 1);
    assert_eq!(counters.browser_rows_overflowed, 1);
}

#[tokio::test(start_paused = true)]
async fn browser_rows_are_accepted_between_80_and_100_percent() {
    let (r, _) = full_queue_rig();
    for n in 0..8 {
        assert_eq!(
            r.ingestor.submit_browser(one_event(n)),
            BrowserAdmission::Accepted
        );
    }
    assert_eq!(r.ingestor.pressure().level(), PressureLevel::RefuseServer);
    assert_eq!(
        r.ingestor.submit_browser(one_event(9)),
        BrowserAdmission::Accepted
    );
    assert_eq!(
        r.ingestor.submit_server(one_event(10)).await,
        ServerAck::Overloaded {
            retry_after_secs: 5
        }
    );
}

#[tokio::test(start_paused = true)]
async fn the_key_limiter_is_active_only_above_half_of_the_queue() {
    let (r, _) = full_queue_rig();
    // Below 50 %: nothing is limited, however much a key sends.
    for _ in 0..50 {
        assert!(r.ingestor.check_rate("key-a", 0.0, 2_500));
    }
    assert_eq!(r.ingestor.counters().requests_rate_limited, 0);
    for n in 0..5 {
        r.ingestor.submit_browser(one_event(n));
    }
    assert_eq!(r.ingestor.pressure().level(), PressureLevel::Limiting);
    // Above 50 %: 2,000 events/s for a quiet property; the second burst is refused.
    assert!(r.ingestor.check_rate("key-a", 0.0, 2_000));
    assert!(!r.ingestor.check_rate("key-a", 0.0, 2_000));
    // Another key has its own budget; a busy property gets three times its peak.
    assert!(r.ingestor.check_rate("key-b", 0.0, 2_000));
    assert!(r.ingestor.check_rate("key-c", 10_000.0, 30_000));
    assert!(!r.ingestor.check_rate("key-c", 10_000.0, 30_000));
    assert_eq!(r.ingestor.counters().requests_rate_limited, 2);
}

// ---- quiescence stops the manifests too (PL7 B2 of the PR review) -------------------------

#[tokio::test(start_paused = true)]
async fn after_quiesce_returns_no_archive_object_is_written_until_resume() {
    let r = rig(cfg());
    assert_eq!(
        r.ingestor.submit_server(one_event(1)).await,
        ServerAck::Durable
    );
    wait(Duration::from_secs(1)).await;
    assert!(r.ingestor.quiesce().await);
    let puts_at_quiesce = r.store.puts().len();
    // Minutes pass: the manifest loop must not write.
    wait(Duration::from_secs(5 * 60)).await;
    assert_eq!(
        r.store.puts().len(),
        puts_at_quiesce,
        "no minute manifest after the quiescence was acknowledged"
    );
    // A shutdown of a quiesced edge writes no final manifest and no closed marker.
    r.ingestor.shutdown().await;
    assert_eq!(
        r.store.puts().len(),
        puts_at_quiesce,
        "shutdown wrote markers after the quiescence"
    );
}

#[tokio::test(start_paused = true)]
async fn resume_restarts_the_minute_manifests() {
    let r = rig(cfg());
    wait(Duration::from_secs(1)).await;
    assert!(r.ingestor.quiesce().await);
    wait(Duration::from_secs(3 * 60)).await;
    let quiet = r.store.puts().len();
    r.ingestor.resume();
    wait(Duration::from_secs(3 * 60)).await;
    assert!(r.store.puts().len() > quiet, "manifests are written again");
}
