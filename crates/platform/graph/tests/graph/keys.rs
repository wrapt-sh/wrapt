//! Keys and registration (plan T7). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;

use sqlx::{FromRow, query_as};
use support::write::{
    big_db, clone_graph, external, gadget, new_widget, restricted, set_state, wait_for_lock_waiter,
    widget,
};
use support::{GADGETS, GD, WG, WIDGETS, gadgets_tx, graph_db, user_ctx, widgets_tx};
use uuid::Uuid;
use wrapt_core::principal::DataClass;
use wrapt_core::refs::{ChildKey, ExternalRef, HumanKey, Prefix};
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_db::Tx;
use wrapt_graph::{Acl, GraphError, NewChild, NewEntity, NewExternal};

#[derive(Debug, FromRow)]
struct Row {
    prefix: Option<String>,
    number: Option<i64>,
    external_key: Option<String>,
    parent_id: Option<Uuid>,
    child_kind: Option<String>,
    child_number: Option<i64>,
    module: String,
    entity_type: String,
    title: String,
    chip_state: Option<String>,
    visibility: String,
    acl_principals: Vec<Uuid>,
    data_class: Option<String>,
    state: String,
    created_at_set: bool,
}

async fn row(g: &support::GraphDb, id: Uuid) -> Row {
    query_as(
        "SELECT prefix, number, external_key, parent_id, child_kind, child_number, module, \
         entity_type, title, chip_state, visibility, acl_principals, data_class, state, \
         created_at IS NOT NULL AS created_at_set FROM graph.entity WHERE id = $1",
    )
    .bind(id)
    .fetch_one(g.test.admin())
    .await
    .unwrap()
}

fn key(prefix: Prefix, n: u64) -> HumanKey {
    HumanKey::new(prefix, n).unwrap()
}

#[tokio::test]
async fn register_entity_returns_consecutive_keys_and_stores_the_registry_row() {
    let g = graph_db().await;
    let alice = Uuid::from_u128(11);
    let mut tx = widgets_tx(&g, "alice").await;
    let first = new_widget("  First widget  ");
    let first_id = first.id;
    let k1 = g
        .graph
        .register_entity(
            &mut tx,
            NewEntity {
                chip_state: Some("in_review".into()),
                acl: restricted(&[alice], Some(DataClass::CrmPii)),
                ..first
            },
        )
        .await
        .unwrap();
    let second = new_widget("Second widget");
    let second_id = second.id;
    let k2 = g.graph.register_entity(&mut tx, second).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!((k1, k2), (key(WG, 1), key(WG, 2)));

    let r = row(&g, first_id).await;
    assert_eq!(r.prefix.as_deref(), Some("WG"));
    assert_eq!(r.number, Some(1));
    assert_eq!(
        (r.module.as_str(), r.entity_type.as_str()),
        ("widgets", "widget")
    );
    assert_eq!(r.title, "First widget", "the title is stored trimmed");
    assert_eq!(r.chip_state.as_deref(), Some("in_review"));
    assert_eq!(r.visibility, "restricted");
    assert_eq!(r.acl_principals, vec![alice]);
    assert_eq!(r.data_class.as_deref(), Some("crm.pii"));
    assert_eq!(r.state, "active");
    assert!(r.created_at_set);
    assert!(r.external_key.is_none() && r.parent_id.is_none());
    assert_eq!(row(&g, second_id).await.number, Some(2));
}

#[tokio::test]
async fn a_rolled_back_registration_consumes_its_number() {
    let g = graph_db().await;
    let mut tx = widgets_tx(&g, "alice").await;
    let k = g
        .graph
        .register_entity(&mut tx, new_widget("Lost"))
        .await
        .unwrap();
    assert_eq!(k, key(WG, 1));
    tx.rollback().await.unwrap();
    let (_, next) = widget(&g, "Kept").await;
    assert_eq!(next, key(WG, 2));
}

#[tokio::test]
async fn keys_are_not_reused_after_purge_or_erase() {
    let g = graph_db().await;
    let (a, ka) = widget(&g, "To purge").await;
    let (b, kb) = widget(&g, "To erase").await;
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph.delete(&mut tx, a).await.unwrap();
    g.graph.purge(&mut tx, a).await.unwrap();
    g.graph.erase(&mut tx, b).await.unwrap();
    tx.commit().await.unwrap();
    let (_, next) = widget(&g, "After").await;
    assert_eq!((ka, kb, next), (key(WG, 1), key(WG, 2), key(WG, 3)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fifty_concurrent_allocations_on_sixteen_connections_are_distinct() {
    let g = graph_db().await;
    let db = big_db(&g, 16);
    let mut handles = Vec::new();
    for _ in 0..50 {
        let (db, graph) = (db.clone(), clone_graph(&g));
        handles.push(tokio::spawn(async move {
            let mut tx = Tx::begin(&db, WIDGETS, &user_ctx("alice")).await.unwrap();
            let key = graph.allocate_key(&mut tx, WG).await.unwrap();
            tx.commit().await.unwrap();
            key.number()
        }));
    }
    let mut numbers = BTreeSet::new();
    for h in handles {
        numbers.insert(h.await.unwrap());
    }
    assert_eq!(numbers.len(), 50);
    assert_eq!(numbers.first(), Some(&1));
    assert_eq!(numbers.last(), Some(&50));
}

#[tokio::test]
async fn registering_a_prefix_the_transaction_does_not_own_is_not_owner() {
    let g = graph_db().await;
    let mut tx = gadgets_tx(&g, "alice").await;
    let err = g
        .graph
        .register_entity(&mut tx, new_widget("Mine now"))
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::NotOwner { .. }), "{err}");
    assert_eq!(err.error_code(), ErrorCode::Internal);
    let err = g.graph.allocate_key(&mut tx, WG).await.unwrap_err();
    assert!(matches!(err, GraphError::NotOwner { .. }), "{err}");
}

#[tokio::test]
async fn an_unregistered_prefix_is_unknown() {
    let g = graph_db().await;
    let mut tx = widgets_tx(&g, "alice").await;
    let zz = Prefix::new("ZZ");
    let err = g.graph.allocate_key(&mut tx, zz).await.unwrap_err();
    assert!(
        matches!(&err, GraphError::UnknownPrefix(p) if p == "ZZ"),
        "{err}"
    );
    let err = g
        .graph
        .register_entity(
            &mut tx,
            NewEntity {
                prefix: zz,
                ..new_widget("x")
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::UnknownPrefix(_)), "{err}");
}

#[tokio::test]
async fn invalid_titles_and_chip_states_are_rejected() {
    let g = graph_db().await;
    let mut tx = widgets_tx(&g, "alice").await;
    for title in ["", "   ", &"x".repeat(501)] {
        let err = g
            .graph
            .register_entity(&mut tx, new_widget(title))
            .await
            .unwrap_err();
        assert!(matches!(err, GraphError::Invalid(_)), "{err}");
        assert_eq!(err.error_code(), ErrorCode::ValidationFailed);
    }
    for chip in ["Open", "1open", "in-review", ""] {
        let e = NewEntity {
            chip_state: Some(chip.into()),
            ..new_widget("ok")
        };
        let err = g.graph.register_entity(&mut tx, e).await.unwrap_err();
        assert!(matches!(err, GraphError::Invalid(_)), "{chip}: {err}");
    }
    // 500 characters (not bytes) are fine
    g.graph
        .register_entity(&mut tx, new_widget(&"é".repeat(500)))
        .await
        .unwrap();
}

fn part(parent: Uuid, kind: &str) -> NewChild {
    NewChild {
        id: Uuid::now_v7(),
        parent,
        kind: kind.into(),
        title: "Left wing".into(),
        chip_state: None,
        acl: Acl::org(),
    }
}

#[tokio::test]
async fn children_are_numbered_per_parent_and_kind() {
    let g = graph_db().await;
    let (p1, _) = widget(&g, "Parent one").await;
    let (p2, _) = widget(&g, "Parent two").await;
    let mut tx = widgets_tx(&g, "alice").await;
    let c1 = part(p1, "part");
    let c1_id = c1.id;
    let a = g.graph.register_child(&mut tx, c1).await.unwrap();
    let b = g
        .graph
        .register_child(&mut tx, part(p1, "part"))
        .await
        .unwrap();
    let c = g
        .graph
        .register_child(&mut tx, part(p2, "part"))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(a, (key(WG, 1), ChildKey::new("part", 1).unwrap()));
    assert_eq!(b, (key(WG, 1), ChildKey::new("part", 2).unwrap()));
    assert_eq!(c, (key(WG, 2), ChildKey::new("part", 1).unwrap()));
    assert_eq!(a.0.to_string(), "WG-1");
    assert_eq!(a.1.to_string(), "part-1");

    let r = row(&g, c1_id).await;
    assert_eq!(
        r.prefix.as_deref(),
        Some("WG"),
        "a child carries its parent's prefix"
    );
    assert_eq!(r.number, None);
    assert_eq!(r.parent_id, Some(p1));
    assert_eq!(r.child_kind.as_deref(), Some("part"));
    assert_eq!(r.child_number, Some(1));
    assert_eq!(
        (r.module.as_str(), r.entity_type.as_str()),
        ("widgets", "widget_part")
    );
    assert_eq!(r.title, "Left wing");
}

#[tokio::test]
async fn archived_parents_take_children_but_not_inactive_ones() {
    let g = graph_db().await;
    let (archived, _) = widget(&g, "Archived").await;
    set_state(&g, archived, "archived", None).await;
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph
        .register_child(&mut tx, part(archived, "part"))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    for state in ["deleted", "erased", "purged"] {
        let (p, _) = widget(&g, "Gone").await;
        set_state(&g, p, state, None).await;
        let mut tx = widgets_tx(&g, "alice").await;
        let err = g
            .graph
            .register_child(&mut tx, part(p, "part"))
            .await
            .unwrap_err();
        assert!(matches!(err, GraphError::InvalidState(_)), "{state}: {err}");
        assert_eq!(err.error_code(), ErrorCode::Conflict);
    }
}

#[tokio::test]
async fn child_registration_checks_kind_parent_and_owner() {
    let g = graph_db().await;
    let (p, _) = widget(&g, "Parent").await;
    let (gd, _) = gadget(&g, "Gadget").await;
    let mut tx = widgets_tx(&g, "alice").await;
    let err = g
        .graph
        .register_child(&mut tx, part(p, "wheel"))
        .await
        .unwrap_err();
    assert!(
        matches!(err, GraphError::Invalid(_)),
        "unregistered kind: {err}"
    );
    let err = g
        .graph
        .register_child(&mut tx, part(Uuid::now_v7(), "part"))
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::NotFound), "unknown parent: {err}");
    // GD has no child kinds at all, and is not the widgets schema's anyway
    let err = g
        .graph
        .register_child(&mut tx, part(gd, "part"))
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::NotOwner { .. }), "{err}");
    drop(tx);

    // a child cannot have children: register one, then try to hang a child on it
    let mut tx = widgets_tx(&g, "alice").await;
    let c = part(p, "part");
    let child_id = c.id;
    g.graph.register_child(&mut tx, c).await.unwrap();
    let err = g
        .graph
        .register_child(&mut tx, part(child_id, "part"))
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::Invalid(_)), "{err}");
    drop(tx);

    // another module's transaction cannot register a child of a widget
    let mut tx = gadgets_tx(&g, "alice").await;
    let err = g
        .graph
        .register_child(&mut tx, part(p, "part"))
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::NotOwner { .. }), "{err}");
}

#[tokio::test]
async fn register_child_checks_the_module_column_of_the_parent_row() {
    let g = graph_db().await;
    let (p, _) = widget(&g, "Parent").await;
    sqlx::query("UPDATE graph.entity SET module = 'elsewhere' WHERE id = $1")
        .bind(p)
        .execute(g.test.admin())
        .await
        .unwrap();
    let mut tx = widgets_tx(&g, "alice").await;
    let err = g
        .graph
        .register_child(&mut tx, part(p, "part"))
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::NotOwner { .. }), "{err}");
}

#[tokio::test]
async fn concurrent_children_of_one_parent_get_distinct_numbers() {
    let g = graph_db().await;
    let (p, _) = widget(&g, "Parent").await;
    let mut tx1 = widgets_tx(&g, "alice").await;
    let first = g
        .graph
        .register_child(&mut tx1, part(p, "part"))
        .await
        .unwrap();
    let mut tx2 = widgets_tx(&g, "bob").await;
    let graph = clone_graph(&g);
    let second = tokio::spawn(async move {
        let r = graph.register_child(&mut tx2, part(p, "part")).await;
        tx2.commit().await.unwrap();
        r
    });
    wait_for_lock_waiter(g.test.admin()).await;
    tx1.commit().await.unwrap();
    let second = second.await.unwrap().unwrap();
    assert_eq!(first.1.number(), 1);
    assert_eq!(second.1.number(), 2);
}

#[tokio::test]
async fn register_child_waits_for_a_concurrent_delete_of_the_parent_and_then_fails() {
    let g = graph_db().await;
    let (parent, _) = widget(&g, "Parent").await;
    // the real `delete` holds the parent row and has not committed
    let mut deleter = widgets_tx(&g, "bob").await;
    g.graph.delete(&mut deleter, parent).await.unwrap();
    let mut tx = widgets_tx(&g, "alice").await;
    let graph = clone_graph(&g);
    let call = tokio::spawn(async move {
        let r = graph.register_child(&mut tx, part(parent, "part")).await;
        (r, tx)
    });
    wait_for_lock_waiter(g.test.admin()).await;
    assert!(
        !call.is_finished(),
        "the call must be blocked on the parent row"
    );
    deleter.commit().await.unwrap();
    let (result, tx) = call.await.unwrap();
    let err = result.unwrap_err();
    assert!(matches!(err, GraphError::InvalidState(_)), "{err}");
    drop(tx);
    let children: i64 =
        sqlx::query_scalar("SELECT count(*) FROM graph.entity WHERE parent_id = $1")
            .bind(parent)
            .fetch_one(g.test.admin())
            .await
            .unwrap();
    assert_eq!(children, 0);
}

#[tokio::test]
async fn external_entities_need_a_namespace_the_transaction_owns() {
    let g = graph_db().await;
    let id = external(&g, "acct_1").await;
    let r = row(&g, id).await;
    assert_eq!(r.external_key.as_deref(), Some("gx:acct_1"));
    assert!(r.prefix.is_none() && r.number.is_none() && r.parent_id.is_none());
    assert_eq!(
        (r.module.as_str(), r.entity_type.as_str()),
        ("gadgets", "gadget_account")
    );

    let ext = |ns: &str, id: &str| NewExternal {
        id: Uuid::now_v7(),
        external: ExternalRef::new(ns, id).unwrap(),
        title: "Account".into(),
        chip_state: None,
        acl: Acl::org(),
    };
    // a widgets transaction does not own `gx`
    let mut tx = widgets_tx(&g, "alice").await;
    let err = g
        .graph
        .register_external(&mut tx, ext("gx", "acct_2"))
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::NotOwner { .. }), "{err}");
    drop(tx);
    // nobody registered `nope`
    let mut tx = gadgets_tx(&g, "alice").await;
    let err = g
        .graph
        .register_external(&mut tx, ext("nope", "acct_2"))
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::UnknownNamespace(_)), "{err}");
    assert_eq!(err.error_code(), ErrorCode::Internal);
    drop(tx);
    // a duplicate external key is a conflict
    let mut tx = gadgets_tx(&g, "alice").await;
    let err = g
        .graph
        .register_external(&mut tx, ext("gx", "acct_1"))
        .await
        .unwrap_err();
    assert_eq!(err.error_code(), ErrorCode::Conflict, "{err}");
}

#[test]
fn fixture_prefix_constants_are_distinct() {
    assert_ne!(WG, GD);
    let _ = GADGETS;
}

#[tokio::test]
async fn a_missing_key_sequence_is_reported_as_such() {
    let g = graph_db().await;
    sqlx::query("DROP SEQUENCE graph.key_seq_wg")
        .execute(g.test.admin())
        .await
        .unwrap();
    let mut tx = widgets_tx(&g, "alice").await;
    let err = g.graph.allocate_key(&mut tx, WG).await.unwrap_err();
    assert!(
        matches!(err, GraphError::MissingSequence(p) if p == WG),
        "{err}"
    );
    assert_eq!(err.error_code(), ErrorCode::Internal);
}
