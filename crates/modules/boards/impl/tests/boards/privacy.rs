//! Boards' C15 privacy handler (plan BD1b task 8): find, export, erase and expire; erasure
//! covers the live document, the update log, the snapshot, versions, queued requests, agent
//! edits and trashed boards; held boards survive; the retention rules run through `expire`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use uuid::Uuid;
use wrapt_boards::collab::board_items;
use wrapt_boards::{BoardDocs, BoardsPrivacy, ItemOp, privacy_entry};
use wrapt_boards_api::{AddBoardMember, BoardItem, BoardRole};
use wrapt_core::time::Clock as _;
use wrapt_privacy_api::{
    EraseAction, EraseMode, EraseReport, LegalHolds, PrivacyError, PrivacyHandler, Retention,
    SubjectIdentifiers, SubjectKind,
};

use crate::real_docs::Real;
use crate::support::{Fx, cutoffs, expire, pcx, user};

const MAYA: u128 = 2;
const NOOR: u128 = 3;
const NAME: &str = "Rowan Vale";
const EMAIL: &str = "rowan.vale@wrapt.example";

const A: &str = "aaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbb";

fn subject(n: u128) -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.user_ids = vec![user(n).as_uuid()];
    s.emails = vec![EMAIL.to_owned()];
    s.names = vec![NAME.to_owned()];
    s.normalized()
}

fn item(id: &str, text: &str, by: Option<u128>) -> BoardItem {
    let mut v = serde_json::json!({
        "id": id, "t": "sticky", "x": 10.0, "y": 20.0, "w": 100.0, "h": 100.0,
        "z": "a0", "s": {"c": "yellow"}, "text": text,
    });
    if let Some(n) = by {
        v["by"] = serde_json::Value::String(format!("user:{}", user(n).as_uuid()));
    }
    serde_json::from_value(v).unwrap()
}

fn entry_of(report: &EraseReport, store: &str, action: &EraseAction) -> u64 {
    report
        .entries
        .iter()
        .find(|e| e.store == store && &e.action == action)
        .map_or(0, |e| e.count)
}

fn held() -> EraseAction {
    EraseAction::Retained {
        reason: "legal hold".to_owned(),
    }
}

async fn raw_hits(fx: &Fx, board: Uuid) -> (i64, i64, i64) {
    let updates: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM boards.doc_update
         WHERE doc_id = $1 AND encode(update, 'escape') ILIKE '%Rowan%'",
    )
    .bind(board)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    let snapshot: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT state FROM boards.doc_snapshot WHERE doc_id = $1")
            .bind(board)
            .fetch_optional(fx.test.admin())
            .await
            .unwrap();
    let snapshot = snapshot.map_or(0, |state| {
        let plain = zstd::bulk::decompress(&state, 64 * 1024 * 1024).unwrap_or(state);
        i64::from(String::from_utf8_lossy(&plain).contains("Rowan"))
    });
    let requests: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM boards.doc_request
         WHERE doc_id = $1 AND (body::text ILIKE '%Rowan%' OR result::text ILIKE '%Rowan%')",
    )
    .bind(board)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    (updates, snapshot, requests)
}

/// The items a fresh reader would load: the stored snapshot with the remaining update rows.
async fn reloaded(fx: &Fx, board: Uuid) -> Vec<BoardItem> {
    use yrs::updates::decoder::Decode;
    use yrs::{Transact, Update};
    let state: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT state FROM boards.doc_snapshot WHERE doc_id = $1")
            .bind(board)
            .fetch_optional(fx.test.admin())
            .await
            .unwrap();
    let doc = wrapt_doc_format::yjs::new_doc(None);
    if let Some(state) = state.filter(|s| !s.is_empty()) {
        let plain = zstd::bulk::decompress(&state, 64 * 1024 * 1024).unwrap();
        doc.transact_mut()
            .apply_update(Update::decode_v1(&plain).unwrap())
            .unwrap();
    }
    let rows: Vec<Vec<u8>> =
        sqlx::query_scalar("SELECT update FROM boards.doc_update WHERE doc_id = $1 ORDER BY seq")
            .bind(board)
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    for row in rows {
        doc.transact_mut()
            .apply_update(Update::decode_v1(&row).unwrap())
            .unwrap();
    }
    board_items(&doc)
}

#[tokio::test]
async fn find_export_and_erase_round_trip_on_the_live_document() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Planning with Rowan Vale").await;
    let id = board.id.as_uuid();
    fx.docs.seed(
        id,
        &[
            item(A, "Ask Rowan Vale about the launch", Some(NOOR)),
            item(B, "Nothing personal here", Some(MAYA)),
        ],
    );
    fx.service
        .add_member(
            &cx,
            &board.key,
            AddBoardMember {
                principal: user(NOOR).as_uuid(),
                role: BoardRole::Editor,
            },
        )
        .await
        .unwrap();
    fx.project(id).await;
    let handler = BoardsPrivacy::new(fx.deps.clone());
    let p = pcx(&fx, LegalHolds::empty());
    let s = subject(NOOR);

    let found = handler.find(&p, &s).await.unwrap();
    let has = |store: &str, relation: &str| {
        found
            .iter()
            .any(|f| f.store == store && f.relation == relation && f.count > 0)
    };
    assert!(has("boards.board", "text"), "{found:?}");
    assert!(has("boards.board_member", "member"), "{found:?}");

    // The export carries the items the person authored as portable board JSON, with the ACL.
    let bundle = handler.export(&p, &s).await.unwrap();
    assert_eq!(bundle.sections.len(), 1);
    let row = &bundle.sections[0].rows[0];
    assert!(row.acl.is_some());
    assert_eq!(row.data["relation"], "author");
    assert_eq!(row.data["board"]["format"], "harness-board");
    let items = row.data["board"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "only the person's own items: {items:?}");
    assert_eq!(items[0]["id"], A);

    let report = handler
        .erase(&p, &s, EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert!(report.total_changed() > 0);
    let after = fx.docs.load_items(id).await.unwrap();
    assert!(
        after
            .iter()
            .all(|i| !i.text.clone().unwrap_or_default().contains("Rowan")),
        "{after:?}"
    );
    let a = after.iter().find(|i| i.id == A).unwrap();
    assert!(a.text.as_deref().unwrap().contains("erased"));
    let b = after.iter().find(|i| i.id == B).unwrap();
    assert_eq!(b.text.as_deref(), Some("Nothing personal here"));
    let got = fx.service.get(&cx, &board.key).await.unwrap();
    assert!(!got.title.contains("Rowan"), "{}", got.title);
    let graph_title: String = sqlx::query_scalar("SELECT title FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert!(!graph_title.contains("Rowan"));
    // The item index is redacted too (search reads it).
    let indexed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM boards.item_index WHERE board_id = $1 AND text ILIKE '%Rowan%'",
    )
    .bind(id)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(indexed, 0);

    // A second run finds nothing left.
    let again = handler
        .erase(&p, &s, EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert_eq!(again.total_changed(), 0, "{again:?}");
    assert_eq!(
        handler
            .find(&p, &s)
            .await
            .unwrap()
            .iter()
            .filter(|f| f.relation == "text")
            .count(),
        0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn erasure_leaves_no_text_in_updates_snapshot_versions_or_requests() {
    let real = Real::new().await;
    let fx = &real.fx;
    let cx = fx.cx_of(MAYA).await;
    let noor = fx.cx_of(NOOR).await;
    let board = fx.board(MAYA, "Retro").await;
    let id = board.id.as_uuid();
    real.docs
        .apply_ops(
            id,
            vec![
                ItemOp::Add(Box::new(item(
                    A,
                    "Ask Rowan Vale about the launch",
                    Some(NOOR),
                ))),
                ItemOp::Add(Box::new(item(B, "Keep this note", Some(MAYA)))),
            ],
            noor.actor(),
        )
        .await
        .unwrap();
    let old = fx
        .service
        .create_version(&cx, &board.key, "Before the cleanup")
        .await
        .unwrap();
    // A request a worker queued earlier, finished, with the text in its body and its result.
    sqlx::query(
        "INSERT INTO boards.doc_request (id, doc_id, kind, body, caller, created_at, deadline, result, finished_at)
         VALUES (gen_random_uuid(), $1, 'items', $2, '{}', $3, $3, $2, $3)",
    )
    .bind(id)
    .bind(serde_json::json!({"items": [{"text": "Ask Rowan Vale"}]}))
    .bind(fx.clock.now())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let (updates, _, requests) = raw_hits(fx, id).await;
    assert_eq!(requests, 1);
    assert!(
        updates > 0,
        "the update log holds the text before the erasure"
    );

    let handler = BoardsPrivacy::new(fx.deps.clone());
    let p = pcx(fx, LegalHolds::empty());
    let s = subject(NOOR);
    let report = handler
        .erase(&p, &s, EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert_eq!(
        entry_of(&report, "boards.version", &EraseAction::Deleted),
        1
    );
    assert_eq!(
        entry_of(&report, "boards.doc_request", &EraseAction::Deleted),
        1
    );

    assert_eq!(
        raw_hits(fx, id).await,
        (0, 0, 0),
        "no stored copy keeps the text"
    );
    // A reader that loads the document from the store sees only the redacted text.
    let reload = reloaded(fx, id).await;
    assert_eq!(reload.len(), 2);
    assert!(
        reload
            .iter()
            .all(|i| !i.text.clone().unwrap_or_default().contains("Rowan")),
        "{reload:?}"
    );
    // The version that held the text is gone: a restore cannot bring it back.
    let versions = fx.service.versions(&cx, &board.key).await.unwrap();
    assert!(versions.iter().all(|v| v.id != old.id), "{versions:?}");
    assert_eq!(
        fx.service
            .restore_version(&cx, &board.key, old.id)
            .await
            .unwrap_err(),
        wrapt_boards_api::BoardsError::NotFound
    );
    // A version taken now restores to the clean text.
    let fresh = fx
        .service
        .create_version(&cx, &board.key, "After")
        .await
        .unwrap();
    fx.service
        .restore_version(&cx, &board.key, fresh.id)
        .await
        .unwrap();
    let live = real.docs.load_items(id).await.unwrap();
    assert!(
        live.iter()
            .all(|i| !i.text.clone().unwrap_or_default().contains("Rowan"))
    );
    assert_eq!(raw_hits(fx, id).await.0, 0);

    let again = handler
        .erase(&p, &s, EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert_eq!(again.total_changed(), 0, "{again:?}");
    real.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_trashed_board_is_rewritten_directly() {
    let real = Real::new().await;
    let fx = &real.fx;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Old retro").await;
    let id = board.id.as_uuid();
    real.docs
        .apply_ops(
            id,
            vec![ItemOp::Add(Box::new(item(
                A,
                "Rowan Vale owns this",
                Some(NOOR),
            )))],
            cx.actor(),
        )
        .await
        .unwrap();
    fx.service.delete(&cx, &board.key, None).await.unwrap();
    assert!(raw_hits(fx, id).await.0 > 0);

    let handler = BoardsPrivacy::new(fx.deps.clone());
    let p = pcx(fx, LegalHolds::empty());
    handler
        .erase(&p, &subject(NOOR), EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert_eq!(raw_hits(fx, id).await, (0, 0, 0));
    let reload = reloaded(fx, id).await;
    assert_eq!(reload.len(), 1);
    assert_eq!(
        reload[0].text.as_deref().map(|t| t.replace('\\', "")),
        Some("[erased] owns this".to_owned())
    );
    real.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_board_keeps_its_text_through_erase_and_expire() {
    let real = Real::new().await;
    let fx = &real.fx;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Held retro").await;
    let id = board.id.as_uuid();
    real.docs
        .apply_ops(
            id,
            vec![ItemOp::Add(Box::new(item(
                A,
                "Rowan Vale said so",
                Some(NOOR),
            )))],
            cx.actor(),
        )
        .await
        .unwrap();
    let handler = BoardsPrivacy::new(fx.deps.clone());
    let holds = LegalHolds::new([id]);
    let report = handler
        .erase(
            &pcx(fx, holds.clone()),
            &subject(NOOR),
            EraseMode::Pseudonymize,
        )
        .await
        .unwrap();
    assert_eq!(entry_of(&report, "boards.board", &held()), 1, "{report:?}");
    assert!(raw_hits(fx, id).await.0 > 0, "the held board is untouched");

    // A held trashed board survives the 30-day purge.
    fx.service.delete(&cx, &board.key, None).await.unwrap();
    fx.days(40);
    let swept = expire(fx, holds).await;
    assert_eq!(swept.total_deleted(), 0, "{swept:?}");
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM boards.board WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(left, 1);
    real.stop().await;
}

#[tokio::test]
async fn expire_applies_the_three_rules_and_a_retention_override() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let handler = BoardsPrivacy::new(fx.deps.clone());
    let trashed = fx.board(MAYA, "Trashed").await;
    let kept = fx.board(MAYA, "Kept").await;
    fx.service.delete(&cx, &trashed.key, None).await.unwrap();
    let kid = kept.id.as_uuid();
    let old = wrapt_core::time::Timestamp::from_jiff(
        fx.clock.now().as_jiff() - jiff::SignedDuration::from_hours(24 * 100),
    );
    sqlx::query(
        "INSERT INTO boards.version (id, board_id, kind, label, doc_seq, state, item_count, created_at, created_by)
         VALUES (gen_random_uuid(), $1, 'auto', NULL, 0, '\\x00'::bytea, 0, $2, $3)",
    )
    .bind(kid)
    .bind(old)
    .bind(user(MAYA).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO boards.agent_edit (id, board_id, actor, ops, before, created_at)
         VALUES (gen_random_uuid(), $1, '{}', '[]', '{}', $2)",
    )
    .bind(kid)
    .bind(old)
    .execute(fx.test.admin())
    .await
    .unwrap();

    // Ten days in the trash: the default 30 keeps it, an override of 5 days purges it.
    fx.days(10);
    let none = expire(&fx, LegalHolds::empty()).await;
    let trash_deleted = |r: &wrapt_privacy_api::ExpireReport| {
        r.entries
            .iter()
            .find(|e| e.rule == "boards.trash")
            .map_or(0, |e| e.deleted)
    };
    assert_eq!(trash_deleted(&none), 0);
    assert_eq!(
        none.total_deleted(),
        2,
        "the old version and agent edit go: {none:?}"
    );
    let overridden = handler
        .expire(
            &pcx(&fx, LegalHolds::empty()),
            &cutoffs(&fx, LegalHolds::empty(), &[("boards.trash", 5)]),
        )
        .await
        .unwrap();
    assert_eq!(trash_deleted(&overridden), 1);
    let boards: i64 = sqlx::query_scalar("SELECT count(*) FROM boards.board WHERE id = $1")
        .bind(trashed.id.as_uuid())
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(boards, 0);
    let versions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM boards.version WHERE board_id = $1")
            .bind(kid)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(versions, 0);

    // The registry's defaults are the PRD's rules.
    let entry = privacy_entry(Arc::new(handler));
    let days = |key: &str| {
        entry
            .retention
            .iter()
            .find(|r| r.key == key)
            .map(|r| r.default)
    };
    assert_eq!(days("boards.trash"), Some(Retention::Days(30)));
    assert_eq!(days("boards.auto_version"), Some(Retention::Days(90)));
    assert_eq!(days("boards.agent_edit"), Some(Retention::Days(90)));
}

#[tokio::test]
async fn delete_mode_removes_the_persons_own_records() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let noor = fx.cx_of(NOOR).await;
    let board = fx.board(MAYA, "Shared").await;
    let id = board.id.as_uuid();
    fx.service
        .add_member(
            &cx,
            &board.key,
            AddBoardMember {
                principal: user(NOOR).as_uuid(),
                role: BoardRole::Editor,
            },
        )
        .await
        .unwrap();
    fx.service.star(&noor, &board.key, true).await.unwrap();
    fx.service.opened(&noor, &board.key).await.unwrap();
    let handler = BoardsPrivacy::new(fx.deps.clone());
    let report = handler
        .erase(
            &pcx(&fx, LegalHolds::empty()),
            &subject(NOOR),
            EraseMode::Delete,
        )
        .await
        .unwrap();
    assert_eq!(
        entry_of(&report, "boards.board_member", &EraseAction::Deleted),
        1
    );
    let members = fx.service.members(&cx, &board.key).await.unwrap();
    assert!(members.iter().all(|m| m.principal != user(NOOR).as_uuid()));
    let (starred, opened): (Vec<Uuid>, serde_json::Value) =
        sqlx::query_as("SELECT starred_by, last_opened FROM boards.board WHERE id = $1")
            .bind(id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(starred.is_empty());
    assert!(opened.get(user(NOOR).as_uuid().to_string()).is_none());
    fx.assert_mirrored(id).await;
    let (_, _, principals, _) = fx.entity(id).await;
    assert!(!principals.contains(&user(NOOR).as_uuid()));
}

#[tokio::test]
async fn only_the_system_may_use_the_handler() {
    let fx = Fx::new().await;
    let handler = BoardsPrivacy::new(fx.deps.clone());
    let mut p = pcx(&fx, LegalHolds::empty());
    p.ctx = fx.cx_of(MAYA).await;
    assert_eq!(
        handler.find(&p, &subject(NOOR)).await.unwrap_err(),
        PrivacyError::Forbidden
    );
}

/// A browser-shaped document in which "Rowan Vale" is typed by two clients (`Rowan ` by one,
/// `Vale` by the other), so no contiguous copy of the name exists in the encoding.
fn split_name_state(item_id: &str) -> Vec<u8> {
    use yrs::updates::decoder::Decode;
    use yrs::updates::encoder::Encode;
    use yrs::{
        Any, Doc, GetString, Map, MapPrelim, ReadTxn, Transact, Update, XmlElementPrelim,
        XmlFragment, XmlFragmentPrelim, XmlOut, XmlTextPrelim,
    };
    let a = wrapt_doc_format::yjs::new_doc(Some(11));
    let b = wrapt_doc_format::yjs::new_doc(Some(22));
    {
        let items = a.get_or_insert_map("items");
        let meta = a.get_or_insert_map("meta");
        let mut txn = a.transact_mut();
        meta.insert(&mut txn, "v", Any::from(1_i64));
        let item = items.insert(
            &mut txn,
            item_id.to_owned(),
            MapPrelim::from([("t", Any::from("sticky"))]),
        );
        item.insert(
            &mut txn,
            "g",
            Any::from_json("[0.0, 0.0, 100.0, 100.0, 0.0, null]").unwrap(),
        );
        item.insert(&mut txn, "z", Any::from("a0"));
        let fragment = item.insert(&mut txn, "tx", XmlFragmentPrelim::default());
        let p = fragment.insert(&mut txn, 0, XmlElementPrelim::empty("paragraph"));
        p.insert(&mut txn, 0, XmlTextPrelim::new("Rowan "));
    }
    let sync = |from: &Doc, to: &Doc| {
        let bytes = from
            .transact()
            .encode_state_as_update_v1(&to.transact().state_vector());
        to.transact_mut()
            .apply_update(Update::decode_v1(&bytes).unwrap())
            .unwrap();
    };
    sync(&a, &b);
    {
        let items = b.get_or_insert_map("items");
        let txn = b.transact();
        let Some(yrs::Out::YMap(item)) = items.get(&txn, item_id) else {
            panic!("item")
        };
        let Some(yrs::Out::YXmlFragment(fragment)) = item.get(&txn, "tx") else {
            panic!("fragment")
        };
        let Some(XmlOut::Element(p)) = fragment.get(&txn, 0) else {
            panic!("paragraph")
        };
        let Some(XmlOut::Text(t)) = p.get(&txn, 0) else {
            panic!("text")
        };
        drop(txn);
        let mut txn = b.transact_mut();
        let len = yrs::Text::len(&t, &txn);
        yrs::Text::insert(&t, &mut txn, len, "Vale");
        assert_eq!(GetString::get_string(&t, &txn), "Rowan Vale");
    }
    sync(&b, &a);
    let state = a
        .transact()
        .encode_state_as_update_v1(&yrs::StateVector::default());
    let _ = Encode::encode_v1(&a.transact().state_vector());
    state
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn erasure_decodes_history_semantically_when_the_name_is_split_across_clients() {
    let real = Real::new().await;
    let fx = &real.fx;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Retro").await;
    let id = board.id.as_uuid();
    real.docs
        .apply_ops(
            id,
            vec![ItemOp::Add(Box::new(item(B, "Keep this note", Some(MAYA))))],
            cx.actor(),
        )
        .await
        .unwrap();
    let state = split_name_state(A);
    assert!(
        !String::from_utf8_lossy(&state).contains("Rowan Vale"),
        "the encoding holds no contiguous copy of the name"
    );
    // History only: the live document never held the text; two stored versions did.
    let mut ids = Vec::new();
    for label in ["Old one", "Old two"] {
        let version = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO boards.version (id, board_id, kind, label, doc_seq, state, item_count, created_at, created_by)
             VALUES ($1, $2, 'manual', $3, 1, $4, 1, $5, $6)",
        )
        .bind(version)
        .bind(id)
        .bind(label)
        .bind(zstd::bulk::compress(&state, 3).unwrap())
        .bind(fx.clock.now())
        .bind(user(MAYA).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
        ids.push(version);
    }
    // A clean version that must stay.
    let clean = fx
        .service
        .create_version(&cx, &board.key, "Clean")
        .await
        .unwrap();

    let handler = BoardsPrivacy::new(fx.deps.clone());
    let p = pcx(fx, LegalHolds::empty());
    let s = subject(NOOR);
    let found = handler.find(&p, &s).await.unwrap();
    assert!(
        found
            .iter()
            .any(|f| f.store == "boards.board" && f.relation == "text"),
        "find sees the history-only text: {found:?}"
    );
    let report = handler
        .erase(&p, &s, EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert_eq!(
        entry_of(&report, "boards.version", &EraseAction::Deleted),
        2,
        "{report:?}"
    );
    let versions = fx.service.versions(&cx, &board.key).await.unwrap();
    assert!(
        versions.iter().all(|v| !ids.contains(&v.id)),
        "{versions:?}"
    );
    assert!(versions.iter().any(|v| v.id == clean.id));
    for old in ids {
        assert_eq!(
            fx.service
                .restore_version(&cx, &board.key, old)
                .await
                .unwrap_err(),
            wrapt_boards_api::BoardsError::NotFound
        );
    }
    fx.service
        .restore_version(&cx, &board.key, clean.id)
        .await
        .unwrap();
    let live = real.docs.load_items(id).await.unwrap();
    assert!(
        live.iter()
            .all(|i| !i.text.clone().unwrap_or_default().contains("Rowan"))
    );
    real.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn erasure_finds_a_name_split_across_clients_in_snapshot_and_update_rows() {
    let real = Real::new().await;
    let fx = &real.fx;
    let board = fx.board(MAYA, "Retro").await;
    let id = board.id.as_uuid();
    // The stored document (snapshot plus update rows) of a trashed-free live board names the
    // person only through two clients' edits.
    let state = split_name_state(A);
    let sv = {
        use yrs::updates::encoder::Encode;
        use yrs::{ReadTxn, Transact};
        let doc = wrapt_doc_format::yjs::doc_from_update(&state).unwrap();
        doc.transact().state_vector().encode_v1()
    };
    sqlx::query(
        "INSERT INTO boards.doc_snapshot (doc_id, upto_seq, state, state_vector, created_at)
         VALUES ($1, 0, $2, $3, $4)
         ON CONFLICT (doc_id) DO UPDATE SET state = EXCLUDED.state, state_vector = EXCLUDED.state_vector",
    )
    .bind(id)
    .bind(zstd::bulk::compress(&state, 3).unwrap())
    .bind(sv)
    .bind(fx.clock.now())
    .execute(fx.test.admin())
    .await
    .unwrap();
    assert!(!String::from_utf8_lossy(&state).contains("Rowan Vale"));
    let handler = BoardsPrivacy::new(fx.deps.clone());
    let p = pcx(fx, LegalHolds::empty());
    let s = subject(NOOR);
    let found = handler.find(&p, &s).await.unwrap();
    assert!(
        found
            .iter()
            .any(|f| f.store == "boards.board" && f.relation == "text"),
        "{found:?}"
    );
    handler
        .erase(&p, &s, EraseMode::Pseudonymize)
        .await
        .unwrap();
    let after = reloaded(fx, id).await;
    assert!(
        after
            .iter()
            .all(|i| !i.text.clone().unwrap_or_default().contains("Rowan")),
        "{after:?}"
    );
    real.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_archived_board_is_redacted_through_the_real_runtime() {
    let real = Real::new().await;
    let fx = &real.fx;
    let cx = fx.cx_of(MAYA).await;
    let noor = fx.cx_of(NOOR).await;
    let board = fx.board(MAYA, "Retro").await;
    let id = board.id.as_uuid();
    real.docs
        .apply_ops(
            id,
            vec![
                ItemOp::Add(Box::new(item(A, "Ask Rowan Vale about it", Some(NOOR)))),
                ItemOp::Add(Box::new(item(B, "Keep this note", Some(MAYA)))),
            ],
            noor.actor(),
        )
        .await
        .unwrap();
    fx.service.archive(&cx, &board.key, None).await.unwrap();
    // The ordinary write path refuses an archived board, even for the platform.
    assert!(
        real.docs
            .apply_ops(id, vec![ItemOp::Remove(B.to_owned())], noor.actor())
            .await
            .is_err()
    );

    let handler = BoardsPrivacy::new(fx.deps.clone());
    let p = pcx(fx, LegalHolds::empty());
    let s = subject(NOOR);
    handler
        .erase(&p, &s, EraseMode::Pseudonymize)
        .await
        .unwrap();
    let after = reloaded(fx, id).await;
    assert_eq!(after.len(), 2, "{after:?}");
    assert!(
        after
            .iter()
            .all(|i| !i.text.clone().unwrap_or_default().contains("Rowan")),
        "{after:?}"
    );
    assert_eq!(raw_hits(fx, id).await, (0, 0, 0));
    let again = handler
        .erase(&p, &s, EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert_eq!(again.total_changed(), 0, "{again:?}");
    real.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn erasure_redacts_a_browser_authored_connector_label() {
    use wrapt_core::time::Clock as _;
    let real = Real::new().await;
    let fx = &real.fx;
    let board = fx.board(MAYA, "Handoffs").await;
    let id = board.id.as_uuid();
    let state = crate::real_docs::browser_doc_with_label("Handoff with Rowan Vale");
    {
        use yrs::ReadTxn;
        use yrs::updates::encoder::Encode;
        let doc = wrapt_doc_format::yjs::doc_from_update(&state).unwrap();
        let sv = yrs::Transact::transact(&doc).state_vector().encode_v1();
        sqlx::query(
            "INSERT INTO boards.doc_snapshot (doc_id, upto_seq, state, state_vector, created_at)
             VALUES ($1, 0, $2, $3, $4)
             ON CONFLICT (doc_id) DO UPDATE SET state = EXCLUDED.state,
                 state_vector = EXCLUDED.state_vector",
        )
        .bind(id)
        .bind(zstd::bulk::compress(&state, 3).unwrap())
        .bind(sv)
        .bind(fx.clock.now())
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    let handler = BoardsPrivacy::new(fx.deps.clone());
    let p = pcx(fx, LegalHolds::empty());
    let s = subject(NOOR);
    let found = handler.find(&p, &s).await.unwrap();
    assert!(
        found
            .iter()
            .any(|f| f.store == "boards.board" && f.relation == "text"),
        "find sees the label: {found:?}"
    );
    handler
        .erase(&p, &s, EraseMode::Pseudonymize)
        .await
        .unwrap();
    let after = reloaded(fx, id).await;
    let label = after
        .iter()
        .find_map(|i| i.c.as_ref().and_then(|c| c.lb.clone()))
        .unwrap_or_default();
    assert!(!label.is_empty() && !label.contains("Rowan"), "{label}");
    real.stop().await;
}

/// Rows of the two agent ledgers that carry the subject's text: a stored result and an inverse.
async fn seed_ledgers(fx: &Fx, board: Uuid) -> (Uuid, Uuid) {
    let (noor, maya) = (user(NOOR).as_uuid(), user(MAYA).as_uuid());
    let now = fx.clock.now();
    for (actor, key, result) in [
        (
            format!("TH-1:{noor}"),
            "k-own",
            serde_json::json!({"status": "applied", "note": "Rowan Vale asked for this"}),
        ),
        (
            format!("TH-1:{maya}"),
            "k-other",
            serde_json::json!({"status": "proposed", "note": "for rowan.vale@wrapt.example"}),
        ),
    ] {
        sqlx::query(
            "INSERT INTO boards.tool_request
                 (actor_key, idempotency_key, tool, request_hash, result, created_at)
             VALUES ($1, $2, 'add_to_board', 'h', $3, $4)",
        )
        .bind(actor)
        .bind(key)
        .bind(result)
        .bind(now)
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    let (applied, reverted) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query(
        "INSERT INTO boards.apply_ledger (proposal_id, operation, fenced_through, result)
         VALUES ($1, 'apply', 3, $3), ($2, 'revert', 0, NULL)",
    )
    .bind(applied)
    .bind(reverted)
    .bind(serde_json::json!({
        "version": 4, "at": now,
        "inverse": {"agent_edit_id": Uuid::now_v7(), "before": [{"text": "Ask Rowan Vale"}]},
        "board": board,
    }))
    .execute(fx.test.admin())
    .await
    .unwrap();
    (applied, reverted)
}

async fn ledger_text(fx: &Fx) -> i64 {
    sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM boards.tool_request
                  WHERE result::text ILIKE '%Rowan%' OR result::text ILIKE '%rowan.vale%')
              + (SELECT count(*) FROM boards.apply_ledger WHERE result::text ILIKE '%Rowan%')",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn erasure_redacts_the_text_in_stored_results_and_keeps_the_fence() {
    let fx = Fx::new().await;
    let board = fx.board(MAYA, "Ledgers").await.id.as_uuid();
    let (applied, reverted) = seed_ledgers(&fx, board).await;
    assert_eq!(ledger_text(&fx).await, 3);
    let handler = BoardsPrivacy::new(fx.deps.clone());

    let found = handler
        .find(&pcx(&fx, LegalHolds::empty()), &subject(NOOR))
        .await
        .unwrap();
    let count = |store: &str| {
        found
            .iter()
            .filter(|f| f.store == store)
            .map(|f| f.count)
            .sum::<u64>()
    };
    assert!(count("boards.tool_request") >= 2, "{found:?}");
    assert_eq!(count("boards.apply_ledger"), 1, "{found:?}");

    let report = handler
        .erase(
            &pcx(&fx, LegalHolds::empty()),
            &subject(NOOR),
            EraseMode::Pseudonymize,
        )
        .await
        .unwrap();
    assert_eq!(
        entry_of(&report, "boards.tool_request", &EraseAction::Redacted),
        2
    );
    assert_eq!(
        entry_of(&report, "boards.apply_ledger", &EraseAction::Redacted),
        1
    );
    assert_eq!(ledger_text(&fx).await, 0, "no stored result keeps the text");
    // The fence and the identity of the rows are kept.
    let rows: Vec<(Uuid, String, i64, bool)> = sqlx::query_as(
        "SELECT proposal_id, operation, fenced_through, result IS NOT NULL
         FROM boards.apply_ledger ORDER BY operation",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![
            (applied, "apply".to_owned(), 3, true),
            (reverted, "revert".to_owned(), 0, false)
        ]
    );
    let tool: i64 = sqlx::query_scalar("SELECT count(*) FROM boards.tool_request")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(tool, 2, "pseudonymizing keeps the replay rows");

    // Delete mode also removes the person's own replay rows.
    let report = handler
        .erase(
            &pcx(&fx, LegalHolds::empty()),
            &subject(NOOR),
            EraseMode::Delete,
        )
        .await
        .unwrap();
    assert_eq!(
        entry_of(&report, "boards.tool_request", &EraseAction::Deleted),
        1
    );
    let left: Vec<String> = sqlx::query_scalar("SELECT idempotency_key FROM boards.tool_request")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(left, vec!["k-other".to_owned()]);
}

#[tokio::test]
async fn the_agent_edit_rule_also_expires_the_ledgers() {
    let fx = Fx::new().await;
    let board = fx.board(MAYA, "Ledgers").await.id.as_uuid();
    let (applied, _) = seed_ledgers(&fx, board).await;
    // A held board's ledger result survives (it names an edit of that board).
    let held_edit = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO boards.agent_edit (id, board_id, actor, ops, before, created_at)
         VALUES ($1, $2, '{}', '{}', '[]', $3)",
    )
    .bind(held_edit)
    .bind(board)
    .bind(fx.clock.now())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let held_proposal = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO boards.apply_ledger (proposal_id, operation, fenced_through, result)
         VALUES ($1, 'apply', 1, $2)",
    )
    .bind(held_proposal)
    .bind(serde_json::json!({"at": fx.clock.now(), "inverse": {"agent_edit_id": held_edit}}))
    .execute(fx.test.admin())
    .await
    .unwrap();
    fx.days(100);
    let handler = BoardsPrivacy::new(fx.deps.clone());
    let holds = LegalHolds::new([board]);
    let report = handler
        .expire(
            &pcx(&fx, holds.clone()),
            &cutoffs(&fx, holds, &[("boards.agent_edit", 90)]),
        )
        .await
        .unwrap();
    let deleted = |store: &str| {
        report
            .entries
            .iter()
            .filter(|e| e.rule == "boards.agent_edit" && e.store == store)
            .map(|e| e.deleted)
            .sum::<u64>()
    };
    // The ledger row of an unheld proposal with an old result goes; a fence-only row (no
    // result, no date) stays; the held board's stays.
    assert_eq!(deleted("boards.apply_ledger"), 1, "{report:?}");
    assert_eq!(deleted("boards.tool_request"), 2, "{report:?}");
    let left: Vec<Uuid> = sqlx::query_scalar(
        "SELECT proposal_id FROM boards.apply_ledger ORDER BY operation, proposal_id",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert!(!left.contains(&applied) && left.contains(&held_proposal));
    assert_eq!(left.len(), 2);
}

/// The ledger rows of a board follow the board's legal hold in erasure, delete mode and
/// expiry: a held board's recorded creation result keeps its title.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_ledger_rows_of_a_held_board_survive_erasure_and_expiry() {
    use wrapt_boards_api::CreateAgentBoard;
    use wrapt_core::principal::PolicyMode;
    let w = crate::agent_actor::World::new().await;
    let fx = &w.fx;
    let agent = wrapt_boards::boards_agent(fx.deps.clone());
    let cx = fx.agent_cx_as(NOOR, "TH-1", PolicyMode::Direct, None);
    let made = agent
        .create_board(
            &cx,
            CreateAgentBoard {
                title: Some("Rowan Vale roadmap".to_owned()),
                ..CreateAgentBoard::default()
            },
            wrapt_boards_api::AgentWriteOptions {
                idempotency_key: Some("c-1".to_owned()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let noor = fx.cx_of(NOOR).await;
    let board = fx
        .service
        .get(&noor, made.reference.as_deref().unwrap())
        .await
        .unwrap()
        .id
        .as_uuid();
    let titled = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM boards.tool_request WHERE result::text ILIKE '%Rowan Vale%'",
        )
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
    };
    assert_eq!(titled().await, 1);
    let handler = BoardsPrivacy::new(fx.deps.clone());
    let holds = LegalHolds::new([board]);

    // Pseudonymizing leaves the held board's recorded result alone.
    let report = handler
        .erase(
            &pcx(fx, holds.clone()),
            &subject(NOOR),
            EraseMode::Pseudonymize,
        )
        .await
        .unwrap();
    assert_eq!(titled().await, 1, "{report:?}");
    assert!(
        entry_of(&report, "boards.tool_request", &held()) >= 1,
        "{report:?}"
    );
    // Delete mode keeps it too.
    handler
        .erase(&pcx(fx, holds.clone()), &subject(NOOR), EraseMode::Delete)
        .await
        .unwrap();
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM boards.tool_request")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(rows, 1, "the held board's replay row stays");
    // So does expiry.
    fx.days(100);
    handler
        .expire(
            &pcx(fx, holds.clone()),
            &cutoffs(fx, holds, &[("boards.agent_edit", 90)]),
        )
        .await
        .unwrap();
    assert_eq!(titled().await, 1, "expiry keeps a held board's rows");
    // Released, the same rows go.
    handler
        .erase(
            &pcx(fx, LegalHolds::empty()),
            &subject(NOOR),
            EraseMode::Pseudonymize,
        )
        .await
        .unwrap();
    assert_eq!(titled().await, 0);
    w.stop().await;
}

/// Real documents on which a person edits the board in the moment before an erasure writes.
struct EditFirst {
    inner: Arc<wrapt_boards::collab::YrsDocs>,
    edit: std::sync::Mutex<Option<Vec<ItemOp>>>,
}

#[async_trait::async_trait]
impl BoardDocs for EditFirst {
    async fn load_items(&self, board: Uuid) -> Result<Vec<BoardItem>, wrapt_boards::DocsError> {
        self.inner.load_items(board).await
    }
    async fn decode_state(&self, s: &[u8]) -> Result<Vec<BoardItem>, wrapt_boards::DocsError> {
        self.inner.decode_state(s).await
    }
    async fn apply_ops(
        &self,
        board: Uuid,
        ops: Vec<ItemOp>,
        actor: &wrapt_core::actor::Actor,
    ) -> Result<i64, wrapt_boards::DocsError> {
        self.inner.apply_ops(board, ops, actor).await
    }
    async fn redact(
        &self,
        board: Uuid,
        subject: &SubjectIdentifiers,
        actor: &wrapt_core::actor::Actor,
    ) -> Result<(), wrapt_boards::DocsError> {
        let edit = self.edit.lock().unwrap().take();
        if let Some(edit) = edit {
            self.inner.apply_ops(board, edit, actor).await?;
        }
        self.inner.redact(board, subject, actor).await
    }
    async fn full_state(
        &self,
        board: Uuid,
    ) -> Result<wrapt_boards::DocState, wrapt_boards::DocsError> {
        self.inner.full_state(board).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edit_made_while_a_board_is_erased_is_kept_and_erased_too() {
    let real = Real::new()
        .await
        .layered(|docs| {
            let text = |id: &str, text: &str| ItemOp::Set {
                id: id.to_owned(),
                set: serde_json::json!({ "text": text })
                    .as_object()
                    .unwrap()
                    .clone(),
                unset: Vec::new(),
            };
            Arc::new(EditFirst {
                inner: docs,
                edit: std::sync::Mutex::new(Some(vec![
                    text(A, "Ask Rowan Vale on Monday"),
                    text(B, "Rowan Vale agreed"),
                ])),
            })
        })
        .await;
    let fx = &real.fx;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Retro").await;
    let id = board.id.as_uuid();
    real.docs
        .apply_ops(
            id,
            vec![
                ItemOp::Add(Box::new(item(A, "Ask Rowan Vale", None))),
                ItemOp::Add(Box::new(item(B, "Nobody yet", None))),
            ],
            cx.actor(),
        )
        .await
        .unwrap();
    BoardsPrivacy::new(fx.deps.clone())
        .erase(
            &pcx(fx, LegalHolds::empty()),
            &subject(NOOR),
            EraseMode::Pseudonymize,
        )
        .await
        .unwrap();
    let mut items = real.docs.load_items(id).await.unwrap();
    items.sort_by(|a, b| a.id.cmp(&b.id));
    let texts: Vec<_> = items.iter().filter_map(|i| i.text.as_deref()).collect();
    assert_eq!(
        texts,
        [r"Ask \[erased\] on Monday", r"\[erased\] agreed"],
        "the edit stays and the name it repeats goes"
    );
    real.stop().await;
}

/// A board's state above the hard size limit, with one item that names the person. Such a board
/// is read-only for people; only an older Wrapt or several large pastes at once leave one.
fn oversized_state() -> Vec<u8> {
    use yrs::{Map as _, MapPrelim, Transact as _};
    let doc = wrapt_doc_format::yjs::new_doc(Some(7));
    let items = doc.get_or_insert_map("items");
    let filler = "x".repeat(1024 * 1024);
    let mut txn = doc.transact_mut();
    let named: yrs::MapRef = items.insert(&mut txn, A, MapPrelim::default());
    named.insert(&mut txn, "t", "sticky");
    let data: yrs::MapRef = named.insert(&mut txn, "d", MapPrelim::default());
    data.insert(&mut txn, "note", "Ask Rowan Vale");
    for n in 0..=wrapt_boards_api::MAX_DOC_BYTES / filler.len() {
        let item: yrs::MapRef =
            items.insert(&mut txn, format!("filler{n:06}"), MapPrelim::default());
        item.insert(&mut txn, "t", "sticky");
        let data: yrs::MapRef = item.insert(&mut txn, "d", MapPrelim::default());
        data.insert(&mut txn, "filler", filler.as_str());
    }
    drop(txn);
    let state = wrapt_doc_format::yjs::encode_state(&doc);
    assert!(state.len() > wrapt_boards_api::MAX_DOC_BYTES);
    state
}

/// The stored snapshot of a board, decompressed.
async fn stored_state(fx: &Fx, board: Uuid) -> Vec<u8> {
    let state: Vec<u8> =
        sqlx::query_scalar("SELECT state FROM boards.doc_snapshot WHERE doc_id = $1")
            .bind(board)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    wrapt_collab::unzip(&state).unwrap()
}

fn names_rowan(bytes: &[u8]) -> bool {
    bytes.windows(5).any(|w| w == b"Rowan")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_board_above_the_size_limit_is_erased_live_in_the_trash_and_in_its_versions() {
    let real = Real::new().await;
    let fx = &real.fx;
    let cx = fx.cx_of(MAYA).await;
    let live = fx.board(MAYA, "Large").await;
    let trashed = fx.board(MAYA, "Large and deleted").await;
    let state = oversized_state();
    let packed = zstd::bulk::compress(&state, 3).unwrap();
    for board in [live.id.as_uuid(), trashed.id.as_uuid()] {
        sqlx::query(
            "INSERT INTO boards.doc_snapshot (doc_id, upto_seq, state, state_vector, created_at)
             VALUES ($1, 0, $2, '\\x00', now())
             ON CONFLICT (doc_id) DO UPDATE SET state = EXCLUDED.state",
        )
        .bind(board)
        .bind(&packed)
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    let version = fx
        .service
        .create_version(&cx, &live.key, "Before the meeting")
        .await
        .unwrap();
    fx.service.delete(&cx, &trashed.key, None).await.unwrap();

    let handler = BoardsPrivacy::new(fx.deps.clone());
    let p = pcx(fx, LegalHolds::empty());
    let s = subject(NOOR);
    handler
        .erase(&p, &s, EraseMode::Pseudonymize)
        .await
        .unwrap();

    for board in [live.id.as_uuid(), trashed.id.as_uuid()] {
        assert!(!names_rowan(&stored_state(fx, board).await), "{board}");
        assert_eq!(raw_hits(fx, board).await.0, 0);
    }
    let named = real.docs.load_items(live.id.as_uuid()).await.unwrap();
    let named = named.iter().find(|i| i.id == A).unwrap();
    assert!(
        serde_json::to_string(named)
            .unwrap()
            .contains("Ask [erased]"),
        "{named:?}"
    );
    let versions: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM boards.version WHERE board_id = $1")
            .bind(live.id.as_uuid())
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert!(!versions.contains(&version.id), "the version is deleted");
    let again = handler
        .erase(&p, &s, EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert_eq!(again.total_changed(), 0, "{again:?}");
    real.stop().await;
}

/// The database takes at most 20 MB in one row of changes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_erasure_that_changes_more_than_one_row_takes_is_still_one_step() {
    let real = Real::new().await;
    let fx = &real.fx;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Names").await;
    let id = board.id.as_uuid();
    // Far more characters come than go: 600 long texts that are full of a short name.
    let text = "Ada ".repeat(wrapt_boards_api::MAX_TEXT_CHARS / 4);
    let notes: Vec<ItemOp> = (0..600)
        .map(|n| {
            ItemOp::Add(Box::new(item(
                &format!("note{n:08}"),
                text.trim_end(),
                None,
            )))
        })
        .collect();
    for some in notes.chunks(100) {
        real.docs
            .apply_ops(id, some.to_vec(), cx.actor())
            .await
            .unwrap();
    }
    let rows = "SELECT count(*), coalesce(max(octet_length(update)), 0)::bigint, \
                       coalesce(sum(octet_length(update)), 0)::bigint, count(DISTINCT xmin::text) \
                FROM boards.doc_update WHERE doc_id = $1 AND seq > $2";
    let before: i64 = sqlx::query_scalar("SELECT max(seq) FROM boards.doc_update")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.names = vec!["Ada".to_owned()];
    let system = wrapt_core::actor::Actor::System {
        user_id: wrapt_core::principal::SYSTEM_USER_ID,
        component: "boards.tests".to_owned(),
    };
    real.docs.redact(id, &s, &system).await.unwrap();

    let (count, largest, all, transactions): (i64, i64, i64, i64) = sqlx::query_as(rows)
        .bind(id)
        .bind(before)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert!(all > 20 * 1024 * 1024, "{all} bytes");
    assert!(largest < 2 * 1024 * 1024, "{largest} bytes");
    assert!(count < 100, "{count} rows");
    assert_eq!(transactions, 1);
    // What is stored is the document that is open.
    let open = real.docs.load_items(id).await.unwrap();
    assert_eq!(open.len(), 600);
    assert!(
        open.iter()
            .all(|i| !i.text.as_deref().unwrap().contains("Ada"))
    );
    let stored: Vec<Vec<u8>> =
        sqlx::query_scalar("SELECT update FROM boards.doc_update WHERE doc_id = $1 ORDER BY seq")
            .bind(id)
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    let merged = yrs::merge_updates_v1(&stored).unwrap();
    let doc = wrapt_doc_format::yjs::doc_from_update(&merged).unwrap();
    let state = wrapt_doc_format::yjs::encode_state(&doc);
    assert!(!state.windows(3).any(|w| w == b"Ada"));
    real.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_text_that_outgrows_its_limit_by_the_replacement_is_erased() {
    let real = Real::new().await;
    let fx = &real.fx;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Names").await;
    let id = board.id.as_uuid();
    // A name shorter than its replacement, in a text as long as a text may be.
    let text = "Ada ".repeat(wrapt_boards_api::MAX_TEXT_CHARS / 4);
    real.docs
        .apply_ops(
            id,
            vec![ItemOp::Add(Box::new(item(A, text.trim_end(), None)))],
            cx.actor(),
        )
        .await
        .unwrap();
    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.names = vec!["Ada".to_owned()];
    BoardsPrivacy::new(fx.deps.clone())
        .erase(&pcx(fx, LegalHolds::empty()), &s, EraseMode::Pseudonymize)
        .await
        .unwrap();
    let items = real.docs.load_items(id).await.unwrap();
    assert!(!items[0].text.as_deref().unwrap().contains("Ada"));
    real.stop().await;
}
