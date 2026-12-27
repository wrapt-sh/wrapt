//! `update_entity` (plan T8, first two bullets). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use rstest::rstest;
use sqlx::{FromRow, query_as};
use support::write::{
    gadget, link_count, new_widget, raw_alias, raw_link, raw_user_mention, restricted, set_state,
    state_of, widget, widget_with,
};
use support::{gadgets_tx, graph_db, user_id, widgets_tx};
use uuid::Uuid;
use wrapt_core::principal::DataClass;
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_db::Tx;
use wrapt_graph::{Acl, EntityMetaPatch, Graph, GraphError, GraphEvent, NewEntity};

#[derive(Debug, PartialEq, Eq, FromRow)]
struct Meta {
    title: String,
    chip_state: Option<String>,
    visibility: String,
    acl_principals: Vec<Uuid>,
    data_class: Option<String>,
    touched: bool,
}

async fn meta(g: &support::GraphDb, id: Uuid) -> Meta {
    query_as(
        "SELECT title, chip_state, visibility, acl_principals, data_class, \
         updated_at > created_at AS touched FROM graph.entity WHERE id = $1",
    )
    .bind(id)
    .fetch_one(g.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn title_and_chip_state_change_without_an_event() {
    let g = graph_db().await;
    let (id, _) = widget_with(
        &g,
        NewEntity {
            chip_state: Some("open".into()),
            ..new_widget("Old")
        },
    )
    .await;
    g.sink.take();
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph
        .update_entity(
            &mut tx,
            id,
            EntityMetaPatch {
                title: Some("  New title ".into()),
                chip_state: Some(Some("done".into())),
                acl: None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let m = meta(&g, id).await;
    assert_eq!(m.title, "New title");
    assert_eq!(m.chip_state.as_deref(), Some("done"));
    assert!(m.touched, "updated_at is bumped");
    assert_eq!(g.sink.take(), vec![]);

    // a patch with nothing in it changes nothing; `Some(None)` clears the chip state
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph
        .update_entity(&mut tx, id, EntityMetaPatch::default())
        .await
        .unwrap();
    g.graph
        .update_entity(
            &mut tx,
            id,
            EntityMetaPatch {
                chip_state: Some(None),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let m = meta(&g, id).await;
    assert_eq!((m.title.as_str(), m.chip_state), ("New title", None));
    assert_eq!(g.sink.take(), vec![]);
}

#[tokio::test]
async fn an_acl_change_emits_one_event_and_a_repeat_emits_none() {
    let g = graph_db().await;
    let (id, _) = widget(&g, "Doc").await;
    let (alice, bob) = (Uuid::from_u128(1), Uuid::from_u128(2));
    g.sink.take();

    let acl = restricted(&[bob, alice], Some(DataClass::CrmPii));
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph
        .update_entity(
            &mut tx,
            id,
            EntityMetaPatch {
                acl: Some(acl.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        g.sink.take(),
        vec![GraphEvent::EntityAclChanged { entity_id: id }]
    );
    let m = meta(&g, id).await;
    assert_eq!(m.visibility, "restricted");
    assert_eq!(m.acl_principals, vec![alice, bob]);
    assert_eq!(m.data_class.as_deref(), Some("crm.pii"));

    // the same ACL again, principals in another order and with a duplicate: no event
    let again = Acl {
        principals: vec![alice, bob, alice],
        ..acl
    };
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph
        .update_entity(
            &mut tx,
            id,
            EntityMetaPatch {
                acl: Some(again),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(g.sink.take(), vec![]);

    // each of the three ACL columns alone counts as a change
    for acl in [
        Acl {
            principals: vec![alice],
            ..restricted(&[], Some(DataClass::CrmPii))
        },
        restricted(&[alice, bob], None),
        Acl {
            data_class: Some(DataClass::CrmPii),
            ..Acl::org()
        },
    ] {
        let mut tx = widgets_tx(&g, "alice").await;
        g.graph
            .update_entity(
                &mut tx,
                id,
                EntityMetaPatch {
                    acl: Some(acl),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(g.sink.take().len(), 1);
    }
}

#[rstest]
#[case("merged")]
#[case("erased")]
#[case("purged")]
#[tokio::test]
async fn merged_erased_and_purged_rows_are_refused(#[case] state: &str) {
    let g = graph_db().await;
    let (id, _) = widget(&g, "Doc").await;
    let (other, _) = widget(&g, "Other").await;
    set_state(&g, id, state, (state == "merged").then_some(other)).await;
    let mut tx = widgets_tx(&g, "alice").await;
    let err = g
        .graph
        .update_entity(
            &mut tx,
            id,
            EntityMetaPatch {
                title: Some("x".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::InvalidState(_)), "{err}");
    assert_eq!(err.error_code(), ErrorCode::Conflict);
}

#[rstest]
#[case("active")]
#[case("archived")]
#[case("deleted")]
#[tokio::test]
async fn live_archived_and_deleted_rows_can_be_updated(#[case] state: &str) {
    let g = graph_db().await;
    let (id, _) = widget(&g, "Doc").await;
    set_state(&g, id, state, None).await;
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph
        .update_entity(
            &mut tx,
            id,
            EntityMetaPatch {
                title: Some("Renamed".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(meta(&g, id).await.title, "Renamed");
}

#[tokio::test]
async fn only_the_owning_module_can_update_and_unknown_ids_are_not_found() {
    let g = graph_db().await;
    let (id, _) = widget(&g, "Doc").await;
    let patch = || EntityMetaPatch {
        title: Some("Mine".into()),
        ..Default::default()
    };
    let mut tx = gadgets_tx(&g, "alice").await;
    let err = g
        .graph
        .update_entity(&mut tx, id, patch())
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::NotOwner { .. }), "{err}");
    drop(tx);
    let mut tx = widgets_tx(&g, "alice").await;
    let err = g
        .graph
        .update_entity(&mut tx, Uuid::now_v7(), patch())
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::NotFound), "{err}");
    drop(tx);
    assert_eq!(meta(&g, id).await.title, "Doc");
    let (gd, _) = gadget(&g, "Gadget").await;
    let mut tx = gadgets_tx(&g, "alice").await;
    g.graph.update_entity(&mut tx, gd, patch()).await.unwrap();
}

#[tokio::test]
async fn invalid_patches_change_nothing() {
    let g = graph_db().await;
    let (id, _) = widget(&g, "Doc").await;
    let mut tx = widgets_tx(&g, "alice").await;
    for patch in [
        EntityMetaPatch {
            title: Some("  ".into()),
            ..Default::default()
        },
        EntityMetaPatch {
            title: Some("x".repeat(501)),
            ..Default::default()
        },
        EntityMetaPatch {
            chip_state: Some(Some("Not Valid".into())),
            ..Default::default()
        },
    ] {
        let err = g.graph.update_entity(&mut tx, id, patch).await.unwrap_err();
        assert!(matches!(err, GraphError::Invalid(_)), "{err}");
    }
    assert_eq!(meta(&g, id).await.title, "Doc");
}

// ---- lifecycle (plan T8) ------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Archive,
    Delete,
    Restore,
    Purge,
    Erase,
}

async fn run(op: Op, graph: &Graph, tx: &mut Tx, id: Uuid) -> Result<(), GraphError> {
    match op {
        Op::Archive => graph.archive(tx, id).await,
        Op::Delete => graph.delete(tx, id).await,
        Op::Restore => graph.restore(tx, id).await,
        Op::Purge => graph.purge(tx, id).await,
        Op::Erase => graph.erase(tx, id).await,
    }
}

/// Runs `op` on a widget put into `from` in its own committed transaction.
async fn apply(
    g: &support::GraphDb,
    op: Op,
    id: Uuid,
    from: &str,
    other: Uuid,
) -> Result<(), GraphError> {
    set_state(g, id, from, (from == "merged").then_some(other)).await;
    let mut tx = widgets_tx(g, "alice").await;
    let r = run(op, &g.graph, &mut tx, id).await;
    if r.is_ok() {
        tx.commit().await.unwrap();
    }
    r
}

#[rstest]
#[case(Op::Archive, "active", Some("archived"))]
#[case(Op::Archive, "archived", None)]
#[case(Op::Archive, "deleted", None)]
#[case(Op::Archive, "merged", None)]
#[case(Op::Archive, "erased", None)]
#[case(Op::Archive, "purged", None)]
#[case(Op::Delete, "active", Some("deleted"))]
#[case(Op::Delete, "archived", Some("deleted"))]
#[case(Op::Delete, "deleted", None)]
#[case(Op::Delete, "merged", None)]
#[case(Op::Delete, "erased", None)]
#[case(Op::Delete, "purged", None)]
#[case(Op::Restore, "active", None)]
#[case(Op::Restore, "archived", Some("active"))]
#[case(Op::Restore, "deleted", Some("active"))]
#[case(Op::Restore, "merged", None)]
#[case(Op::Restore, "erased", None)]
#[case(Op::Restore, "purged", None)]
#[case(Op::Purge, "active", None)]
#[case(Op::Purge, "archived", None)]
#[case(Op::Purge, "deleted", Some("purged"))]
#[case(Op::Purge, "merged", None)]
#[case(Op::Purge, "erased", None)]
#[case(Op::Purge, "purged", None)]
#[case(Op::Erase, "active", Some("erased"))]
#[case(Op::Erase, "archived", Some("erased"))]
#[case(Op::Erase, "deleted", Some("erased"))]
#[case(Op::Erase, "merged", Some("erased"))]
#[case(Op::Erase, "erased", None)]
#[case(Op::Erase, "purged", None)]
#[tokio::test]
async fn lifecycle_transitions_follow_the_table(
    #[case] op: Op,
    #[case] from: &str,
    #[case] to: Option<&str>,
) {
    let g = graph_db().await;
    let (id, _) = widget(&g, "Doc").await;
    let (other, _) = widget(&g, "Other").await;
    let result = apply(&g, op, id, from, other).await;
    match to {
        Some(to) => {
            result.unwrap();
            assert_eq!(state_of(&g, id).await, to);
        }
        None => {
            let err = result.unwrap_err();
            assert!(matches!(err, GraphError::InvalidState(_)), "{err}");
            assert_eq!(err.error_code(), ErrorCode::Conflict);
            assert_eq!(
                state_of(&g, id).await,
                from,
                "a refused transition changes nothing"
            );
        }
    }
}

#[tokio::test]
async fn archive_delete_and_restore_keep_links_title_and_emit_nothing() {
    let g = graph_db().await;
    let (a, _) = widget(&g, "Keep me").await;
    let (b, _) = widget(&g, "Peer").await;
    raw_link(&g, a, b, "about", "user", "").await;
    g.sink.take();
    for op in [Op::Archive, Op::Delete, Op::Restore] {
        let mut tx = widgets_tx(&g, "alice").await;
        run(op, &g.graph, &mut tx, a).await.unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(link_count(&g).await, 1);
    let m = meta(&g, a).await;
    assert_eq!(m.title, "Keep me");
    assert!(m.touched);
    assert_eq!(g.sink.take(), vec![]);
}

#[derive(Debug, FromRow)]
struct LifeRow {
    state: String,
    title: String,
    chip_state: Option<String>,
    merged_into: Option<Uuid>,
    visibility: String,
    acl_principals: Vec<Uuid>,
    data_class: Option<String>,
}

async fn life(g: &support::GraphDb, id: Uuid) -> LifeRow {
    query_as(
        "SELECT state, title, chip_state, merged_into, visibility, acl_principals, data_class \
         FROM graph.entity WHERE id = $1",
    )
    .bind(id)
    .fetch_one(g.test.admin())
    .await
    .unwrap()
}

async fn count(g: &support::GraphDb, sql: &'static str, id: Uuid) -> i64 {
    sqlx::query_scalar(sql)
        .bind(id)
        .fetch_one(g.test.admin())
        .await
        .unwrap()
}

/// A widget `w` with an incoming link, an outgoing link, a derived link, a user mention and an
/// alias, restricted to a principal and a data class.
async fn busy_widget(g: &support::GraphDb) -> (Uuid, Uuid, Vec<Uuid>) {
    let (w, _) = widget_with(
        g,
        NewEntity {
            chip_state: Some("open".into()),
            acl: restricted(&[Uuid::from_u128(9)], Some(DataClass::CrmPii)),
            ..new_widget("Personal title")
        },
    )
    .await;
    let (peer, _) = widget(g, "Peer").await;
    let l1 = raw_link(g, peer, w, "about", "user", "").await;
    let l2 = raw_link(g, w, peer, "about", "agent", "").await;
    let l3 = raw_link(g, w, peer, "mentions", "mention:body", "t:5").await;
    raw_user_mention(g, w, user_id("alice").as_uuid(), "body").await;
    raw_alias(g, "ENG-7", w, "imported").await;
    g.sink.take();
    (w, peer, vec![l1, l2, l3])
}

fn deleted_ids(events: &[GraphEvent]) -> Vec<Uuid> {
    let mut ids: Vec<Uuid> = events
        .iter()
        .filter_map(|e| match e {
            GraphEvent::LinkDeleted { link_id, .. } => Some(*link_id),
            GraphEvent::EntityPurged { .. } => None,
            other => panic!("unexpected event {other:?}"),
        })
        .collect();
    ids.sort_unstable();
    ids
}

#[tokio::test]
async fn purge_clears_the_tombstone_and_deletes_links_and_user_mentions() {
    let g = graph_db().await;
    let (w, peer, mut links) = busy_widget(&g).await;
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph.delete(&mut tx, w).await.unwrap();
    g.graph.purge(&mut tx, w).await.unwrap();
    tx.commit().await.unwrap();

    let r = life(&g, w).await;
    assert_eq!(
        (r.state.as_str(), r.title.as_str(), r.chip_state),
        ("purged", "", None)
    );
    // the ACL and the alias stay; links and user mentions are gone
    assert_eq!(r.visibility, "restricted");
    assert_eq!(r.acl_principals, vec![Uuid::from_u128(9)]);
    assert_eq!(r.data_class.as_deref(), Some("crm.pii"));
    assert_eq!(
        count(
            &g,
            "SELECT count(*) FROM graph.alias WHERE entity_id = $1",
            w
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &g,
            "SELECT count(*) FROM graph.user_mention WHERE entity_id = $1",
            w
        )
        .await,
        0
    );
    assert_eq!(link_count(&g).await, 0);
    links.sort_unstable();
    let events = g.sink.take();
    assert_eq!(deleted_ids(&events), links);
    // the purge ends with exactly one `EntityPurged`
    let purged: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, GraphEvent::EntityPurged { entity_id } if *entity_id == w))
        .collect();
    assert_eq!(purged.len(), 1);
    assert!(matches!(
        events.last(),
        Some(GraphEvent::EntityPurged { .. })
    ));
    assert_eq!(state_of(&g, peer).await, "active");

    // a purged row cannot be updated, restored or deleted again
    let mut tx = widgets_tx(&g, "alice").await;
    let err = g
        .graph
        .update_entity(
            &mut tx,
            w,
            EntityMetaPatch {
                title: Some("x".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::InvalidState(_)), "{err}");
    assert!(g.graph.restore(&mut tx, w).await.is_err());
}

#[rstest]
#[case("active")]
#[case("archived")]
#[case("deleted")]
#[case("merged")]
#[tokio::test]
async fn erase_clears_the_row_and_deletes_links_user_mentions_and_aliases(#[case] from: &str) {
    let g = graph_db().await;
    let (w, _peer, mut links) = busy_widget(&g).await;
    let (other, _) = widget(&g, "Survivor").await;
    set_state(&g, w, from, (from == "merged").then_some(other)).await;
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph.erase(&mut tx, w).await.unwrap();
    tx.commit().await.unwrap();

    let r = life(&g, w).await;
    assert_eq!(
        (r.state.as_str(), r.title.as_str(), r.chip_state),
        ("erased", "", None)
    );
    assert_eq!(
        r.merged_into, None,
        "erasing a merged row clears merged_into"
    );
    // the ACL stays
    assert_eq!(r.visibility, "restricted");
    assert_eq!(r.acl_principals, vec![Uuid::from_u128(9)]);
    assert_eq!(r.data_class.as_deref(), Some("crm.pii"));
    for sql in [
        "SELECT count(*) FROM graph.alias WHERE entity_id = $1",
        "SELECT count(*) FROM graph.user_mention WHERE entity_id = $1",
        "SELECT count(*) FROM graph.link WHERE from_id = $1 OR to_id = $1",
    ] {
        assert_eq!(count(&g, sql, w).await, 0, "{sql}");
    }
    links.sort_unstable();
    assert_eq!(deleted_ids(&g.sink.take()), links);
}

#[tokio::test]
async fn every_lifecycle_function_is_owner_checked_and_unknown_ids_are_not_found() {
    let g = graph_db().await;
    let (w, _) = widget(&g, "Doc").await;
    for op in [Op::Archive, Op::Delete, Op::Restore, Op::Purge, Op::Erase] {
        let mut tx = gadgets_tx(&g, "alice").await;
        let err = run(op, &g.graph, &mut tx, w).await.unwrap_err();
        assert!(matches!(err, GraphError::NotOwner { .. }), "{op:?}: {err}");
        drop(tx);
        let mut tx = widgets_tx(&g, "alice").await;
        let err = run(op, &g.graph, &mut tx, Uuid::now_v7())
            .await
            .unwrap_err();
        assert!(matches!(err, GraphError::NotFound), "{op:?}: {err}");
    }
    assert_eq!(state_of(&g, w).await, "active");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lifecycle_change_waits_for_a_concurrent_holder_of_the_row() {
    // `FOR UPDATE` first: delete waits for a transaction that has the row, then sees its result
    let g = graph_db().await;
    let (w, _) = widget(&g, "Doc").await;
    let mut holder = widgets_tx(&g, "bob").await;
    g.graph.delete(&mut holder, w).await.unwrap();
    let mut tx = widgets_tx(&g, "alice").await;
    let graph = support::write::clone_graph(&g);
    let call = tokio::spawn(async move {
        let r = graph.delete(&mut tx, w).await;
        (r, tx)
    });
    support::write::wait_for_lock_waiter(g.test.admin()).await;
    assert!(!call.is_finished(), "delete must wait for the row lock");
    holder.commit().await.unwrap();
    let (result, tx) = call.await.unwrap();
    assert!(matches!(result.unwrap_err(), GraphError::InvalidState(_)));
    drop(tx);
}
