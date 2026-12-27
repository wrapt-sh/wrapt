//! Entities shared with other projects (ADR-0112, PJ4S): `set_shared_projects` replaces the list
//! and emits `graph.entity.acl_changed` in the same transaction, the outbox snapshot and
//! `EntityAcl::snapshot` carry it, and the graph's visibility predicate reads a shared meeting
//! through the target project. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;

use serde_json::{Value, json};
use sqlx::{query, query_scalar};
use support::write::new_widget;
use support::{GraphDb, gadgets_tx, outbox_db, widgets_tx};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{ModuleOff, Principal, PrincipalKind, ProjectSet, Role};
use wrapt_graph::GraphError;

const A: Uuid = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0a01);
const B: Uuid = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0b02);
const C: Uuid = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0c03);

async fn seed_projects(g: &GraphDb) {
    for (id, slug) in [(A, "alpha"), (B, "bravo"), (C, "charlie")] {
        query("INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $2)")
            .bind(id)
            .bind(slug)
            .execute(g.test.admin())
            .await
            .unwrap();
    }
}

/// A widget in project A; with `as_meeting` its module is rewritten to `meetings` (the shareable
/// module) so the graph predicate's shared arm applies to it.
async fn entity(g: &GraphDb, as_meeting: bool) -> Uuid {
    let e = new_widget("Weekly sync");
    let id = e.id;
    let mut tx = widgets_tx(g, "alice").await;
    g.graph
        .register_entity_in_project(&mut tx, e, Some(A))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    if as_meeting {
        query("UPDATE graph.entity SET module = 'meetings' WHERE id = $1")
            .bind(id)
            .execute(g.test.admin())
            .await
            .unwrap();
    }
    id
}

async fn stored(g: &GraphDb, id: Uuid) -> Vec<Uuid> {
    query_scalar("SELECT shared_project_ids FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(g.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_default_is_empty_for_a_row_inserted_without_the_column() {
    let g = support::graph_db().await;
    seed_projects(&g).await;
    let id = entity(&g, false).await;
    assert_eq!(stored(&g, id).await, Vec::<Uuid>::new());
}

#[tokio::test]
async fn set_shared_projects_replaces_the_list_and_emits_acl_changed_once_per_change() {
    let (g, _events) = outbox_db().await;
    seed_projects(&g).await;
    let id = entity(&g, false).await;
    let count = |g: &GraphDb| {
        let admin = g.test.admin().clone();
        async move {
            query_scalar::<_, i64>(
                "SELECT count(*) FROM events.outbox WHERE type = 'graph.entity.acl_changed'",
            )
            .fetch_one(&admin)
            .await
            .unwrap()
        }
    };
    let before = count(&g).await;

    let mut tx = widgets_tx(&g, "alice").await;
    // unsorted, duplicated, with the home project: stored sorted, once, without the home project
    let changed = g
        .graph
        .set_shared_projects(&mut tx, id, &[C, B, B, A])
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(changed);
    assert_eq!(stored(&g, id).await, vec![B, C]);
    assert_eq!(count(&g).await, before + 1);

    // the notice's snapshot names the shared projects
    let acl: Value = query_scalar(
        "SELECT acl FROM events.outbox WHERE type = 'graph.entity.acl_changed' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(g.test.admin())
    .await
    .unwrap();
    assert_eq!(acl["project_id"], json!(A));
    assert_eq!(acl["shared_projects"], json!([B, C]));
    assert!(acl.get("also_projects").is_none());

    // the same list again writes and emits nothing
    let mut tx = widgets_tx(&g, "alice").await;
    assert!(
        !g.graph
            .set_shared_projects(&mut tx, id, &[B, C])
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    assert_eq!(count(&g).await, before + 1);

    // replacing, then clearing
    let mut tx = widgets_tx(&g, "alice").await;
    assert!(
        g.graph
            .set_shared_projects(&mut tx, id, &[C])
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    assert_eq!(stored(&g, id).await, vec![C]);
    let mut tx = widgets_tx(&g, "alice").await;
    assert!(g.graph.set_shared_projects(&mut tx, id, &[]).await.unwrap());
    tx.commit().await.unwrap();
    assert_eq!(stored(&g, id).await, Vec::<Uuid>::new());
    assert_eq!(count(&g).await, before + 3);
    let acl: Value = query_scalar(
        "SELECT acl FROM events.outbox WHERE type = 'graph.entity.acl_changed' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(g.test.admin())
    .await
    .unwrap();
    assert!(
        acl.get("shared_projects").is_none(),
        "an unshared snapshot omits the key"
    );
}

#[tokio::test]
async fn a_rolled_back_share_changes_nothing_and_only_the_owner_may_set_it() {
    let (g, _events) = outbox_db().await;
    seed_projects(&g).await;
    let id = entity(&g, false).await;
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph
        .set_shared_projects(&mut tx, id, &[B])
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(stored(&g, id).await, Vec::<Uuid>::new());
    let mut tx = gadgets_tx(&g, "alice").await;
    let err = g
        .graph
        .set_shared_projects(&mut tx, id, &[B])
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::NotOwner { .. }), "{err:?}");
    let mut tx = widgets_tx(&g, "alice").await;
    let err = g
        .graph
        .set_shared_projects(&mut tx, Uuid::now_v7(), &[B])
        .await
        .unwrap_err();
    assert!(matches!(err, GraphError::NotFound), "{err:?}");
}

#[tokio::test]
async fn entity_acl_snapshots_carry_the_shared_projects() {
    let g = support::graph_db().await;
    seed_projects(&g).await;
    let id = entity(&g, false).await;
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph
        .set_shared_projects(&mut tx, id, &[B])
        .await
        .unwrap();
    let acls = g.graph.entity_acl_any(&mut tx, &[id]).await.unwrap();
    tx.rollback().await.unwrap();
    let snap = acls[&id].snapshot();
    assert_eq!(snap.project_id, Some(A));
    assert_eq!(snap.shared_projects, vec![B]);
    assert!(snap.also_projects.is_empty());
}

fn member(projects: ProjectSet) -> Principal {
    Principal::new(UserId::new(), Role::Member, PrincipalKind::Session).with_projects(projects)
}

async fn visible(g: &GraphDb, who: &Principal, id: Uuid) -> bool {
    let mut tx = widgets_tx(g, "alice").await;
    let got: BTreeSet<Uuid> = g
        .graph
        .filter_visible(&mut tx, who, &[id])
        .await
        .unwrap()
        .into_iter()
        .collect();
    tx.rollback().await.unwrap();
    got.contains(&id)
}

#[tokio::test]
async fn the_graph_reads_a_shared_meeting_through_the_target_project_only() {
    let g = support::graph_db().await;
    seed_projects(&g).await;
    let meeting = entity(&g, true).await;
    let other = entity(&g, false).await; // a widget: not a shareable module
    // the row's module is `meetings` now, which the widgets schema does not own: write the list
    // directly, as Meetings' own transaction would through `set_shared_projects`
    for id in [meeting, other] {
        query("UPDATE graph.entity SET shared_project_ids = ARRAY[$2]::uuid[] WHERE id = $1")
            .bind(id)
            .bind(B)
            .execute(g.test.admin())
            .await
            .unwrap();
    }
    let in_a = member(ProjectSet::list([A]));
    let in_b = member(ProjectSet::list([B]));
    let in_c = member(ProjectSet::list([C]));
    assert!(visible(&g, &in_a, meeting).await, "home-only member");
    assert!(visible(&g, &in_b, meeting).await, "target member");
    assert!(!visible(&g, &in_c, meeting).await, "non-member");
    assert!(
        !visible(&g, &in_b, other).await,
        "other modules are not shareable"
    );
    // Meetings off in B hides it there only
    let off_b = member(ProjectSet::list([B])).with_modules_off([ModuleOff {
        module: "meetings".to_owned(),
        project: B,
    }]);
    assert!(!visible(&g, &off_b, meeting).await);
    // unshared: gone at once
    query("UPDATE graph.entity SET shared_project_ids = '{}' WHERE id = $1")
        .bind(meeting)
        .execute(g.test.admin())
        .await
        .unwrap();
    assert!(!visible(&g, &in_b, meeting).await);
}

/// B5 (search indexer batch): the project and the shared projects of many entities in one
/// statement; unknown ids are absent and an empty input runs nothing.
#[tokio::test]
async fn project_and_shared_of_many_reads_both_in_one_statement() {
    let g = support::graph_db().await;
    seed_projects(&g).await;
    let shared = entity(&g, true).await;
    let plain = entity(&g, false).await;
    let unknown = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0eee);
    query("UPDATE graph.entity SET shared_project_ids = $2 WHERE id = $1")
        .bind(shared)
        .bind(vec![B, C])
        .execute(g.test.admin())
        .await
        .unwrap();

    let mut tx = support::graph_tx(&g, "alice").await;
    let capture = wrapt_testkit::statements::capture();
    let found = g
        .graph
        .project_and_shared_of_many(&mut tx, &[shared, plain, unknown])
        .await
        .unwrap();
    let none = g
        .graph
        .project_and_shared_of_many(&mut tx, &[])
        .await
        .unwrap();
    let statements = capture.finish();
    tx.rollback().await.unwrap();

    assert_eq!(statements.len(), 1, "{statements:?}");
    assert_eq!(found.len(), 2, "the unknown id is absent");
    assert_eq!(found[&shared], (Some(A), vec![B, C]));
    assert_eq!(found[&plain], (Some(A), Vec::<Uuid>::new()));
    assert!(none.is_empty());
}
