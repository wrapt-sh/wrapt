//! Versions (plan BD1b task 5): manual named versions, the daily automatic job, the cap of 100,
//! 90-day retention of automatic versions, delete, and restore as a forward change of the live
//! document through `BoardDocs`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use uuid::Uuid;
use wrapt_boards::{BoardDocs, ItemOp};
use wrapt_boards_api::{BoardItem, BoardsError, VersionKind};
use wrapt_core::time::Clock;

use crate::support::{Fx, user};

const MAYA: u128 = 2;
const NOOR: u128 = 3;

fn item(id: &str, text: &str) -> BoardItem {
    serde_json::from_value(serde_json::json!({
        "id": id, "t": "sticky", "x": 10.0, "y": 20.0, "w": 100.0, "h": 100.0,
        "s": {"c": "yellow"}, "text": text,
    }))
    .unwrap()
}

async fn sorted_items(fx: &Fx, board: Uuid) -> Vec<BoardItem> {
    let mut items = fx.docs.load_items(board).await.unwrap();
    items.sort_by(|a, b| a.id.cmp(&b.id));
    items
}

fn set(fields: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    match fields {
        serde_json::Value::Object(map) => map,
        _ => panic!("an object"),
    }
}

#[tokio::test]
async fn a_manual_version_is_named_listed_and_deleted() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Retro").await;
    fx.docs.seed(
        board.id.as_uuid(),
        &[item("aaaaaaaaaaaa", "One"), item("bbbbbbbbbbbb", "Two")],
    );
    let saved = fx
        .service
        .create_version(&cx, &board.key, "  Before the workshop ")
        .await
        .unwrap();
    assert_eq!(saved.kind, VersionKind::Manual);
    assert_eq!(saved.label.as_deref(), Some("Before the workshop"));
    assert_eq!(saved.item_count, 2);
    assert_eq!(saved.created_by, user(MAYA));
    fx.clock.advance(jiff::SignedDuration::from_secs(60));
    fx.service
        .create_version(&cx, &board.key, "Second")
        .await
        .unwrap();
    let list = fx.service.versions(&cx, &board.key).await.unwrap();
    let labels: Vec<_> = list.iter().map(|v| v.label.as_deref().unwrap()).collect();
    assert_eq!(labels, ["Second", "Before the workshop"], "newest first");
    // The state is stored compressed.
    let (state,): (Vec<u8>,) = sqlx::query_as("SELECT state FROM boards.version WHERE id = $1")
        .bind(saved.id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(state[..4], [0x28, 0xb5, 0x2f, 0xfd], "a zstd frame");
    // Labels are 1 to 255 characters.
    for bad in ["", "   ", &"x".repeat(256)] {
        let error = fx
            .service
            .create_version(&cx, &board.key, bad)
            .await
            .unwrap_err();
        assert!(matches!(error, BoardsError::Invalid(_)), "{error:?}");
    }
    // Delete; another board's version id is not found.
    let other = fx.board(MAYA, "Other").await;
    assert_eq!(
        fx.service
            .delete_version(&cx, &other.key, saved.id)
            .await
            .unwrap_err(),
        BoardsError::NotFound
    );
    fx.service
        .delete_version(&cx, &board.key, saved.id)
        .await
        .unwrap();
    assert_eq!(fx.service.versions(&cx, &board.key).await.unwrap().len(), 1);
    assert_eq!(
        fx.service
            .delete_version(&cx, &board.key, saved.id)
            .await
            .unwrap_err(),
        BoardsError::NotFound
    );
    // Anyone who can read the board lists its versions.
    let noor = fx.cx_of(NOOR).await;
    assert_eq!(
        fx.service.versions(&noor, &board.key).await.unwrap().len(),
        1
    );
}

#[tokio::test]
async fn a_board_keeps_at_most_one_hundred_versions() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Retro").await;
    let id = board.id.as_uuid();
    sqlx::query(
        "INSERT INTO boards.version (id, board_id, kind, label, doc_seq, state, item_count, created_at, created_by)
         SELECT gen_random_uuid(), $1, 'manual', 'Fixture ' || n, 0, '\\x00'::bytea, 0, now(), $2
         FROM generate_series(1, 100) n",
    )
    .bind(id)
    .bind(user(MAYA).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let error = fx
        .service
        .create_version(&cx, &board.key, "One too many")
        .await
        .unwrap_err();
    assert!(matches!(error, BoardsError::Conflict(_)), "{error:?}");
    // Deleting one makes room.
    let first = fx
        .service
        .versions(&cx, &board.key)
        .await
        .unwrap()
        .pop()
        .unwrap();
    fx.service
        .delete_version(&cx, &board.key, first.id)
        .await
        .unwrap();
    fx.service
        .create_version(&cx, &board.key, "Now it fits")
        .await
        .unwrap();
}

#[tokio::test]
async fn restore_is_a_forward_change_with_the_ids_the_items_had() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let noor = fx.cx_of(NOOR).await;
    let board = fx.board(MAYA, "Retro").await;
    let id = board.id.as_uuid();
    let (a, b, c) = ("aaaaaaaaaaaa", "bbbbbbbbbbbb", "cccccccccccc");
    fx.docs.seed(id, &[item(a, "One"), item(b, "Two")]);
    let version = fx
        .service
        .create_version(&cx, &board.key, "Good state")
        .await
        .unwrap();

    // After the version: `a` is edited (text, colour, position), `b` is deleted, `c` is added.
    fx.docs
        .apply_ops(
            id,
            vec![
                ItemOp::Remove(b.to_owned()),
                ItemOp::Add(Box::new(item(c, "Three"))),
                ItemOp::Set {
                    id: a.to_owned(),
                    set: set(serde_json::json!({
                        "text": "One, edited", "s": {"c": "pink"}, "x": 99.0,
                    })),
                    unset: vec![],
                },
            ],
            cx.actor(),
        )
        .await
        .unwrap();
    let before_calls = fx.docs.applied().len();

    let outcome = fx
        .service
        .restore_version(&noor, &board.key, version.id)
        .await
        .unwrap();
    assert_eq!(outcome.version_id, version.id);
    assert_eq!(
        (outcome.restored, outcome.changed, outcome.removed),
        (1, 1, 1)
    );
    assert!(outcome.doc_seq.is_some());
    // The document is the version again, with the ids it had.
    assert_eq!(
        sorted_items(&fx, id).await,
        vec![item(a, "One"), item(b, "Two")]
    );
    // It was one forward transaction, attributed to the person who restored.
    let applied = fx.docs.applied();
    assert_eq!(applied.len(), before_calls + 1);
    let last = applied.last().unwrap();
    assert_eq!(last.actor, user(NOOR).as_uuid());
    assert_eq!(last.ops.len(), 3);
    // The board shows the restore as an edit by Noor.
    let after = fx.service.get(&noor, &board.key).await.unwrap();
    assert_eq!(after.updated_by, user(NOOR));
    assert!(after.version > board.version);

    // Restoring when nothing differs applies nothing.
    let calls = fx.docs.applied().len();
    let again = fx
        .service
        .restore_version(&noor, &board.key, version.id)
        .await
        .unwrap();
    assert_eq!((again.restored, again.changed, again.removed), (0, 0, 0));
    assert_eq!(again.doc_seq, None);
    assert_eq!(fx.docs.applied().len(), calls);
}

#[tokio::test]
async fn a_restore_sets_only_the_fields_that_differ() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Retro").await;
    let id = board.id.as_uuid();
    let a = "aaaaaaaaaaaa";
    fx.docs.seed(id, &[item(a, "One")]);
    let version = fx
        .service
        .create_version(&cx, &board.key, "v")
        .await
        .unwrap();
    // Only the text differs: only the text is set, so a concurrent move of the item survives.
    fx.docs
        .apply_ops(
            id,
            vec![ItemOp::Set {
                id: a.to_owned(),
                set: set(serde_json::json!({"text": "Changed", "x": 500.0})),
                unset: vec![],
            }],
            cx.actor(),
        )
        .await
        .unwrap();
    fx.service
        .restore_version(&cx, &board.key, version.id)
        .await
        .unwrap();
    match &fx.docs.applied().pop().unwrap().ops[..] {
        [ItemOp::Set { set, unset, .. }] => {
            let mut keys: Vec<_> = set.keys().cloned().collect();
            keys.sort();
            assert_eq!(keys, ["text", "x"]);
            assert!(unset.is_empty());
        }
        other => panic!("{other:?}"),
    }
    // A field the version lacks (it was at its default) is unset.
    fx.docs
        .apply_ops(
            id,
            vec![ItemOp::Set {
                id: a.to_owned(),
                set: set(serde_json::json!({"lock": true})),
                unset: vec![],
            }],
            cx.actor(),
        )
        .await
        .unwrap();
    fx.service
        .restore_version(&cx, &board.key, version.id)
        .await
        .unwrap();
    match &fx.docs.applied().pop().unwrap().ops[..] {
        [ItemOp::Set { set, unset, .. }] => {
            assert!(set.is_empty());
            assert_eq!(unset, &["lock".to_owned()]);
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn the_daily_job_takes_one_automatic_version_of_boards_that_changed() {
    let fx = Fx::new().await;
    let active = fx.board(MAYA, "Active").await;
    let quiet = fx.board(MAYA, "Quiet").await;
    fx.docs
        .seed(active.id.as_uuid(), &[item("aaaaaaaaaaaa", "One")]);
    sqlx::query("UPDATE boards.board SET doc_seq = 5, updated_by = $2 WHERE id = $1")
        .bind(active.id.as_uuid())
        .bind(user(NOOR).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let report = fx.run_job("boards.autoversion").await;
    assert_eq!(report.completed, 1, "{report:?}");
    let cx = fx.cx_of(MAYA).await;
    let versions = fx.service.versions(&cx, &active.key).await.unwrap();
    assert_eq!(versions.len(), 1);
    assert_eq!(versions[0].kind, VersionKind::Auto);
    assert_eq!(versions[0].created_by, user(NOOR), "the last editor");
    assert_eq!(versions[0].item_count, 1);
    assert!(
        fx.service
            .versions(&cx, &quiet.key)
            .await
            .unwrap()
            .is_empty()
    );
    // Nothing new, nothing taken; new activity within a day waits, then it is taken.
    fx.run_job("boards.autoversion").await;
    assert_eq!(
        fx.service.versions(&cx, &active.key).await.unwrap().len(),
        1
    );
    sqlx::query("UPDATE boards.board SET doc_seq = 9 WHERE id = $1")
        .bind(active.id.as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.run_job("boards.autoversion").await;
    assert_eq!(
        fx.service.versions(&cx, &active.key).await.unwrap().len(),
        1
    );
    fx.days(1);
    fx.run_job("boards.autoversion").await;
    assert_eq!(
        fx.service.versions(&cx, &active.key).await.unwrap().len(),
        2
    );
    // Trashed boards are skipped.
    let gone = fx.board(MAYA, "Gone").await;
    fx.service.delete(&cx, &gone.key, None).await.unwrap();
    sqlx::query("UPDATE boards.board SET doc_seq = 3 WHERE id = $1")
        .bind(gone.id.as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.days(2);
    fx.run_job("boards.autoversion").await;
    let (n,): (i64,) = sqlx::query_as("SELECT count(*) FROM boards.version WHERE board_id = $1")
        .bind(gone.id.as_uuid())
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 0);
}

async fn fill(fx: &Fx, board: Uuid, kind: &str, n: i32) {
    sqlx::query(
        "INSERT INTO boards.version (id, board_id, kind, label, doc_seq, state, item_count, created_at, created_by)
         SELECT gen_random_uuid(), $1, $3,
                CASE WHEN $3 = 'manual' THEN 'Named ' || g END,
                0, '\\x00'::bytea, 0, now() - make_interval(hours => g), $2
         FROM generate_series(1, $4) g",
    )
    .bind(board)
    .bind(user(MAYA).as_uuid())
    .bind(kind)
    .bind(n)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn count(fx: &Fx, board: Uuid, kind: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM boards.version WHERE board_id = $1 AND kind = $2")
        .bind(board)
        .bind(kind)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn automatic_versions_rotate_at_the_cap_and_never_displace_named_ones() {
    let fx = Fx::new().await;
    let board = fx.board(MAYA, "Busy").await;
    let id = board.id.as_uuid();
    fill(&fx, id, "auto", 100).await;
    fx.days(2);
    sqlx::query("UPDATE boards.board SET doc_seq = 7 WHERE id = $1")
        .bind(id)
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.run_job("boards.autoversion").await;
    assert_eq!(
        count(&fx, id, "auto").await,
        100,
        "the oldest automatic version made room"
    );
    // A board full of named versions takes no automatic one.
    sqlx::query("DELETE FROM boards.version WHERE board_id = $1")
        .bind(id)
        .execute(fx.test.admin())
        .await
        .unwrap();
    fill(&fx, id, "manual", 100).await;
    fx.days(2);
    sqlx::query("UPDATE boards.board SET doc_seq = 8 WHERE id = $1")
        .bind(id)
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.run_job("boards.autoversion").await;
    assert_eq!(count(&fx, id, "auto").await, 0);
    assert_eq!(count(&fx, id, "manual").await, 100);
}

#[tokio::test]
async fn the_sweeper_drops_automatic_versions_after_ninety_days_and_keeps_named_ones() {
    let fx = Fx::new().await;
    let board = fx.board(MAYA, "Old").await;
    let id = board.id.as_uuid();
    for (kind, label, age_days) in [
        ("auto", None, 91),
        ("auto", None, 89),
        ("manual", Some("Named long ago"), 400),
    ] {
        sqlx::query(
            "INSERT INTO boards.version (id, board_id, kind, label, doc_seq, state, item_count, created_at, created_by)
             VALUES (gen_random_uuid(), $1, $2, $3, 0, '\\x00'::bytea, 0, $4, $5)",
        )
        .bind(id)
        .bind(kind)
        .bind(label)
        .bind(wrapt_core::time::Timestamp::from_jiff(
            fx.clock.now().as_jiff() - jiff::SignedDuration::from_hours(24 * age_days),
        ))
        .bind(user(MAYA).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    crate::support::expire(&fx, Default::default()).await;
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT kind, count(*) FROM boards.version WHERE board_id = $1 GROUP BY kind ORDER BY kind",
    )
    .bind(id)
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(rows, vec![("auto".to_owned(), 1), ("manual".to_owned(), 1)]);
}

#[tokio::test]
async fn versions_and_copies_need_a_working_document_store() {
    use std::sync::Arc;
    let fx = Fx::new().await;
    let board = fx.board(MAYA, "Retro").await;
    let mut deps = fx.deps.clone();
    deps.docs = Arc::new(wrapt_boards::NoDocs);
    let service = wrapt_boards::service(deps);
    let cx = fx.cx_of(MAYA).await;
    assert_eq!(
        service
            .create_version(&cx, &board.key, "x")
            .await
            .unwrap_err(),
        BoardsError::Unavailable
    );
    assert_eq!(
        service
            .duplicate(&cx, &board.key, wrapt_boards_api::DuplicateBoard::default())
            .await
            .unwrap_err(),
        BoardsError::Unavailable
    );
    // And no half-made copy is left behind.
    let all = service
        .list(&cx, wrapt_boards_api::ListBoards::default())
        .await
        .unwrap();
    assert_eq!(all.items.len(), 1);
}

#[tokio::test]
async fn an_agent_cannot_restore_a_version_because_restore_removes_items() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let agent = fx.agent_cx(MAYA);
    let board = fx.board(MAYA, "Retro").await;
    let id = board.id.as_uuid();
    let (a, b) = ("aaaaaaaaaaaa", "bbbbbbbbbbbb");
    fx.docs.seed(id, &[item(a, "One"), item(b, "Two")]);
    let version = fx
        .service
        .create_version(&cx, &board.key, "Good state")
        .await
        .unwrap();
    fx.docs
        .apply_ops(id, vec![ItemOp::Remove(b.to_owned())], cx.actor())
        .await
        .unwrap();
    let before = sorted_items(&fx, id).await;
    let calls = fx.docs.applied().len();
    // The agent can write directly, yet the restore would re-add and remove arbitrary items.
    let error = fx
        .service
        .restore_version(&agent, &board.key, version.id)
        .await
        .unwrap_err();
    assert_eq!(error, BoardsError::Forbidden);
    assert_eq!(
        sorted_items(&fx, id).await,
        before,
        "the document is unchanged"
    );
    assert_eq!(fx.docs.applied().len(), calls, "nothing was applied");
}

#[tokio::test]
async fn the_daily_job_drains_every_page_of_eligible_boards() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let mut boards = Vec::new();
    for n in 0..5 {
        let board = fx.board(MAYA, &format!("Board {n}")).await;
        fx.docs
            .seed(board.id.as_uuid(), &[item("aaaaaaaaaaaa", "One")]);
        sqlx::query("UPDATE boards.board SET doc_seq = 5, updated_by = $2 WHERE id = $1")
            .bind(board.id.as_uuid())
            .bind(user(NOOR).as_uuid())
            .execute(fx.test.admin())
            .await
            .unwrap();
        boards.push(board);
    }
    // A page of two: one run must still reach all five boards.
    let (spec, handler) = wrapt_boards::autoversion_job_in_batches(fx.deps.clone(), 2);
    let report = fx.run_handler(spec, handler).await;
    assert_eq!(report.completed, 1, "{report:?}");
    for board in &boards {
        let versions = fx.service.versions(&cx, &board.key).await.unwrap();
        assert_eq!(versions.len(), 1, "{} has its daily version", board.key);
        assert_eq!(versions[0].kind, VersionKind::Auto);
    }
}

/// `GET /boards/{key}/versions/{id}`: the saved items for a preview, readable by anyone who reads
/// the board, and only through the board the version belongs to.
#[tokio::test]
async fn a_version_detail_returns_the_saved_items_to_readers_only() {
    use wrapt_boards_api::{AddBoardMember, BoardRole, BoardVisibility, CreateBoard};
    let fx = Fx::new().await;
    let maya = fx.cx_of(MAYA).await;
    let board = fx
        .service
        .create(
            &maya,
            CreateBoard {
                title: Some("Private retro".into()),
                visibility: Some(BoardVisibility::Restricted),
                ..CreateBoard::default()
            },
        )
        .await
        .unwrap();
    let id = board.id.as_uuid();
    fx.service
        .add_member(
            &maya,
            &board.key,
            AddBoardMember {
                principal: user(NOOR).as_uuid(),
                role: BoardRole::Viewer,
            },
        )
        .await
        .unwrap();
    fx.docs.seed(
        id,
        &[item("aaaaaaaaaaaa", "One"), item("bbbbbbbbbbbb", "Two")],
    );
    let saved = fx
        .service
        .create_version(&maya, &board.key, "Good state")
        .await
        .unwrap();
    // The document moves on; the detail still shows the saved state.
    fx.docs.seed(id, &[item("cccccccccccc", "Three")]);

    let detail = fx
        .service
        .version(&maya, &board.key, saved.id)
        .await
        .unwrap();
    assert_eq!(detail.version, saved);
    let mut items = detail.items;
    items.sort_by(|a, b| a.id.cmp(&b.id));
    assert_eq!(
        items,
        vec![item("aaaaaaaaaaaa", "One"), item("bbbbbbbbbbbb", "Two")]
    );
    // A viewer reads it; a stranger does not find the board.
    let noor = fx.cx_of(NOOR).await;
    assert_eq!(
        fx.service
            .version(&noor, &board.key, saved.id)
            .await
            .unwrap()
            .items
            .len(),
        2
    );
    let stranger = fx.cx_of(4).await;
    assert_eq!(
        fx.service
            .version(&stranger, &board.key, saved.id)
            .await
            .unwrap_err(),
        BoardsError::NotFound
    );
    // The version of another board, or an unknown one, is not found.
    let other = fx.board(MAYA, "Other").await;
    assert_eq!(
        fx.service
            .version(&maya, &other.key, saved.id)
            .await
            .unwrap_err(),
        BoardsError::NotFound
    );
    assert_eq!(
        fx.service
            .version(&maya, &board.key, Uuid::now_v7())
            .await
            .unwrap_err(),
        BoardsError::NotFound
    );
    // A trashed board does not show its history.
    fx.service.delete(&maya, &board.key, None).await.unwrap();
    assert_eq!(
        fx.service
            .version(&noor, &board.key, saved.id)
            .await
            .unwrap_err(),
        BoardsError::NotFound
    );
}
