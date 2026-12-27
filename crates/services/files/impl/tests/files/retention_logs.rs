//! Retention of finished ingest attempts (retention plan D1, key `files_ingest_attempt_days`).
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use bytes::Bytes;
use futures_util::StreamExt;
use support::Entity;
use support::service::World;
use uuid::Uuid;
use wrapt_config::RetentionConfig;
use wrapt_files::retention::purge_logs;
use wrapt_files_api::{IngestBody, IngestDraft, Purpose};

const DAY: i64 = 86_400;

fn media() -> Vec<u8> {
    let mut v = vec![
        0x00, 0x00, 0x00, 0x18, 0x66, 0x74, 0x79, 0x70, 0x69, 0x73, 0x6f, 0x6d, 0x00, 0x00, 0x02,
        0x00, 0x69, 0x73, 0x6f, 0x6d, 0x69, 0x73, 0x6f, 0x32,
    ];
    v.resize(3000, 7);
    v
}

fn body() -> IngestBody {
    futures_util::stream::iter(vec![Ok::<_, std::io::Error>(Bytes::from(media()))]).boxed()
}

fn draft(owner: &Entity, version: &str) -> IngestDraft {
    IngestDraft {
        owner: owner.reference.clone(),
        purpose: Purpose::Media,
        artefact: "raw".to_owned(),
        version: version.to_owned(),
        filename: "source.mp4".to_owned(),
        declared_size: None,
        max_bytes: 10 * 1024 * 1024,
        retention_class: None,
    }
}

/// Ingests one file (which leaves a `published` attempt), then sets the attempt's state and its
/// `updated_at` (`days` ago). Returns the attempt id.
async fn attempt(w: &World, owner: &Entity, version: &str, state: &str, days: i64) -> Uuid {
    let cx = w.system_cx();
    let file = w
        .svc
        .ingest(&cx, draft(owner, version), body())
        .await
        .unwrap();
    let at = wrapt_core::Timestamp::from_jiff(
        w.now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(-days * DAY))
            .unwrap(),
    );
    sqlx::query_scalar(
        "UPDATE files.ingest_attempt SET state = $2, updated_at = $3 WHERE object_id = $1 \
         RETURNING id",
    )
    .bind(file.id)
    .bind(state)
    .bind(at)
    .fetch_one(w.pool())
    .await
    .unwrap()
}

async fn ids(w: &World) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT id FROM files.ingest_attempt ORDER BY id")
        .fetch_all(w.pool())
        .await
        .unwrap()
}

fn sorted(mut v: Vec<Uuid>) -> Vec<Uuid> {
    v.sort();
    v
}

async fn run(w: &World, cfg: &RetentionConfig) -> wrapt_files::retention::Report {
    purge_logs(w.env.db(), &w.system_cx(), cfg).await.unwrap()
}

#[tokio::test]
async fn published_and_aborted_attempts_go_after_30_days_and_open_ones_stay() {
    let w = World::memory().await;
    let owner = w.task().await;
    let old_published = attempt(&w, &owner, "g1", "published", 31).await;
    let old_aborted = attempt(&w, &owner, "g2", "aborted", 40).await;
    let young = attempt(&w, &owner, "g3", "published", 29).await;
    let open = attempt(&w, &owner, "g4", "open", 400).await;
    let report = run(&w, &RetentionConfig::approved()).await;
    assert_eq!(report.ingest_attempts.deleted, 2, "{report:?}");
    assert_eq!(ids(&w).await, sorted(vec![young, open]));
    let _ = (old_published, old_aborted);
}

#[tokio::test]
async fn a_horizon_of_zero_keeps_every_attempt() {
    let w = World::memory().await;
    let owner = w.task().await;
    attempt(&w, &owner, "g1", "published", 400).await;
    attempt(&w, &owner, "g2", "aborted", 400).await;
    let cfg = RetentionConfig {
        files_ingest_attempt_days: 0,
        ..RetentionConfig::approved()
    };
    let report = run(&w, &cfg).await;
    assert!(report.ingest_attempts.kept);
    assert_eq!(ids(&w).await.len(), 2);
}

#[tokio::test]
async fn the_object_stays_when_its_attempt_goes() {
    let w = World::memory().await;
    let owner = w.task().await;
    attempt(&w, &owner, "g1", "published", 100).await;
    run(&w, &RetentionConfig::approved()).await;
    let objects: i64 = sqlx::query_scalar("SELECT count(*) FROM files.object")
        .fetch_one(w.pool())
        .await
        .unwrap();
    assert_eq!(objects, 1);
}
