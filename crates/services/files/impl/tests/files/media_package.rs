//! Media packaging (CC3 plan D3, D4, G1): the bundle under the part prefix, the ready flag set
//! last, fresh attempt prefixes, idempotency by package identity, the system-only guards, and the
//! bundle purge. The toolchain is scripted (`FakeToolchain`); the store is in memory. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::Duration;

use support::media::{draft, ingest_source, keys_under, packaged};
use support::service::World;
use support::sweeper::Sweeper;
use support::{ALICE, ROOT};
use wrapt_files::media::fake::FakeToolchain;
use wrapt_files_api::{FilesError, MediaPackageDraft, PurgeOutcome};

const PROFILE_FILES: [&str; 9] = [
    "audio/index.m3u8",
    "audio/init.mp4",
    "audio/seg_00000.m4s",
    "master.m3u8",
    "peaks.json",
    "thumbs.vtt",
    "thumbs/sprite_001.jpg",
    "video/index.m3u8",
    "video/init.mp4",
];

async fn world() -> (World, std::sync::Arc<FakeToolchain>) {
    let fake = FakeToolchain::new();
    let w = World::memory_media(fake.clone(), |_| {}).await;
    (w, fake)
}

async fn row_of(w: &World, id: uuid::Uuid) -> (String, String, bool, String, String) {
    let r: (String, String, bool, String, Option<String>) = sqlx::query_as(
        "SELECT status, key, bundle, purpose, retention_class FROM files.object WHERE id = $1",
    )
    .bind(id)
    .fetch_one(w.pool())
    .await
    .unwrap();
    (r.0, r.1, r.2, r.3, r.4.unwrap_or_default())
}

#[tokio::test]
async fn package_uploads_bundle_under_part_prefix_and_marks_ready_last() {
    let (w, fake) = world().await;
    let owner = w.task().await;
    let source = ingest_source(&w, &owner, "r1-g1").await;
    let result = w
        .svc
        .package_media(&w.system_cx(), draft(&owner, &source, "r1-g1"))
        .await
        .unwrap();

    // One prefix per part: <module>/<entity type>/<owner uuid>/media/v1/<name>/<attempt>/.
    assert!(
        result
            .prefix
            .starts_with(&format!("tasks/task/{}/media/v1/r1-g1/", owner.id))
    );
    assert!(result.prefix.ends_with('/'));
    let found = keys_under(&w, &result.prefix);
    let mut relative: Vec<&str> = found.iter().map(|k| &k[result.prefix.len()..]).collect();
    relative.sort_unstable();
    let mut expected = PROFILE_FILES.to_vec();
    expected.push("video/seg_00000.m4s");
    expected.push("video/seg_00001.m4s");
    expected.push("audio/seg_00001.m4s");
    expected.sort_unstable();
    assert_eq!(relative, expected);
    assert!(
        !relative
            .iter()
            .any(|k| k.contains("source") || k.ends_with(".pcm")),
        "the scratch files are not uploaded"
    );

    // The master playlist was written last, and the row became ready only after it.
    let log = w.memory_store().put_log();
    assert_eq!(
        log.last().unwrap().1,
        format!("{}master.m3u8", result.prefix)
    );
    let (status, key, bundle, purpose, retention) = row_of(&w, result.file_id).await;
    assert_eq!(
        (
            status.as_str(),
            key.as_str(),
            bundle,
            purpose.as_str(),
            retention.as_str()
        ),
        ("ready", result.prefix.as_str(), true, "media", "video")
    );
    let sizes: usize = found
        .iter()
        .map(|k| {
            w.memory_store()
                .get_object(&w.config.media_bucket(), k)
                .unwrap()
                .len()
        })
        .sum();
    assert_eq!(result.size_bytes, sizes as u64);
    assert_eq!(result.probe.duration_ms, 12_000);
    assert!(result.probe.remuxed && result.probe.has_video && result.probe.has_audio);
    assert_eq!(
        (result.probe.width, result.probe.height),
        (Some(1280), Some(720))
    );
    assert_eq!(result.segments, 4);
    assert!(result.has_thumbnails && result.has_peaks);
    // The ledger entry that guarded the attempt was dropped when the row was published.
    assert!(w.ledger_keys().await.is_empty());
    // The source was streamed to disk for the tools: 4 ffmpeg runs and 5 ffprobe runs (the packaged video stream is probed too).
    assert_eq!(fake.ffmpeg_calls().len(), 4);
    assert_eq!(fake.calls().len(), 9);
    // The master playlist describes what was made.
    let master = w
        .memory_store()
        .get_object(
            &w.config.media_bucket(),
            &format!("{}master.m3u8", result.prefix),
        )
        .unwrap();
    let master = String::from_utf8(master).unwrap();
    assert!(master.contains("#EXT-X-VERSION:7") && master.contains("RESOLUTION=1280x720"));
}

#[tokio::test]
async fn a_row_is_not_ready_when_the_master_cannot_be_uploaded() {
    let (w, _fake) = world().await;
    let owner = w.task().await;
    let source = ingest_source(&w, &owner, "r1-g1").await;
    w.memory_store().fail_put_once("master.m3u8");
    let err = w
        .svc
        .package_media(&w.system_cx(), draft(&owner, &source, "r1-g1"))
        .await
        .unwrap_err();
    assert_eq!(err, FilesError::Unavailable);
    let id: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM files.object WHERE ingest_ref = 'media/v1/r1-g1'")
            .fetch_one(w.pool())
            .await
            .unwrap();
    let (status, key, bundle, ..) = row_of(&w, id).await;
    assert_eq!((status.as_str(), bundle), ("pending", true));
    assert!(
        keys_under(&w, &key).is_empty(),
        "the failed attempt was deleted"
    );
}

#[tokio::test]
async fn package_retry_uses_fresh_attempt_prefix_and_deletes_failed_one() {
    let (w, fake) = world().await;
    let owner = w.task().await;
    let source = ingest_source(&w, &owner, "r1-g1").await;
    let d = draft(&owner, &source, "r1-g1");

    // The first attempt fails after the outputs exist, while uploading.
    w.memory_store().fail_put_once("peaks.json");
    assert!(
        w.svc
            .package_media(&w.system_cx(), d.clone())
            .await
            .is_err()
    );
    let failed_prefix: String =
        sqlx::query_scalar("SELECT key FROM files.object WHERE ingest_ref = 'media/v1/r1-g1'")
            .fetch_one(w.pool())
            .await
            .unwrap();
    assert!(
        keys_under(&w, &failed_prefix).is_empty(),
        "nothing of the failed attempt is left"
    );
    assert!(
        w.ledger_keys().await.is_empty(),
        "and its ledger entry is settled"
    );

    // A tool failure is a failure too, with no upload at all.
    fake.fail_once_on("thumbs/sprite_%03d.jpg");
    assert!(
        w.svc
            .package_media(&w.system_cx(), d.clone())
            .await
            .is_err()
    );

    // The retry writes a different prefix and the row ends ready on it.
    let ok = w.svc.package_media(&w.system_cx(), d).await.unwrap();
    assert_ne!(ok.prefix, failed_prefix);
    assert_eq!(keys_under(&w, &failed_prefix).len(), 0);
    assert!(!keys_under(&w, &ok.prefix).is_empty());
    let (status, key, ..) = row_of(&w, ok.file_id).await;
    assert_eq!(
        (status.as_str(), key.as_str()),
        ("ready", ok.prefix.as_str())
    );
    let objects: i64 =
        sqlx::query_scalar("SELECT count(*) FROM files.object WHERE ingest_ref = 'media/v1/r1-g1'")
            .fetch_one(w.pool())
            .await
            .unwrap();
    assert_eq!(objects, 1, "one row per identity across attempts");
}

#[tokio::test]
async fn a_failed_attempt_whose_delete_fails_is_drained_by_the_sweep() {
    let (w, _fake) = world().await;
    let owner = w.task().await;
    let source = ingest_source(&w, &owner, "r1-g1").await;
    let d = draft(&owner, &source, "r1-g1");
    w.memory_store().fail_put_once("master.m3u8");
    w.memory_store().fail_deletes(true);
    assert!(
        w.svc
            .package_media(&w.system_cx(), d.clone())
            .await
            .is_err()
    );
    let prefix: String =
        sqlx::query_scalar("SELECT key FROM files.object WHERE ingest_ref = 'media/v1/r1-g1'")
            .fetch_one(w.pool())
            .await
            .unwrap();
    assert!(!keys_under(&w, &prefix).is_empty(), "the delete failed");
    assert_eq!(
        w.ledger_keys().await,
        vec![prefix.clone()],
        "the prefix is owed to the ledger"
    );

    w.memory_store().fail_deletes(false);
    let sweeper = Sweeper::new(&w).await;
    sweeper.run(&w).await;
    assert!(keys_under(&w, &prefix).is_empty());
    assert!(w.ledger_keys().await.is_empty());
}

#[tokio::test]
async fn a_cancelled_package_leaves_its_prefix_in_the_ledger_for_the_sweep() {
    let (w, fake) = world().await;
    let owner = w.task().await;
    let source = ingest_source(&w, &owner, "r1-g1").await;
    fake.set_delay(Duration::from_secs(3600));
    let cx = w.system_cx();
    let call = w.svc.package_media(&cx, draft(&owner, &source, "r1-g1"));
    // Dropped while the first tool runs.
    assert!(
        tokio::time::timeout(Duration::from_millis(300), call)
            .await
            .is_err()
    );
    let prefix: String =
        sqlx::query_scalar("SELECT key FROM files.object WHERE ingest_ref = 'media/v1/r1-g1'")
            .fetch_one(w.pool())
            .await
            .unwrap();
    assert_eq!(w.ledger_keys().await, vec![prefix.clone()]);
    let due = &w.ledger().await[0];
    assert!(
        due.not_before > w.now(),
        "owed after the ingest ttl, not at once"
    );
}

#[tokio::test]
async fn package_refuses_non_system_principal() {
    let (w, _fake) = world().await;
    let owner = w.task().await;
    let source = ingest_source(&w, &owner, "r1-g1").await;
    for n in [ALICE, ROOT] {
        let err = w
            .svc
            .package_media(&w.cx(n), draft(&owner, &source, "r1-g1"))
            .await
            .unwrap_err();
        assert_eq!(err, FilesError::Forbidden, "user {n}");
        let err = w
            .svc
            .packaged(&w.cx(n), &owner.reference, "media/v1/r1-g1")
            .await
            .unwrap_err();
        assert_eq!(err, FilesError::Forbidden);
    }
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM files.object WHERE bundle")
        .fetch_one(w.pool())
        .await
        .unwrap();
    assert_eq!(rows, 0);
}

#[tokio::test]
async fn package_without_toolchain_is_toolchain_unavailable() {
    // The default configuration has no toolchain.
    let w = World::memory().await;
    assert_eq!(w.svc.media_toolchain().mode, "none");
    assert!(!w.svc.media_toolchain().available);
    let owner = w.task().await;
    let source = ingest_source(&w, &owner, "r1-g1").await;
    let err = w
        .svc
        .package_media(&w.system_cx(), draft(&owner, &source, "r1-g1"))
        .await
        .unwrap_err();
    assert!(err.is_toolchain_unavailable(), "{err:?}");
    // Nothing was created: the recording stays `stored`, the caller retries later.
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM files.object WHERE bundle")
        .fetch_one(w.pool())
        .await
        .unwrap();
    assert_eq!(rows, 0);

    // A toolchain that reports itself unavailable is the same.
    let fake = FakeToolchain::unavailable();
    let w = World::memory_media(fake, |_| {}).await;
    assert!(!w.svc.media_toolchain().available);
    let owner = w.task().await;
    let source = ingest_source(&w, &owner, "r1-g1").await;
    let err = w
        .svc
        .package_media(&w.system_cx(), draft(&owner, &source, "r1-g1"))
        .await
        .unwrap_err();
    assert!(err.is_toolchain_unavailable());
}

#[tokio::test]
async fn an_unreadable_probe_is_unsupported_media() {
    let w = {
        let fake = FakeToolchain::new();
        fake.set_streams_json("{}");
        World::memory_media(fake, |_| {}).await
    };
    let owner = w.task().await;
    let source = ingest_source(&w, &owner, "r1-g1").await;
    // The probe output is not a media description: the source is not usable media.
    let err = w
        .svc
        .package_media(&w.system_cx(), draft(&owner, &source, "r1-g1"))
        .await
        .unwrap_err();
    assert_eq!(err, FilesError::UnsupportedMedia);
    assert!(
        w.memory_store()
            .keys(&w.config.media_bucket())
            .iter()
            .all(|k| k.contains("/raw/"))
    );
}

#[tokio::test]
async fn package_validates_the_draft_and_the_source() {
    let (w, _fake) = world().await;
    let owner = w.task().await;
    let other = w.task().await;
    let source = ingest_source(&w, &owner, "r1-g1").await;
    let mut bad_ref = draft(&owner, &source, "r1-g1");
    bad_ref.package_ref = "raw/r1".to_owned();
    let mut bad_version = draft(&owner, &source, "r1-g1");
    bad_version.profile_version = 2;
    let mut traversal = draft(&owner, &source, "r1-g1");
    traversal.package_ref = "media/v1/../x".to_owned();
    for d in [bad_ref, bad_version, traversal] {
        assert!(matches!(
            w.svc.package_media(&w.system_cx(), d).await.unwrap_err(),
            FilesError::Invalid(_)
        ));
    }
    // A source of another owner, or one that is not there, is not found.
    let mut foreign = draft(&other, &source, "r1-g1");
    foreign.owner = other.reference.clone();
    assert_eq!(
        w.svc
            .package_media(&w.system_cx(), foreign)
            .await
            .unwrap_err(),
        FilesError::NotFound
    );
    let mut missing: MediaPackageDraft = draft(&owner, &source, "r1-g1");
    missing.source_file_id = uuid::Uuid::now_v7();
    assert_eq!(
        w.svc
            .package_media(&w.system_cx(), missing)
            .await
            .unwrap_err(),
        FilesError::NotFound
    );
}

#[tokio::test]
async fn bundle_purge_deletes_prefix() {
    let (w, _fake) = world().await;
    let owner = w.task().await;
    let bundle = packaged(&w, &owner).await;
    assert!(!keys_under(&w, &bundle.prefix).is_empty());
    let raw_keys: Vec<String> = w
        .memory_store()
        .keys(&w.config.media_bucket())
        .into_iter()
        .filter(|k| !k.starts_with(&bundle.prefix))
        .collect();
    assert_eq!(raw_keys.len(), 1, "the raw source");

    assert_eq!(
        w.svc.purge(&w.system_cx(), bundle.file_id).await.unwrap(),
        PurgeOutcome::Purged
    );
    assert_eq!(w.get_status(bundle.file_id).await, "deleted");
    // The prefix is owed to the ledger; the sweep deletes every key (and every version).
    assert_eq!(w.ledger_keys().await, vec![bundle.prefix.clone()]);
    let sweeper = Sweeper::new(&w).await;
    sweeper.run(&w).await;
    assert!(keys_under(&w, &bundle.prefix).is_empty());
    assert!(w.ledger_keys().await.is_empty());
    // The raw source is untouched.
    assert_eq!(
        w.memory_store()
            .keys(&w.config.media_bucket())
            .into_iter()
            .collect::<Vec<_>>(),
        raw_keys
    );
    // The purge is recorded: purged_at is set once the store confirmed.
    let purged: bool =
        sqlx::query_scalar("SELECT purged_at IS NOT NULL FROM files.object WHERE id = $1")
            .bind(bundle.file_id)
            .fetch_one(w.pool())
            .await
            .unwrap();
    assert!(purged);
    // Purging again is a no-op.
    assert_eq!(
        w.svc.purge(&w.system_cx(), bundle.file_id).await.unwrap(),
        PurgeOutcome::Purged
    );
}

#[tokio::test]
async fn bundle_purge_honours_a_legal_hold() {
    let (w, _fake) = world().await;
    let owner = w.task().await;
    let bundle = packaged(&w, &owner).await;
    sqlx::query("UPDATE files.object SET legal_hold = true WHERE id = $1")
        .bind(bundle.file_id)
        .execute(w.pool())
        .await
        .unwrap();
    assert_eq!(
        w.svc.purge(&w.system_cx(), bundle.file_id).await.unwrap(),
        PurgeOutcome::Held
    );
    assert!(!keys_under(&w, &bundle.prefix).is_empty());
}

#[tokio::test]
async fn package_media_idempotent_by_package_ref_and_packaged_finds_ready_bundle() {
    let (w, fake) = world().await;
    let owner = w.task().await;
    let cx = w.system_cx();
    assert_eq!(
        w.svc
            .packaged(&cx, &owner.reference, "media/v1/r1-g1")
            .await
            .unwrap(),
        None
    );
    let source = ingest_source(&w, &owner, "r1-g1").await;
    let first = w
        .svc
        .package_media(&cx, draft(&owner, &source, "r1-g1"))
        .await
        .unwrap();
    let calls = fake.calls().len();

    // Asking again returns the ready bundle without any work (a retry after a crash between
    // Files publishing and Meetings attaching).
    let again = w
        .svc
        .package_media(&cx, draft(&owner, &source, "r1-g1"))
        .await
        .unwrap();
    assert_eq!(again, first);
    assert_eq!(fake.calls().len(), calls, "no tool ran");
    assert_eq!(
        w.memory_store().put_log().len(),
        keys_under(&w, &first.prefix).len(),
        "no second upload"
    );

    assert_eq!(
        w.svc
            .packaged(&cx, &owner.reference, "media/v1/r1-g1")
            .await
            .unwrap(),
        Some(first.clone())
    );
    assert_eq!(
        w.svc
            .packaged(&cx, &owner.reference, "media/v1/other")
            .await
            .unwrap(),
        None
    );
    assert!(matches!(
        w.svc
            .packaged(&cx, &owner.reference, "raw/x")
            .await
            .unwrap_err(),
        FilesError::Invalid(_)
    ));

    // A different identity is a different bundle; a purged one frees its identity.
    let other = w
        .svc
        .package_media(&cx, draft(&owner, &source, "r1-g2"))
        .await
        .unwrap();
    assert_ne!(other.file_id, first.file_id);
    w.svc.purge(&cx, first.file_id).await.unwrap();
    assert_eq!(
        w.svc
            .packaged(&cx, &owner.reference, "media/v1/r1-g1")
            .await
            .unwrap(),
        None
    );
    let redone = w
        .svc
        .package_media(&cx, draft(&owner, &source, "r1-g1"))
        .await
        .unwrap();
    assert_ne!(redone.file_id, first.file_id);
}

#[tokio::test]
async fn package_media_races_settle_on_one_bundle() {
    let (w, _fake) = world().await;
    let owner = w.task().await;
    let source = ingest_source(&w, &owner, "r1-g1").await;
    let d = draft(&owner, &source, "r1-g1");
    let cx = w.system_cx();
    let (a, b) = tokio::join!(
        w.svc.package_media(&cx, d.clone()),
        w.svc.package_media(&cx, d.clone())
    );
    let ok: Vec<_> = [a, b].into_iter().filter_map(Result::ok).collect();
    assert!(!ok.is_empty());
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM files.object WHERE ingest_ref = 'media/v1/r1-g1' AND status <> 'deleted'",
    )
    .fetch_one(w.pool())
    .await
    .unwrap();
    assert_eq!(count, 1);
    // Whoever lost, the ready bundle is the only one that has keys.
    let ready = w
        .svc
        .packaged(&cx, &owner.reference, "media/v1/r1-g1")
        .await
        .unwrap()
        .unwrap();
    let all: Vec<String> = w
        .memory_store()
        .keys(&w.config.media_bucket())
        .into_iter()
        .filter(|k| k.contains("/media/v1/"))
        .collect();
    let stray = all.iter().filter(|k| !k.starts_with(&ready.prefix)).count();
    // A losing attempt's prefix is owed to the ledger (due now), never to a bundle.
    if stray > 0 {
        let sweeper = Sweeper::new(&w).await;
        sweeper.run(&w).await;
        assert!(
            keys_under(&w, "tasks/task/")
                .iter()
                .all(|k| k.contains("/raw/") || k.starts_with(&ready.prefix))
        );
    }
}

#[tokio::test]
async fn media_grant_is_system_only() {
    let (w, _fake) = world().await;
    let owner = w.task().await;
    let bundle = packaged(&w, &owner).await;
    let ttl = Duration::from_secs(4 * 3600);
    for n in [ALICE, ROOT] {
        assert_eq!(
            w.svc
                .media_grant(&w.cx(n), &owner.reference, &bundle.prefix, ttl)
                .await
                .unwrap_err(),
            FilesError::Forbidden
        );
    }
    let grant = w
        .svc
        .media_grant(&w.system_cx(), &owner.reference, &bundle.prefix, ttl)
        .await
        .unwrap();
    assert!(grant.base_url.starts_with("/api/v1/media/g/") && grant.base_url.ends_with('/'));
    assert!(grant.cookies.is_empty());
    assert_eq!(
        grant.expires_at.as_jiff().as_second() - w.now().as_jiff().as_second(),
        4 * 3600
    );
    // Only a ready bundle prefix is granted, for at most 7 days.
    let raw_prefix = format!("tasks/task/{}/raw/", owner.id);
    assert_eq!(
        w.svc
            .media_grant(&w.system_cx(), &owner.reference, &raw_prefix, ttl)
            .await
            .unwrap_err(),
        FilesError::NotFound
    );
    for (prefix, ttl) in [
        ("../x/", ttl),
        ("no-slash", ttl),
        (bundle.prefix.as_str(), Duration::ZERO),
        (bundle.prefix.as_str(), Duration::from_secs(8 * 24 * 3600)),
    ] {
        assert!(matches!(
            w.svc
                .media_grant(&w.system_cx(), &owner.reference, prefix, ttl)
                .await
                .unwrap_err(),
            FilesError::Invalid(_)
        ));
    }
}

#[tokio::test]
async fn media_grant_needs_a_grant_key() {
    let fake = FakeToolchain::new();
    let w = World::memory_media(fake, |c| c.media.grant_key = None).await;
    let owner = w.task().await;
    let bundle = packaged(&w, &owner).await;
    assert_eq!(
        w.svc
            .media_grant(
                &w.system_cx(),
                &owner.reference,
                &bundle.prefix,
                Duration::from_secs(60)
            )
            .await
            .unwrap_err(),
        FilesError::Unavailable
    );
}

#[tokio::test]
async fn revoke_media_grants_is_system_only() {
    let (w, _fake) = world().await;
    let owner = w.task().await;
    let bundle = packaged(&w, &owner).await;
    let prefixes = vec![bundle.prefix.clone()];
    for n in [ALICE, ROOT] {
        assert_eq!(
            w.svc
                .revoke_media_grants(&w.cx(n), &prefixes)
                .await
                .unwrap_err(),
            FilesError::Forbidden
        );
    }
    async fn rows(w: &World) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM files.media_revocation")
            .fetch_one(w.pool())
            .await
            .unwrap()
    }
    assert_eq!(rows(&w).await, 0, "a refused call wrote nothing");
    w.svc
        .revoke_media_grants(&w.system_cx(), &prefixes)
        .await
        .unwrap();
    w.svc
        .revoke_media_grants(&w.system_cx(), &prefixes)
        .await
        .unwrap();
    assert_eq!(rows(&w).await, 1, "revoking twice keeps one row");
    w.svc
        .revoke_media_grants(&w.system_cx(), &[])
        .await
        .unwrap();
    assert!(matches!(
        w.svc
            .revoke_media_grants(&w.system_cx(), &["../x/".to_owned()])
            .await
            .unwrap_err(),
        FilesError::Invalid(_)
    ));
}

fn streams_json(codec: &str, profile: &str, level: u32) -> String {
    format!(
        r#"{{"streams":[
        {{"codec_type":"video","codec_name":"{codec}","profile":"{profile}","level":{level},
          "width":1280,"height":720,"pix_fmt":"yuv420p","r_frame_rate":"25/1",
          "avg_frame_rate":"25/1"}},
        {{"codec_type":"audio","codec_name":"aac"}}],
        "format":{{"duration":"12.000000"}}}}"#
    )
}

async fn master_of(streams: &str) -> (String, bool) {
    let fake = FakeToolchain::new();
    fake.set_streams_json(streams);
    let w = World::memory_media(fake, |_| {}).await;
    let owner = w.task().await;
    let source = ingest_source(&w, &owner, "r1-g1").await;
    let bundle = w
        .svc
        .package_media(&w.system_cx(), draft(&owner, &source, "r1-g1"))
        .await
        .unwrap();
    let master = w
        .memory_store()
        .get_object(
            &w.config.media_bucket(),
            &format!("{}master.m3u8", bundle.prefix),
        )
        .unwrap();
    (String::from_utf8(master).unwrap(), bundle.probe.remuxed)
}

#[tokio::test]
async fn transcoded_master_playlist_advertises_the_output_codec() {
    // A Main-profile non-H.264 source is transcoded to High-profile H.264: the master playlist
    // names the encoded output, never the source's profile and level.
    let (master, remuxed) = master_of(&streams_json("mpeg4", "Main", 31)).await;
    assert!(!remuxed);
    assert!(master.contains("CODECS=\"avc1.640028"), "{master}");
    assert!(!master.contains("avc1.4d001f"), "{master}");

    // A remux keeps the source's values: they are the output's.
    let (master, remuxed) = master_of(&streams_json("h264", "Main", 31)).await;
    assert!(remuxed);
    assert!(master.contains("CODECS=\"avc1.4d001f"), "{master}");
}
