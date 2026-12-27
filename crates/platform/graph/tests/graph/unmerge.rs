//! `Graph::merge_recorded` and `Graph::unmerge` (ADR-0008 as amended by ADR-0126, "Undo").
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;

use sqlx::{FromRow, query, query_as};
use support::write::{
    gadget_with, link_tuples, new_gadget, new_widget, raw_alias, raw_link, raw_user_mention,
    widget_with,
};
use support::{GraphDb, gadgets_tx, graph_db, user_id};
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_graph::{
    GraphError, GraphEvent, MergeRecorded, MergeTrail, NewEntity, Unmerge, UnmergeOutcome,
};

const fn id(n: u128) -> Uuid {
    Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0000 + n)
}

fn future() -> Timestamp {
    "2099-01-01T00:00:00Z".parse().unwrap()
}

fn past() -> Timestamp {
    "2020-01-01T00:00:00Z".parse().unwrap()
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

#[derive(Debug, PartialEq, FromRow)]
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

async fn ends(g: &GraphDb, link: Uuid) -> Option<(Uuid, Uuid)> {
    query_as("SELECT from_id, to_id FROM graph.link WHERE id = $1")
        .bind(link)
        .fetch_optional(g.test.admin())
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

async fn merge(g: &GraphDb, loser: Uuid, winner: Uuid) -> MergeRecorded {
    let mut tx = gadgets_tx(g, "alice").await;
    let rec = g
        .graph
        .merge_recorded(&mut tx, loser, winner)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    rec
}

async fn unmerge_at(
    g: &GraphDb,
    loser: Uuid,
    winner: Uuid,
    trail: &MergeTrail,
    undo_until: Timestamp,
) -> Result<UnmergeOutcome, GraphError> {
    let mut tx = gadgets_tx(g, "alice").await;
    let out = g
        .graph
        .unmerge(
            &mut tx,
            &Unmerge {
                loser,
                winner,
                trail,
                undo_until,
            },
        )
        .await?;
    tx.commit().await.unwrap();
    Ok(out)
}

/// The links of the first merge scenario.
struct Scene {
    loser: Uuid,
    winner: Uuid,
    incoming: Uuid,
    outgoing: Uuid,
    incoming_fk: Uuid,
    sym_flip: Uuid,
    sym_keep: Uuid,
    dup_a: Uuid,
    dup_b: Uuid,
    between: Uuid,
    loser_fk: Uuid,
    loser_mention: Uuid,
    winner_own: Uuid,
    x: Uuid,
    y: Uuid,
    t1: Uuid,
    q_mid: Uuid,
    q_low: Uuid,
}

async fn scene(g: &GraphDb) -> Scene {
    // q_low < loser < q_mid < winner, so a symmetric link needs re-ordering
    let (q_low, loser, q_mid, winner) = (id(5), id(10), id(15), id(20));
    gadget_id(g, 5, "Q low").await;
    gadget_id(g, 10, "Loser").await;
    gadget_id(g, 15, "Q mid").await;
    gadget_id(g, 20, "Winner").await;
    let x = widget_id(g, 100, "X").await;
    let y = widget_id(g, 102, "Y").await;
    let z = widget_id(g, 101, "Z").await;
    let t1 = widget_id(g, 103, "T1").await;
    query("UPDATE graph.entity SET chip_state = 'open' WHERE id = $1")
        .bind(loser)
        .execute(g.test.admin())
        .await
        .unwrap();
    let s = Scene {
        loser,
        winner,
        incoming: raw_link(g, x, loser, "about", "user", "t:100").await,
        outgoing: raw_link(g, loser, y, "about", "agent", "").await,
        incoming_fk: raw_link(g, x, loser, "about", "fk:parent", "").await,
        sym_flip: raw_link(g, loser, q_mid, "relates_to", "user", "").await,
        sym_keep: raw_link(g, q_low, loser, "relates_to", "user", "").await,
        dup_a: raw_link(g, z, loser, "attached", "user", "").await,
        dup_b: raw_link(g, z, winner, "attached", "user", "").await,
        between: raw_link(g, loser, winner, "about", "user", "").await,
        loser_fk: raw_link(g, loser, t1, "about", "fk:owner", "").await,
        loser_mention: raw_link(g, loser, y, "mentions", "mention:body", "t:5").await,
        winner_own: raw_link(g, winner, y, "about", "user", "").await,
        x,
        y,
        t1,
        q_mid,
        q_low,
    };
    raw_alias(g, "ENG-5", loser, "imported").await;
    s
}

#[tokio::test]
async fn unmerge_returns_listed_links_and_alias() {
    let g = graph_db().await;
    let s = scene(&g).await;
    let rec = merge(&g, s.loser, s.winner).await;
    assert_eq!(ends(&g, s.sym_flip).await, Some((s.q_mid, s.winner)));

    let out = unmerge_at(&g, s.loser, s.winner, &rec.trail, future())
        .await
        .unwrap();

    for (link, from, to) in [
        (s.incoming, s.x, s.loser),
        (s.outgoing, s.loser, s.y),
        (s.incoming_fk, s.x, s.loser),
        (s.sym_flip, s.loser, s.q_mid),
        (s.sym_keep, s.q_low, s.loser),
    ] {
        assert_eq!(ends(&g, link).await, Some((from, to)), "{link}");
        assert!(out.restored_links.contains(&link));
    }
    assert_eq!(ends(&g, s.winner_own).await, Some((s.winner, s.y)));
    assert_eq!(ends(&g, s.dup_b).await.unwrap().1, s.winner);
    assert!(out.kept_links.is_empty(), "{out:?}");
    // the merged alias is gone, the imported one is back
    assert!(out.merged_alias_removed);
    assert_eq!(out.aliases, vec!["ENG-5".to_owned()]);
    assert_eq!(
        aliases_of(&g, s.loser).await,
        vec![("ENG-5".to_owned(), "imported".to_owned())]
    );
    assert_eq!(aliases_of(&g, s.winner).await, vec![]);
    assert_eq!(
        entity(&g, s.loser).await,
        Entity {
            state: "active".into(),
            title: "Loser".into(),
            chip_state: Some("open".into()),
            merged_into: None
        }
    );
    let w = entity(&g, s.winner).await;
    assert_eq!((w.state.as_str(), w.title.as_str()), ("active", "Winner"));
}

#[tokio::test]
async fn unmerge_refused_after_later_merge() {
    let g = graph_db().await;
    let a = gadget_id(&g, 1, "A").await;
    let b = gadget_id(&g, 2, "B").await;
    let c = gadget_id(&g, 3, "C").await;
    let w = widget_id(&g, 100, "W").await;
    raw_link(&g, a, w, "about", "user", "").await;
    let rec = merge(&g, a, b).await;
    merge(&g, b, c).await;
    let before = link_tuples(&g).await;
    let (ea, eb) = (entity(&g, a).await, entity(&g, b).await);

    let err = unmerge_at(&g, a, b, &rec.trail, future())
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::UnmergeConflict(_)), "{err}");
    assert_eq!(link_tuples(&g).await, before);
    assert_eq!(entity(&g, a).await, ea);
    assert_eq!(entity(&g, b).await, eb);
}

#[tokio::test]
async fn unmerge_refused_after_window() {
    let g = graph_db().await;
    let s = scene(&g).await;
    let rec = merge(&g, s.loser, s.winner).await;
    let before = link_tuples(&g).await;
    let state = entity(&g, s.loser).await;

    let err = unmerge_at(&g, s.loser, s.winner, &rec.trail, past())
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::UnmergeWindowClosed), "{err}");
    assert_eq!(link_tuples(&g).await, before);
    assert_eq!(entity(&g, s.loser).await, state);
}

#[tokio::test]
async fn unmerge_recreates_dropped_and_deleted_links() {
    let g = graph_db().await;
    let s = scene(&g).await;
    let rec = merge(&g, s.loser, s.winner).await;
    for gone in [s.dup_a, s.between, s.loser_fk, s.loser_mention] {
        assert_eq!(ends(&g, gone).await, None);
    }
    let out = unmerge_at(&g, s.loser, s.winner, &rec.trail, future())
        .await
        .unwrap();
    assert_eq!(
        out.recreated_links.iter().copied().collect::<BTreeSet<_>>(),
        [s.dup_a, s.between, s.loser_fk, s.loser_mention].into()
    );
    assert_eq!(ends(&g, s.dup_a).await, Some((id(101), s.loser)));
    assert_eq!(ends(&g, s.between).await, Some((s.loser, s.winner)));
    assert_eq!(ends(&g, s.loser_fk).await, Some((s.loser, s.t1)));
    assert_eq!(ends(&g, s.loser_mention).await, Some((s.loser, s.y)));
    let (anchor_key, source): (String, String) =
        query_as("SELECT anchor_key, source FROM graph.link WHERE id = $1")
            .bind(s.loser_mention)
            .fetch_one(g.test.admin())
            .await
            .unwrap();
    assert_eq!(
        (anchor_key.as_str(), source.as_str()),
        ("t:5", "mention:body")
    );
    // the whole graph is the one before the merge
    assert_eq!(ends(&g, s.dup_b).await, Some((id(101), s.winner)));
}

#[tokio::test]
async fn unmerge_keeps_a_link_changed_after_the_merge() {
    let g = graph_db().await;
    let s = scene(&g).await;
    let rec = merge(&g, s.loser, s.winner).await;
    // deleted after the merge
    query("DELETE FROM graph.link WHERE id = $1")
        .bind(s.incoming)
        .execute(g.test.admin())
        .await
        .unwrap();
    // re-pointed elsewhere after the merge
    let elsewhere = widget_id(&g, 110, "Elsewhere").await;
    query("UPDATE graph.link SET to_id = $2 WHERE id = $1")
        .bind(s.outgoing)
        .bind(elsewhere)
        .execute(g.test.admin())
        .await
        .unwrap();
    // the unique key of a dropped link was taken after the merge
    let taken = raw_link(&g, s.loser, s.t1, "about", "fk:owner", "").await;

    let out = unmerge_at(&g, s.loser, s.winner, &rec.trail, future())
        .await
        .unwrap();
    for kept in [s.incoming, s.outgoing, s.loser_fk] {
        assert!(out.kept_links.contains(&kept), "{kept}: {out:?}");
    }
    assert_eq!(ends(&g, s.incoming).await, None);
    assert_eq!(ends(&g, s.outgoing).await, Some((s.winner, elsewhere)));
    assert_eq!(ends(&g, s.loser_fk).await, None);
    assert_eq!(ends(&g, taken).await, Some((s.loser, s.t1)));
    // the others still came back
    assert!(out.restored_links.contains(&s.sym_keep));
    assert!(out.recreated_links.contains(&s.dup_a));
    assert!(!out.restored_links.contains(&s.incoming));
}

#[tokio::test]
async fn unmerge_restores_redirected_tombstones() {
    let g = graph_db().await;
    let a = gadget_id(&g, 1, "A").await;
    let b = gadget_id(&g, 2, "B").await;
    let c = gadget_id(&g, 3, "C").await;
    merge(&g, a, b).await;
    let rec = merge(&g, b, c).await;
    assert_eq!(entity(&g, a).await.merged_into, Some(c));
    // undo of B -> C needs C to be live and B merged into it
    unmerge_at(&g, b, c, &rec.trail, future()).await.unwrap();
    assert_eq!(entity(&g, a).await.merged_into, Some(b));
    assert_eq!(entity(&g, b).await.state, "active");
    assert_eq!(entity(&g, b).await.merged_into, None);
}

#[tokio::test]
async fn unmerge_moves_user_mentions_back() {
    let g = graph_db().await;
    let a = gadget_id(&g, 1, "A").await;
    let b = gadget_id(&g, 2, "B").await;
    let (u1, u2) = (user_id("alice").as_uuid(), user_id("bob").as_uuid());
    raw_user_mention(&g, a, u1, "body").await;
    raw_user_mention(&g, a, u2, "body").await;
    raw_user_mention(&g, b, u1, "body").await; // already on the winner: the copy is skipped
    let rec = merge(&g, a, b).await;
    assert_eq!(mentions_of(&g, a).await, vec![]);

    unmerge_at(&g, a, b, &rec.trail, future()).await.unwrap();
    let mut both = vec![(u1, "body".to_owned()), (u2, "body".to_owned())];
    both.sort();
    assert_eq!(mentions_of(&g, a).await, both);
    // the winner keeps only what it had itself
    assert_eq!(mentions_of(&g, b).await, vec![(u1, "body".to_owned())]);
}

#[tokio::test]
async fn merge_recorded_trail_round_trips_through_json() {
    let g = graph_db().await;
    let s = scene(&g).await;
    let rec = merge(&g, s.loser, s.winner).await;
    assert_eq!(rec.trail.removed_links.len(), 4);
    assert_eq!(rec.trail.repointed.len(), 5);
    assert_eq!(rec.trail.loser_title, "Loser");
    let json = serde_json::to_value(&rec.trail).unwrap();
    let back: MergeTrail = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(back, rec.trail);
    assert_eq!(serde_json::to_value(&back).unwrap(), json);
    // a trail read back from JSON undoes the merge
    unmerge_at(&g, s.loser, s.winner, &back, future())
        .await
        .unwrap();
    assert_eq!(entity(&g, s.loser).await.state, "active");
}

#[tokio::test]
async fn unmerge_emits_events() {
    let g = graph_db().await;
    let s = scene(&g).await;
    let rec = merge(&g, s.loser, s.winner).await;
    g.sink.take();
    unmerge_at(&g, s.loser, s.winner, &rec.trail, future())
        .await
        .unwrap();
    let events = g.sink.take();
    let (last, created) = events.split_last().unwrap();
    assert_eq!(
        *last,
        GraphEvent::EntityUnmerged {
            loser: s.loser,
            winner: s.winner
        }
    );
    let created: BTreeSet<Uuid> = created
        .iter()
        .map(|e| match e {
            GraphEvent::LinkCreated { link_id, .. } => *link_id,
            other => panic!("unexpected event {other:?}"),
        })
        .collect();
    assert_eq!(
        created,
        [s.dup_a, s.between, s.loser_fk, s.loser_mention].into()
    );
}

#[tokio::test]
async fn merge_recorded_matches_merge() {
    let g = graph_db().await;
    let s = scene(&g).await;
    g.sink.take();
    let rec = merge(&g, s.loser, s.winner).await;
    assert_eq!(
        (rec.outcome.moved, rec.outcome.dropped, rec.outcome.deleted),
        (5, 2, 2)
    );
    let events = g.sink.take();
    assert_eq!(events.len(), 5, "{events:?}");
    assert!(matches!(events[4], GraphEvent::EntityMerged { .. }));
}
