//! `Graph::filter_visible` (plan KR10b R1, D10). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::HashSet;

use support::write::{gadget, new_widget, restricted, set_state, widget, widget_with};
use support::{GraphDb, gadgets_tx, graph_db, principal, widgets_tx};
use uuid::Uuid;
use wrapt_core::principal::{DataClass, Principal, Role};
use wrapt_graph::NewEntity;
use wrapt_testkit::statements;

const ME: Uuid = Uuid::from_u128(1);

fn member() -> Principal {
    principal(Role::Member, &[ME], &[])
}

async fn visible(g: &GraphDb, who: &Principal, ids: &[Uuid]) -> HashSet<Uuid> {
    let mut tx = widgets_tx(g, "alice").await;
    let out = g.graph.filter_visible(&mut tx, who, ids).await.unwrap();
    tx.rollback().await.unwrap();
    out
}

fn set(ids: &[Uuid]) -> HashSet<Uuid> {
    ids.iter().copied().collect()
}

#[tokio::test]
async fn a_readable_org_entity_is_in() {
    let g = graph_db().await;
    let (a, _) = widget(&g, "Sprocket").await;
    let (b, _) = gadget(&g, "Lever").await;
    assert_eq!(visible(&g, &member(), &[a, b]).await, set(&[a, b]));
}

#[tokio::test]
async fn an_empty_list_and_an_unknown_id_give_nothing() {
    let g = graph_db().await;
    let (a, _) = widget(&g, "Sprocket").await;
    assert!(visible(&g, &member(), &[]).await.is_empty());
    let unknown = Uuid::now_v7();
    assert_eq!(visible(&g, &member(), &[a, unknown]).await, set(&[a]));
}

#[tokio::test]
async fn a_restricted_entity_outside_the_acl_is_out() {
    let g = graph_db().await;
    let (secret, _) = widget_with(
        &g,
        NewEntity {
            acl: restricted(&[Uuid::from_u128(7)], None),
            ..new_widget("Secret")
        },
    )
    .await;
    let (named, _) = widget_with(
        &g,
        NewEntity {
            acl: restricted(&[ME], None),
            ..new_widget("Mine")
        },
    )
    .await;
    assert_eq!(
        visible(&g, &member(), &[secret, named]).await,
        set(&[named])
    );
}

#[tokio::test]
async fn a_data_class_the_viewer_does_not_hold_is_out() {
    let g = graph_db().await;
    let (classed, _) = widget_with(
        &g,
        NewEntity {
            acl: wrapt_graph::Acl {
                data_class: Some(DataClass::CrmPii),
                ..wrapt_graph::Acl::org()
            },
            ..new_widget("Payroll")
        },
    )
    .await;
    assert!(visible(&g, &member(), &[classed]).await.is_empty());
    let holder = principal(Role::Member, &[ME], &[DataClass::CrmPii]);
    assert_eq!(visible(&g, &holder, &[classed]).await, set(&[classed]));
}

#[tokio::test]
async fn deleted_is_out_and_archived_is_in() {
    let g = graph_db().await;
    let (live, _) = widget(&g, "Live").await;
    let (archived, _) = widget(&g, "Archived").await;
    let (deleted, _) = widget(&g, "Deleted").await;
    {
        let mut tx = widgets_tx(&g, "alice").await;
        g.graph.archive(&mut tx, archived).await.unwrap();
        g.graph.delete(&mut tx, deleted).await.unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(
        visible(&g, &member(), &[live, archived, deleted]).await,
        set(&[live, archived])
    );
}

#[tokio::test]
async fn purged_and_erased_are_out() {
    let g = graph_db().await;
    let (purged, _) = widget(&g, "Purged").await;
    let (erased, _) = widget(&g, "Erased").await;
    set_state(&g, purged, "purged", None).await;
    set_state(&g, erased, "erased", None).await;
    assert!(visible(&g, &member(), &[purged, erased]).await.is_empty());
}

#[tokio::test]
async fn a_merged_loser_is_out_and_its_survivor_is_in() {
    let g = graph_db().await;
    let (loser, _) = gadget(&g, "Old").await;
    let (winner, _) = gadget(&g, "New").await;
    {
        let mut tx = gadgets_tx(&g, "alice").await;
        g.graph.merge(&mut tx, loser, winner).await.unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(
        visible(&g, &member(), &[loser, winner]).await,
        set(&[winner])
    );
}

#[tokio::test]
async fn a_guest_sees_only_rows_whose_acl_names_it() {
    let g = graph_db().await;
    let guest_id = Uuid::from_u128(9);
    let (org, _) = widget(&g, "Org wide").await;
    let (shared, _) = widget_with(
        &g,
        NewEntity {
            acl: restricted(&[guest_id], None),
            ..new_widget("Shared with the guest")
        },
    )
    .await;
    let guest = principal(Role::Guest, &[guest_id], &[]);
    assert_eq!(visible(&g, &guest, &[org, shared]).await, set(&[shared]));
}

#[tokio::test]
async fn five_hundred_ids_are_one_statement() {
    let g = graph_db().await;
    let (a, _) = widget(&g, "Sprocket").await;
    let mut ids: Vec<Uuid> = (0..499).map(|_| Uuid::now_v7()).collect();
    ids.push(a);
    let mut tx = widgets_tx(&g, "alice").await;
    let capture = statements::capture();
    let out = g
        .graph
        .filter_visible(&mut tx, &member(), &ids)
        .await
        .unwrap();
    let statements = capture.finish();
    tx.rollback().await.unwrap();
    assert_eq!(out, set(&[a]));
    let selects: Vec<&String> = statements
        .iter()
        .filter(|s| !s.trim().eq_ignore_ascii_case("rollback"))
        .collect();
    assert_eq!(selects.len(), 1, "{statements:#?}");
    assert!(selects[0].contains("source_resolve"), "{}", selects[0]);
}
