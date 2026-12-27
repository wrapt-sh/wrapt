//! Merge and aliases (plan T10). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;

use sqlx::{FromRow, query_as};
use support::write::{
    clone_graph, external, gadget, gadget_with, link_tuples, new_gadget, new_widget, raw_alias,
    raw_link, raw_user_mention, set_state, state_of, wait_for_lock_waiter, widget, widget_with,
};
use support::{GD, GraphDb, gadgets_tx, graph_db, user_id, widgets_tx};
use uuid::Uuid;
use wrapt_core::refs::HumanKey;
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_graph::{AliasReason, GraphError, GraphEvent, NewChild, NewEntity};

const fn id(n: u128) -> Uuid {
    Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0000 + n)
}

async fn gadget_id(g: &GraphDb, n: u128, title: &str) -> Uuid {
    gadget_with(
        g,
        NewEntity {
            id: id(n),
            ..new_gadget(title)
        },
    )
    .await;
    id(n)
}

async fn widget_id(g: &GraphDb, n: u128, title: &str) -> Uuid {
    widget_with(
        g,
        NewEntity {
            id: id(n),
            ..new_widget(title)
        },
    )
    .await;
    id(n)
}

#[derive(Debug, FromRow)]
struct Row {
    id: Uuid,
    from_id: Uuid,
    to_id: Uuid,
    kind: String,
    source: String,
    anchor_key: String,
}

async fn rows(g: &GraphDb) -> Vec<Row> {
    query_as("SELECT id, from_id, to_id, kind, source, anchor_key FROM graph.link")
        .fetch_all(g.test.admin())
        .await
        .unwrap()
}

fn endpoints(rows: &[Row], link: Uuid) -> Option<(Uuid, Uuid)> {
    rows.iter()
        .find(|r| r.id == link)
        .map(|r| (r.from_id, r.to_id))
}

#[derive(Debug, FromRow)]
struct Entity {
    state: String,
    title: String,
    chip_state: Option<String>,
    merged_into: Option<Uuid>,
}

async fn entity(g: &GraphDb, id: Uuid) -> Entity {
    query_as("SELECT state, title, chip_state, merged_into FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(g.test.admin())
        .await
        .unwrap()
}

async fn aliases_of(g: &GraphDb, entity: Uuid) -> Vec<(String, String)> {
    query_as("SELECT alias, reason FROM graph.alias WHERE entity_id = $1 ORDER BY alias")
        .bind(entity)
        .fetch_all(g.test.admin())
        .await
        .unwrap()
}

async fn mentions_of(g: &GraphDb, entity: Uuid) -> Vec<(Uuid, String)> {
    query_as(
        "SELECT user_id, field FROM graph.user_mention WHERE entity_id = $1 ORDER BY user_id, field",
    )
    .bind(entity)
    .fetch_all(g.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn merge_repoints_links_and_moves_everything_else() {
    let g = graph_db().await;
    // ids are chosen so that the symmetric links need re-ordering: q_low < loser < q_mid < winner < q_high
    let (q_low, loser, q_mid, q_dup, winner, q_high) =
        (id(5), id(10), id(15), id(16), id(20), id(30));
    gadget_id(&g, 10, "Loser").await;
    gadget_id(&g, 20, "Winner").await;
    let x = widget_id(&g, 100, "X").await;
    let z = widget_id(&g, 101, "Z").await;
    let y = widget_id(&g, 102, "Y").await;
    let t1 = widget_id(&g, 103, "T1").await;
    let t2 = widget_id(&g, 104, "T2").await;
    for (n, q) in [(5, q_low), (15, q_mid), (16, q_dup), (30, q_high)] {
        assert_eq!(widget_id(&g, n, "Q").await, q);
    }
    let earlier = gadget_id(&g, 40, "Earlier loser").await;
    set_state(&g, earlier, "merged", Some(loser)).await;

    // moved, with id, source and anchor kept
    let incoming = raw_link(&g, x, loser, "about", "user", "t:100").await;
    let outgoing = raw_link(&g, loser, y, "about", "agent", "").await;
    let incoming_fk = raw_link(&g, x, loser, "about", "fk:parent", "").await;
    let sym_flip = raw_link(&g, loser, q_mid, "relates_to", "user", "").await; // (loser, q_mid) -> (q_mid, winner)
    let sym_keep = raw_link(&g, q_low, loser, "relates_to", "user", "").await; // (q_low, winner)
    let sym_high = raw_link(&g, loser, q_high, "relates_to", "system", "").await; // (winner, q_high)
    // dropped: duplicates and self-links
    let dup_a = raw_link(&g, z, loser, "attached", "user", "").await;
    let dup_b = raw_link(&g, z, winner, "attached", "user", "").await;
    let sym_dup_a = raw_link(&g, loser, q_dup, "relates_to", "user", "").await;
    let sym_dup_b = raw_link(&g, q_dup, winner, "relates_to", "user", "").await;
    let between = raw_link(&g, loser, winner, "about", "user", "").await;
    let between_back = raw_link(&g, winner, loser, "about", "system", "").await;
    let between_sym = raw_link(&g, loser, winner, "relates_to", "user", "").await;
    // deleted: the loser's outgoing derived links; the winner keeps its own
    let loser_fk = raw_link(&g, loser, t1, "about", "fk:owner", "").await;
    let winner_fk = raw_link(&g, winner, t2, "about", "fk:owner", "").await;
    let loser_mention = raw_link(&g, loser, y, "mentions", "mention:body", "t:5").await;
    let winner_mention = raw_link(&g, winner, y, "mentions", "mention:body", "").await;

    let (u1, u2, u3) = (
        user_id("alice").as_uuid(),
        user_id("bob").as_uuid(),
        user_id("carol").as_uuid(),
    );
    raw_user_mention(&g, loser, u1, "body").await;
    raw_user_mention(&g, loser, u2, "body").await;
    raw_user_mention(&g, loser, u3, "desc").await;
    raw_user_mention(&g, winner, u1, "body").await;
    raw_alias(&g, "ENG-5", loser, "imported").await;
    g.sink.take();

    let mut tx = gadgets_tx(&g, "alice").await;
    let outcome = g.graph.merge(&mut tx, loser, winner).await.unwrap();
    tx.commit().await.unwrap();

    let after = rows(&g).await;
    let ids: BTreeSet<Uuid> = after.iter().map(|r| r.id).collect();
    // moved links keep their ids, sources and anchors
    assert_eq!(endpoints(&after, incoming), Some((x, winner)));
    assert_eq!(endpoints(&after, outgoing), Some((winner, y)));
    assert_eq!(endpoints(&after, incoming_fk), Some((x, winner)));
    let find = |l: Uuid| after.iter().find(|r| r.id == l).unwrap();
    assert_eq!(find(incoming).anchor_key, "t:100");
    assert_eq!(find(incoming).source, "user");
    assert_eq!(find(outgoing).source, "agent");
    assert_eq!(find(incoming_fk).source, "fk:parent");
    // symmetric links are ordered from < to
    assert_eq!(endpoints(&after, sym_flip), Some((q_mid, winner)));
    assert_eq!(endpoints(&after, sym_keep), Some((q_low, winner)));
    assert_eq!(endpoints(&after, sym_high), Some((winner, q_high)));
    for r in &after {
        if r.kind == "relates_to" {
            assert!(r.from_id < r.to_id, "{r:?}");
        }
        assert_ne!(r.from_id, r.to_id);
        assert_ne!(r.from_id, loser, "nothing points from the loser: {r:?}");
        assert_ne!(r.to_id, loser, "nothing points to the loser: {r:?}");
    }
    // the winner's own link of a duplicate pair survives, the repointed one is dropped
    assert!(ids.contains(&dup_b) && !ids.contains(&dup_a));
    assert!(ids.contains(&sym_dup_b) && !ids.contains(&sym_dup_a));
    for gone in [between, between_back, between_sym] {
        assert!(!ids.contains(&gone));
    }
    // derived links: the loser's go, the winner keeps exactly its own `fk:owner` link
    assert!(!ids.contains(&loser_fk) && !ids.contains(&loser_mention));
    assert!(ids.contains(&winner_fk) && ids.contains(&winner_mention));
    let owner_links: Vec<_> = after.iter().filter(|r| r.source == "fk:owner").collect();
    assert_eq!(owner_links.len(), 1);
    assert_eq!((owner_links[0].from_id, owner_links[0].to_id), (winner, t2));
    assert_eq!(after.len(), 10, "{after:#?}");

    // events: LinkDeleted for every dropped and deleted link, then EntityMerged
    let events = g.sink.take();
    let (last, deleted) = events.split_last().unwrap();
    assert_eq!(*last, GraphEvent::EntityMerged { loser, winner });
    let deleted: BTreeSet<Uuid> = deleted
        .iter()
        .map(|e| match e {
            GraphEvent::LinkDeleted { link_id, .. } => *link_id,
            other => panic!("unexpected event {other:?}"),
        })
        .collect();
    let expected: BTreeSet<Uuid> = [
        dup_a,
        sym_dup_a,
        between,
        between_back,
        between_sym,
        loser_fk,
        loser_mention,
    ]
    .into();
    assert_eq!(deleted, expected);
    assert_eq!(
        (outcome.moved, outcome.dropped, outcome.deleted),
        (6, 5, 2),
        "{outcome:?}"
    );

    // user mentions and aliases moved, without duplicates
    assert_eq!(mentions_of(&g, loser).await, vec![]);
    assert_eq!(
        mentions_of(&g, winner).await,
        vec![
            (u1, "body".into()),
            (u2, "body".into()),
            (u3, "desc".into())
        ]
    );
    assert_eq!(
        aliases_of(&g, winner).await,
        vec![
            ("ENG-5".to_owned(), "imported".to_owned()),
            ("GD-1".to_owned(), "merged".to_owned()),
        ]
    );
    assert_eq!(aliases_of(&g, loser).await, vec![]);
    // the entity merged earlier now points at the winner
    assert_eq!(entity(&g, earlier).await.merged_into, Some(winner));
    // the loser
    let l = entity(&g, loser).await;
    assert_eq!(
        (
            l.state.as_str(),
            l.title.as_str(),
            l.chip_state,
            l.merged_into
        ),
        ("merged", "", None, Some(winner))
    );
    let w = entity(&g, winner).await;
    assert_eq!((w.state.as_str(), w.title.as_str()), ("active", "Winner"));
    let _ = (GD, y);
}

#[tokio::test]
async fn the_merge_alias_is_the_losers_key() {
    let g = graph_db().await;
    let (a, ka) = gadget(&g, "A").await;
    let (b, kb) = gadget(&g, "B").await;
    // `archived` winners and `deleted` losers are allowed
    set_state(&g, b, "archived", None).await;
    set_state(&g, a, "deleted", None).await;
    let mut tx = gadgets_tx(&g, "alice").await;
    let out = g.graph.merge(&mut tx, a, b).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!((out.moved, out.dropped, out.deleted), (0, 0, 0));
    assert_eq!(
        aliases_of(&g, b).await,
        vec![(ka.to_string(), "merged".to_owned())]
    );
    let _: HumanKey = kb;
}

#[tokio::test]
async fn merge_validates_before_it_changes_anything() {
    let g = graph_db().await;
    let (a, _) = gadget(&g, "A").await;
    let (b, _) = gadget(&g, "B").await;
    let (c, _) = gadget(&g, "C").await;
    let account = external(&g, "acct_1").await;
    let (w1, _) = widget(&g, "W1").await;
    let (w2, _) = widget(&g, "W2").await;
    raw_link(&g, a, w1, "about", "user", "").await;
    let before = link_tuples(&g).await;

    macro_rules! merge_err {
        ($schema:ident, $l:expr, $w:expr) => {{
            let mut tx = $schema(&g, "alice").await;
            g.graph.merge(&mut tx, $l, $w).await.unwrap_err()
        }};
    }
    // into itself
    let err = merge_err!(gadgets_tx, a, a);
    assert!(matches!(err, GraphError::Invalid(_)), "{err}");
    // across entity types
    let err = merge_err!(gadgets_tx, a, account);
    assert!(matches!(err, GraphError::Invalid(_)), "{err}");
    // unknown ids
    let err = merge_err!(gadgets_tx, a, Uuid::now_v7());
    assert!(matches!(err, GraphError::NotFound), "{err}");
    let err = merge_err!(gadgets_tx, Uuid::now_v7(), a);
    assert!(matches!(err, GraphError::NotFound), "{err}");
    // another module's entities, on either side
    let err = merge_err!(gadgets_tx, w1, w2);
    assert!(matches!(err, GraphError::NotOwner { .. }), "{err}");
    let err = merge_err!(widgets_tx, a, b);
    assert!(matches!(err, GraphError::NotOwner { .. }), "{err}");
    let err = merge_err!(gadgets_tx, a, w1);
    assert!(matches!(err, GraphError::NotOwner { .. }), "{err}");
    // states: the winner must be active or archived, the loser active, archived or deleted
    for state in ["deleted", "merged", "erased", "purged"] {
        set_state(&g, c, state, (state == "merged").then_some(b)).await;
        let err = merge_err!(gadgets_tx, a, c);
        assert!(
            matches!(err, GraphError::InvalidState(_)),
            "winner {state}: {err}"
        );
        if state != "deleted" {
            let err = merge_err!(gadgets_tx, c, a);
            assert!(
                matches!(err, GraphError::InvalidState(_)),
                "loser {state}: {err}"
            );
            assert_eq!(err.error_code(), ErrorCode::Conflict);
        }
    }
    assert_eq!(link_tuples(&g).await, before);
    assert_eq!(state_of(&g, a).await, "active");
}

#[tokio::test]
async fn a_loser_with_child_entities_cannot_be_merged() {
    let g = graph_db().await;
    let (a, _) = widget(&g, "A").await;
    let (b, _) = widget(&g, "B").await;
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph
        .register_child(
            &mut tx,
            NewChild {
                id: Uuid::now_v7(),
                parent: a,
                kind: "part".into(),
                title: "Part".into(),
                chip_state: None,
                acl: wrapt_graph::Acl::org(),
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = widgets_tx(&g, "alice").await;
    let err = g.graph.merge(&mut tx, a, b).await.unwrap_err();
    assert!(
        matches!(err, GraphError::MergeHasChildren(x) if x == a),
        "{err}"
    );
    assert_eq!(err.error_code(), ErrorCode::Conflict);
    drop(tx);
    // the winner may have children
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph.merge(&mut tx, b, a).await.unwrap();
}

#[tokio::test]
async fn erasing_c_after_merges_a_to_b_to_c_leaves_no_title_and_no_alias_for_c() {
    let g = graph_db().await;
    let (a, _) = gadget(&g, "Title of A").await;
    let (b, _) = gadget(&g, "Title of B").await;
    let (c, _) = gadget(&g, "Title of C").await;
    for (loser, winner) in [(a, b), (b, c)] {
        let mut tx = gadgets_tx(&g, "alice").await;
        g.graph.merge(&mut tx, loser, winner).await.unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(
        entity(&g, a).await.merged_into,
        Some(c),
        "one hop to resolve"
    );
    assert_eq!(aliases_of(&g, c).await.len(), 2);
    let mut tx = gadgets_tx(&g, "alice").await;
    g.graph.erase(&mut tx, c).await.unwrap();
    tx.commit().await.unwrap();
    for e in [a, b, c] {
        assert_eq!(entity(&g, e).await.title, "", "{e}");
    }
    assert_eq!(aliases_of(&g, c).await, vec![]);
    assert_eq!(state_of(&g, c).await, "erased");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_concurrent_opposite_merges_end_with_one_success() {
    let g = graph_db().await;
    let (a, _) = gadget(&g, "A").await;
    let (b, _) = gadget(&g, "B").await;
    let mut tx1 = gadgets_tx(&g, "alice").await;
    g.graph.merge(&mut tx1, a, b).await.unwrap();
    let mut tx2 = gadgets_tx(&g, "bob").await;
    let graph = clone_graph(&g);
    let second = tokio::spawn(async move {
        let r = graph.merge(&mut tx2, b, a).await;
        if r.is_ok() {
            tx2.commit().await.unwrap();
        }
        r
    });
    wait_for_lock_waiter(g.test.admin()).await;
    assert!(
        !second.is_finished(),
        "the second merge must wait for the rows"
    );
    tx1.commit().await.unwrap();
    let err = second.await.unwrap().unwrap_err();
    assert!(matches!(err, GraphError::InvalidState(_)), "{err}");
    assert_eq!(state_of(&g, a).await, "merged");
    assert_eq!(state_of(&g, b).await, "active");
}

#[tokio::test]
async fn aliases_are_imported_keys_of_unregistered_prefixes() {
    let g = graph_db().await;
    let (a, _) = gadget(&g, "A").await;
    let alias = |s: &str| s.parse::<HumanKey>().unwrap();

    let mut tx = gadgets_tx(&g, "alice").await;
    g.graph
        .add_alias(&mut tx, alias("ENG-123"), a, AliasReason::Imported)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        aliases_of(&g, a).await,
        vec![("ENG-123".to_owned(), "imported".to_owned())]
    );

    // a registered prefix would shadow a real key
    let mut tx = gadgets_tx(&g, "alice").await;
    let err = g
        .graph
        .add_alias(&mut tx, alias("WG-9"), a, AliasReason::Imported)
        .await
        .unwrap_err();
    assert_eq!(err.error_code(), ErrorCode::Conflict, "{err}");
    drop(tx);
    // a duplicate alias
    let mut tx = gadgets_tx(&g, "alice").await;
    let err = g
        .graph
        .add_alias(&mut tx, alias("ENG-123"), a, AliasReason::Imported)
        .await
        .unwrap_err();
    assert_eq!(err.error_code(), ErrorCode::Conflict, "{err}");
    drop(tx);
    // owner, existence and state
    let (w, _) = widget(&g, "W").await;
    let mut tx = gadgets_tx(&g, "alice").await;
    let err = g
        .graph
        .add_alias(&mut tx, alias("ENG-1"), w, AliasReason::Imported)
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::NotOwner { .. }), "{err}");
    let err = g
        .graph
        .add_alias(
            &mut tx,
            alias("ENG-1"),
            Uuid::now_v7(),
            AliasReason::Imported,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::NotFound), "{err}");
    drop(tx);
    for state in ["erased", "purged"] {
        set_state(&g, a, state, None).await;
        let mut tx = gadgets_tx(&g, "alice").await;
        let err = g
            .graph
            .add_alias(&mut tx, alias("ENG-2"), a, AliasReason::Imported)
            .await
            .unwrap_err();
        assert!(matches!(err, GraphError::InvalidState(_)), "{state}: {err}");
    }
}
