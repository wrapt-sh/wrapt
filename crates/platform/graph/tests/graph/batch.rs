//! `delete_many`, `restore_many` and `update_acl_many` against the one-at-a-time functions
//! (performance plan T3). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use sqlx::Row;
use support::write::{gadget, restricted, state_of, widget};
use support::{outbox_db, widgets_tx};
use uuid::Uuid;
use wrapt_graph::GraphError;

async fn acl_events(g: &support::GraphDb) -> Vec<String> {
    sqlx::query(
        "SELECT subject_ref FROM events.outbox WHERE type = 'graph.entity.acl_changed' ORDER BY id",
    )
    .fetch_all(g.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| r.get("subject_ref"))
    .collect()
}

#[tokio::test]
async fn delete_and_restore_many_change_every_state_and_refuse_like_the_single_forms() {
    let (g, _events) = outbox_db().await;
    let mut ids = Vec::new();
    for n in 0..4 {
        ids.push(widget(&g, &format!("Page {n}")).await.0);
    }
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph.delete_many(&mut tx, &ids).await.unwrap();
    tx.commit().await.unwrap();
    for id in &ids {
        assert_eq!(state_of(&g, *id).await, "deleted");
    }
    // A deleted entity cannot be deleted again, and nothing of the call is applied.
    let (live, _) = widget(&g, "Live").await;
    let mut tx = widgets_tx(&g, "alice").await;
    let err = g
        .graph
        .delete_many(&mut tx, &[live, ids[0]])
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::InvalidState(_)), "{err:?}");
    drop(tx);
    assert_eq!(state_of(&g, live).await, "active");
    let mut tx = widgets_tx(&g, "alice").await;
    let err = g
        .graph
        .restore_many(&mut tx, &[ids[0], Uuid::now_v7()])
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::NotFound), "{err:?}");
    drop(tx);
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph.restore_many(&mut tx, &ids).await.unwrap();
    g.graph.restore_many(&mut tx, &[]).await.unwrap();
    tx.commit().await.unwrap();
    for id in &ids {
        assert_eq!(state_of(&g, *id).await, "active");
    }
}

#[tokio::test]
async fn another_modules_entity_is_refused() {
    let (g, _events) = outbox_db().await;
    let (mine, _) = widget(&g, "Mine").await;
    let (theirs, _) = gadget(&g, "Theirs").await;
    let mut tx = widgets_tx(&g, "alice").await;
    let err = g
        .graph
        .delete_many(&mut tx, &[mine, theirs])
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::NotOwner { .. }), "{err:?}");
}

#[tokio::test]
async fn update_acl_many_writes_the_acl_and_emits_one_event_per_changed_entity() {
    let (g, _events) = outbox_db().await;
    let (a, _) = widget(&g, "A").await;
    let (b, _) = widget(&g, "B").await;
    let (c, _) = widget(&g, "C").await;
    let acl = restricted(&[Uuid::from_u128(7), Uuid::from_u128(5)], None);
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph
        .update_acl_many(&mut tx, &[a, b], &acl)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(acl_events(&g).await, ["WG-1", "WG-2"]);
    let row = sqlx::query("SELECT visibility, acl_principals FROM graph.entity WHERE id = $1")
        .bind(b)
        .fetch_one(g.test.admin())
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>("visibility"), "restricted");
    assert_eq!(
        row.get::<Vec<Uuid>, _>("acl_principals"),
        vec![Uuid::from_u128(5), Uuid::from_u128(7)]
    );
    // `a` and `b` already have it: only `c` changes, and only it emits.
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph
        .update_acl_many(&mut tx, &[a, b, c], &acl)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(acl_events(&g).await, ["WG-1", "WG-2", "WG-3"]);
}
