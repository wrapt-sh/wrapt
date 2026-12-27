//! Transactional archive invariants, using the module's production role.

use uuid::Uuid;
use wrapt_threads::sandbox;
use wrapt_threads_api::ThreadAgent;
use wrapt_threads_api::internal::{SessionArchivePart, SessionArchiveQuery};

use super::support::*;

fn upload(session: &str, sha: char) -> SessionArchivePart {
    SessionArchivePart {
        generation: 1,
        archive_id: Uuid::now_v7(),
        agent: ThreadAgent::Claude,
        session_id: session.into(),
        path: "projects/-data-workspace/fictional-session.jsonl".into(),
        sha256: sha.to_string().repeat(64),
        part: 0,
        parts: 1,
        content_b64: "H4sIAAAAAAAA/wMAAAAAAAAAAAA=".into(),
    }
}

fn parts(body: &SessionArchivePart) -> Vec<SessionArchivePart> {
    body.content_b64
        .as_bytes()
        .chunks(12)
        .enumerate()
        .map(|(part, content)| {
            let mut body = body.clone();
            body.part = u32::try_from(part).unwrap();
            body.parts = 3;
            body.content_b64 = std::str::from_utf8(content).unwrap().into();
            body
        })
        .collect()
}

async fn staged(fx: &Fx, archive: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM threads.session_archive_part WHERE archive_id = $1")
        .bind(archive)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn archive_three_parts_restore_the_joined_content_and_path_in_any_order() {
    let fx = Fx::new().await;
    fx.start("Multipart archive fixture").await;
    for (sha, order) in [('a', [0, 1, 2]), ('b', [2, 0, 1])] {
        let body = upload("fictional-session", sha);
        let parts = parts(&body);
        for (index, part) in order.into_iter().enumerate() {
            let ack = sandbox::store_session_archive(&fx.deps, "th-1", &parts[part])
                .await
                .unwrap();
            assert_eq!(ack.complete, index == 2);
            assert_eq!(ack.stored, index == 2);
            assert_eq!(ack.sha256, body.sha256);
        }
        let restored = sandbox::session_archive(
            &fx.deps,
            "th-1",
            &SessionArchiveQuery {
                session_id: body.session_id.clone(),
            },
        )
        .await
        .unwrap();
        assert_eq!(restored.content_b64, body.content_b64);
        assert_eq!(restored.path, body.path);
        assert_eq!(staged(&fx, body.archive_id).await, 0);
    }
}

#[tokio::test]
async fn archive_identical_part_is_a_noop_and_the_new_archive_replaces_unfinished_parts() {
    let fx = Fx::new().await;
    fx.start("Archive staging fixture").await;
    let body = upload("fictional-session", 'a');
    let parts = parts(&body);
    for _ in 0..2 {
        let ack = sandbox::store_session_archive(&fx.deps, "th-1", &parts[0])
            .await
            .unwrap();
        assert!(!ack.complete && !ack.stored);
    }
    assert_eq!(staged(&fx, body.archive_id).await, 1);
    let mut newer = parts[1].clone();
    newer.archive_id = Uuid::now_v7();
    assert!(
        !sandbox::store_session_archive(&fx.deps, "th-1", &newer)
            .await
            .unwrap()
            .complete
    );
    assert_eq!(staged(&fx, body.archive_id).await, 0);
    assert_eq!(staged(&fx, newer.archive_id).await, 1);
}

#[tokio::test]
async fn archive_metadata_conflicts_include_thread_and_leave_the_original_parts_untouched() {
    let fx = Fx::new().await;
    fx.start("First metadata fixture").await;
    fx.start("Second metadata fixture").await;
    let parts = parts(&upload("fictional-session", 'a'));
    sandbox::store_session_archive(&fx.deps, "th-1", &parts[0])
        .await
        .unwrap();
    let mut mismatches = Vec::new();
    let mut body = parts[1].clone();
    body.agent = ThreadAgent::Codex;
    mismatches.push(body);
    let mut body = parts[1].clone();
    body.session_id = "other-session".into();
    mismatches.push(body);
    let mut body = parts[1].clone();
    body.path = "projects/other.jsonl".into();
    mismatches.push(body);
    let mut body = parts[1].clone();
    body.sha256 = "b".repeat(64);
    mismatches.push(body);
    let mut body = parts[1].clone();
    body.parts = 4;
    mismatches.push(body);
    for body in mismatches {
        assert_eq!(
            sandbox::store_session_archive(&fx.deps, "th-1", &body)
                .await
                .unwrap_err()
                .code
                .status(),
            422
        );
    }
    assert_eq!(
        sandbox::store_session_archive(&fx.deps, "th-2", &parts[1])
            .await
            .unwrap_err()
            .code
            .status(),
        422
    );
    assert_eq!(staged(&fx, parts[0].archive_id).await, 1);
}

#[tokio::test]
async fn archive_invalid_completion_commits_staging_cleanup_and_duplicate_hash_stores_nothing() {
    let fx = Fx::new().await;
    fx.start("Archive completion fixture").await;
    let body = upload("fictional-session", 'a');
    let mut invalid = parts(&body);
    invalid[0].content_b64 = "bm90LWd6aXAA".into();
    for part in &invalid[..2] {
        assert!(
            !sandbox::store_session_archive(&fx.deps, "th-1", part)
                .await
                .unwrap()
                .complete
        );
    }
    assert_eq!(
        sandbox::store_session_archive(&fx.deps, "th-1", &invalid[2])
            .await
            .unwrap_err()
            .code
            .status(),
        422
    );
    assert_eq!(staged(&fx, body.archive_id).await, 0);
    assert!(
        sandbox::store_session_archive(&fx.deps, "th-1", &body)
            .await
            .unwrap()
            .stored
    );
    let duplicate = upload("fictional-session", 'a');
    let parts = parts(&duplicate);
    for part in &parts[..2] {
        let ack = sandbox::store_session_archive(&fx.deps, "th-1", part)
            .await
            .unwrap();
        assert!(!ack.complete && !ack.stored);
    }
    let ack = sandbox::store_session_archive(&fx.deps, "th-1", &parts[2])
        .await
        .unwrap();
    assert!(ack.complete && !ack.stored);
    assert_eq!(staged(&fx, duplicate.archive_id).await, 0);
}

#[tokio::test]
async fn archive_staging_expires_after_24_hours_only_within_the_same_thread() {
    let fx = Fx::new().await;
    fx.start("Expired archive fixture").await;
    fx.start("Other thread archive fixture").await;
    let first = parts(&upload("expired-session", 'a'))[0].clone();
    let other = parts(&upload("other-session", 'b'))[0].clone();
    sandbox::store_session_archive(&fx.deps, "th-1", &first)
        .await
        .unwrap();
    sandbox::store_session_archive(&fx.deps, "th-2", &other)
        .await
        .unwrap();
    sqlx::query("UPDATE threads.session_archive_part SET created_at = $1::timestamptz - interval '25 hours'")
        .bind(fx.now()).execute(fx.test.admin()).await.unwrap();
    let fresh = parts(&upload("fresh-session", 'c'))[0].clone();
    sandbox::store_session_archive(&fx.deps, "th-1", &fresh)
        .await
        .unwrap();
    assert_eq!(staged(&fx, first.archive_id).await, 0);
    assert_eq!(staged(&fx, fresh.archive_id).await, 1);
    assert_eq!(staged(&fx, other.archive_id).await, 1);
}

#[tokio::test]
async fn archive_part_validation_rejects_bounds_and_padding_before_staging() {
    let fx = Fx::new().await;
    fx.start("Archive validation fixture").await;
    let body = upload("fictional-session", 'a');
    let mut invalid = Vec::new();
    for parts in [0, 65] {
        let mut part = body.clone();
        part.parts = parts;
        invalid.push(part);
    }
    let mut part = body.clone();
    part.part = part.parts;
    invalid.push(part);
    let mut part = body.clone();
    part.parts = 2;
    invalid.push(part);
    for content in [
        String::new(),
        "AAAA=AAA".into(),
        "____".into(),
        format!("H4sI{}", "A".repeat(786_432)),
    ] {
        let mut part = body.clone();
        part.content_b64 = content;
        invalid.push(part);
    }
    for part in invalid {
        assert_eq!(
            sandbox::store_session_archive(&fx.deps, "th-1", &part)
                .await
                .unwrap_err()
                .code
                .status(),
            422
        );
        assert_eq!(staged(&fx, part.archive_id).await, 0);
    }
}

#[tokio::test]
async fn archive_concurrent_parts_complete_exactly_once() {
    let fx = Fx::new().await;
    fx.start("Concurrent multipart fixture").await;
    let body = upload("fictional-session", 'a');
    let parts = parts(&body);
    let (first, second, third) = tokio::join!(
        sandbox::store_session_archive(&fx.deps, "th-1", &parts[0]),
        sandbox::store_session_archive(&fx.deps, "th-1", &parts[1]),
        sandbox::store_session_archive(&fx.deps, "th-1", &parts[2]),
    );
    let acks = [first.unwrap(), second.unwrap(), third.unwrap()];
    assert_eq!(acks.iter().filter(|ack| ack.complete).count(), 1);
    assert_eq!(acks.iter().filter(|ack| ack.stored).count(), 1);
    assert_eq!(staged(&fx, body.archive_id).await, 0);
}

#[tokio::test]
async fn archive_concurrent_retries_store_once_and_hashes_are_scoped_to_the_thread() {
    let fx = Fx::new().await;
    let first = fx.start("First archive fixture").await;
    let body = upload("fictional-session", 'a');
    let (left, right) = tokio::join!(
        sandbox::store_session_archive(&fx.deps, "th-1", &body),
        sandbox::store_session_archive(&fx.deps, "th-1", &body),
    );
    assert_ne!(left.unwrap().stored, right.unwrap().stored);
    fx.start("Second archive fixture").await;
    let mut body = body.clone();
    body.archive_id = Uuid::now_v7();
    assert!(
        sandbox::store_session_archive(&fx.deps, "th-2", &body)
            .await
            .unwrap()
            .stored
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.session_archive")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 2);
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM threads.session_archive WHERE thread_id = $1")
            .bind(first.summary.id.as_uuid())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn archive_concurrent_updates_leave_one_complete_latest_row_per_session() {
    let fx = Fx::new().await;
    fx.start("Concurrent archive fixture").await;
    let first = upload("fictional-session", 'a');
    let second = upload("fictional-session", 'b');
    let (left, right) = tokio::join!(
        sandbox::store_session_archive(&fx.deps, "th-1", &first),
        sandbox::store_session_archive(&fx.deps, "th-1", &second),
    );
    assert!(left.unwrap().stored && right.unwrap().stored);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.session_archive")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 1);
    let restored = sandbox::session_archive(
        &fx.deps,
        "th-1",
        &SessionArchiveQuery {
            session_id: first.session_id.clone(),
        },
    )
    .await
    .unwrap();
    assert!([&first.sha256, &second.sha256].contains(&&restored.sha256));
    assert_eq!(restored.path, first.path);
    assert_eq!(restored.content_b64, first.content_b64);
}

#[tokio::test]
async fn archive_purge_is_scoped_to_the_thread_and_commits_with_its_transcript() {
    let fx = Fx::new().await;
    let first = fx.start("Archive purge fixture").await;
    fx.start("Archive retained fixture").await;
    let body = upload("fictional-session", 'a');
    let mut staged_archives = Vec::new();
    for sandbox_id in ["th-1", "th-2"] {
        let mut body = body.clone();
        body.archive_id = Uuid::now_v7();
        sandbox::store_session_archive(&fx.deps, sandbox_id, &body)
            .await
            .unwrap();
        let part = parts(&upload("unfinished-session", 'b'))[0].clone();
        sandbox::store_session_archive(&fx.deps, sandbox_id, &part)
            .await
            .unwrap();
        staged_archives.push(part.archive_id);
    }
    sqlx::query(
        "INSERT INTO threads.event (thread_id, seq, at, origin, kind, payload, event_id)
                 VALUES ($1, 1000, $2, 'system', 'system', '{}', $3)",
    )
    .bind(first.summary.id.as_uuid())
    .bind(fx.now())
    .bind(uuid::Uuid::now_v7())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let mut tx = fx.tx().await;
    assert_eq!(
        sandbox::purge_session_archives(&mut tx, first.summary.id)
            .await
            .unwrap(),
        1
    );
    tx.rollback().await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.session_archive")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        count, 2,
        "a failed transcript purge rolls the archive deletion back too"
    );
    assert_eq!(staged(&fx, staged_archives[0]).await, 1);
    assert_eq!(staged(&fx, staged_archives[1]).await, 1);
    let mut tx = fx.tx().await;
    assert_eq!(
        sqlx::query("DELETE FROM threads.event WHERE thread_id = $1")
            .bind(first.summary.id.as_uuid())
            .execute(&mut *tx)
            .await
            .unwrap()
            .rows_affected(),
        1
    );
    assert_eq!(
        sandbox::purge_session_archives(&mut tx, first.summary.id)
            .await
            .unwrap(),
        1
    );
    tx.commit().await.unwrap();
    assert_eq!(staged(&fx, staged_archives[0]).await, 0);
    assert_eq!(staged(&fx, staged_archives[1]).await, 1);
    let query = SessionArchiveQuery {
        session_id: body.session_id.clone(),
    };
    assert_eq!(
        sandbox::session_archive(&fx.deps, "th-1", &query)
            .await
            .unwrap_err()
            .code
            .status(),
        404
    );
    assert_eq!(
        sandbox::session_archive(&fx.deps, "th-2", &query)
            .await
            .unwrap()
            .sha256,
        body.sha256
    );
}
