//! The demo dataset in Boards (OS6f, ADR-0120 section 7). Fictional data only.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_boards_api::{BoardPatch, BoardsError};

use super::support::{ADMIN, Fx};

async fn tags(f: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM boards.demo_record")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn live_boards(f: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM boards.board WHERE deleted_at IS NULL")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn demo_key(f: &Fx) -> String {
    sqlx::query_scalar("SELECT entity_key FROM boards.demo_record WHERE slug = 'planning'")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn trashed(f: &Fx, key: &str) -> bool {
    sqlx::query_scalar("SELECT deleted_at IS NOT NULL FROM boards.board WHERE number = $1")
        .bind(key.trim_start_matches("B-").parse::<i64>().unwrap())
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn apply_creates_one_tagged_board_with_items_in_the_first_project() {
    let f = Fx::new().await;
    let cx = f.cx_of(ADMIN).await;
    assert_eq!(wrapt_boards::apply_demo(&f.deps, &cx).await.unwrap(), 1);
    assert_eq!(tags(&f).await, 1);
    let key = demo_key(&f).await;
    let (id, version): (uuid::Uuid, i64) =
        sqlx::query_as("SELECT id, version FROM boards.board WHERE number = $1")
            .bind(key.trim_start_matches("B-").parse::<i64>().unwrap())
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    let items = wrapt_boards::BoardDocs::load_items(&*f.docs, id)
        .await
        .unwrap();
    for kind in ["frame", "sticky", "card", "connector"] {
        assert!(items.iter().any(|i| i.t == kind), "a {kind} item");
    }
    let tagged: i64 = sqlx::query_scalar("SELECT version FROM boards.demo_record")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(tagged, version, "the tag holds the version the seeder left");
    assert_eq!(wrapt_boards::demo_status(&f.deps).await.unwrap(), 1);
    // The same project an ordinary create lands in.
    let own = f.board(2, "My own board").await;
    let projects: i64 = sqlx::query_scalar("SELECT count(DISTINCT project_id) FROM boards.board")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(projects, 1, "{}", own.key);
}

#[tokio::test]
async fn a_second_apply_creates_nothing() {
    let f = Fx::new().await;
    let cx = f.cx_of(ADMIN).await;
    wrapt_boards::apply_demo(&f.deps, &cx).await.unwrap();
    assert_eq!(wrapt_boards::apply_demo(&f.deps, &cx).await.unwrap(), 0);
    assert_eq!(live_boards(&f).await, 1);
}

#[tokio::test]
async fn two_concurrent_applies_create_each_slug_once() {
    let f = Fx::new().await;
    let (a, b) = (f.cx_of(ADMIN).await, f.cx_of(ADMIN).await);
    let (x, y) = tokio::join!(
        wrapt_boards::apply_demo(&f.deps, &a),
        wrapt_boards::apply_demo(&f.deps, &b)
    );
    assert_eq!(x.unwrap() + y.unwrap(), 1);
    assert_eq!(tags(&f).await, 1);
    assert_eq!(live_boards(&f).await, 1);
}

#[tokio::test]
async fn remove_leaves_no_live_demo_board_and_no_tag() {
    let f = Fx::new().await;
    let cx = f.cx_of(ADMIN).await;
    wrapt_boards::apply_demo(&f.deps, &cx).await.unwrap();
    let out = wrapt_boards::remove_demo(&f.deps, &cx).await.unwrap();
    assert_eq!((out.removed, out.kept), (1, 0));
    assert_eq!(tags(&f).await, 0);
    assert_eq!(live_boards(&f).await, 0);
    assert_eq!(wrapt_boards::apply_demo(&f.deps, &cx).await.unwrap(), 1);
    assert_eq!(live_boards(&f).await, 1);
}

#[tokio::test]
async fn a_board_a_person_renamed_is_kept_and_its_tag_dropped() {
    let f = Fx::new().await;
    let cx = f.cx_of(ADMIN).await;
    wrapt_boards::apply_demo(&f.deps, &cx).await.unwrap();
    let key = demo_key(&f).await;
    f.service
        .update(
            &cx,
            &key,
            BoardPatch {
                title: Some("My renamed board".to_owned()),
                ..BoardPatch::default()
            },
            None,
        )
        .await
        .unwrap();
    let out = wrapt_boards::remove_demo(&f.deps, &cx).await.unwrap();
    assert_eq!((out.removed, out.kept), (0, 1));
    assert_eq!(tags(&f).await, 0);
    assert!(!trashed(&f, &key).await);
}

#[tokio::test]
async fn a_board_created_by_a_person_is_untouched() {
    let f = Fx::new().await;
    let cx = f.cx_of(ADMIN).await;
    let mine = f.board(2, "My own board").await;
    wrapt_boards::apply_demo(&f.deps, &cx).await.unwrap();
    wrapt_boards::remove_demo(&f.deps, &cx).await.unwrap();
    assert!(!trashed(&f, &mine.key).await);
    assert_eq!(live_boards(&f).await, 1);
}

/// What the collaboration flush hook writes for a person's edit: the document sequence moves,
/// the version does not (a style-only change is never projected into a version bump).
async fn flush(f: &Fx, key: &str) {
    sqlx::query("UPDATE boards.board SET doc_seq = doc_seq + 1 WHERE number = $1")
        .bind(key.trim_start_matches("B-").parse::<i64>().unwrap())
        .execute(f.test.admin())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_style_only_collaborative_edit_keeps_the_board() {
    let f = Fx::new().await;
    let cx = f.cx_of(ADMIN).await;
    wrapt_boards::apply_demo(&f.deps, &cx).await.unwrap();
    let key = demo_key(&f).await;
    let before: i64 = sqlx::query_scalar("SELECT version FROM boards.board WHERE number = $1")
        .bind(key.trim_start_matches("B-").parse::<i64>().unwrap())
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    flush(&f, &key).await;
    let after: i64 = sqlx::query_scalar("SELECT version FROM boards.board WHERE number = $1")
        .bind(key.trim_start_matches("B-").parse::<i64>().unwrap())
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(before, after, "the version did not move");
    let out = wrapt_boards::remove_demo(&f.deps, &cx).await.unwrap();
    assert_eq!((out.removed, out.kept), (0, 1));
    assert!(!trashed(&f, &key).await);
    assert_eq!(tags(&f).await, 0);
}

#[tokio::test]
async fn an_edit_between_the_check_and_the_removal_keeps_the_board() {
    let f = Fx::new().await;
    let cx = f.cx_of(ADMIN).await;
    wrapt_boards::apply_demo(&f.deps, &cx).await.unwrap();
    let key = demo_key(&f).await;
    let number = key.trim_start_matches("B-").parse::<i64>().unwrap();
    let id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM boards.board WHERE number = $1")
        .bind(number)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    // A flush in progress holds the document's barrier; the removal waits for it and then sees
    // the moved sequence.
    let mut tx = f.test.admin().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('boards.doc:' || $1, 0))")
        .bind(id.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let (deps, cx2) = (f.deps.clone(), f.cx_of(ADMIN).await);
    let removal = tokio::spawn(async move { wrapt_boards::remove_demo(&deps, &cx2).await });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    sqlx::query("UPDATE boards.board SET doc_seq = doc_seq + 1 WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let out = removal.await.unwrap().unwrap();
    assert_eq!((out.removed, out.kept), (0, 1));
    assert!(!trashed(&f, &key).await);
}

#[tokio::test]
async fn a_fenced_module_answers_unavailable() {
    let f = Fx::new().await;
    let cx = f.cx_of(ADMIN).await;
    sqlx::query("UPDATE boards.purge_fence SET purging_since = now()")
        .execute(f.test.admin())
        .await
        .unwrap();
    assert_eq!(
        wrapt_boards::apply_demo(&f.deps, &cx).await,
        Err(BoardsError::Unavailable)
    );
    assert_eq!(
        wrapt_boards::remove_demo(&f.deps, &cx).await.map(|_| ()),
        Err(BoardsError::Unavailable)
    );
    assert_eq!(
        wrapt_boards::demo_status(&f.deps).await,
        Err(BoardsError::Unavailable)
    );
    assert_eq!(tags(&f).await, 0);
}
