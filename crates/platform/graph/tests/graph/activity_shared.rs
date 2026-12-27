//! The activity read of a shared entity (ADR-0112, PJ4S follow-up): a project-scoped reader reads
//! the entries whose subject is a shareable-module entity shared into one of its projects,
//! module-off and the live per-entity check still apply, and `push_activity_in_project` says
//! which project a row belongs to for a project filter. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;

use sqlx::{Postgres, QueryBuilder, query};
use support::write::new_widget;
use support::{GraphDb, widgets_tx};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{ModuleOff, Principal, PrincipalKind, ProjectSet, Role};
use wrapt_graph::sql;

const A: Uuid = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0a01);
const B: Uuid = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0b02);
const ME: Uuid = Uuid::from_u128(1);

async fn seed_projects(g: &GraphDb) {
    for (id, slug) in [(A, "alpha"), (B, "bravo")] {
        query("INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $2)")
            .bind(id)
            .bind(slug)
            .execute(g.test.admin())
            .await
            .unwrap();
    }
}

/// A widget in project A. With `as_meeting` its module is rewritten to `meetings` (the shareable
/// module).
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
        set_module(g, id, "meetings").await;
    }
    id
}

async fn set_module(g: &GraphDb, id: Uuid, module: &str) {
    query("UPDATE graph.entity SET module = $2 WHERE id = $1")
        .bind(id)
        .bind(module)
        .execute(g.test.admin())
        .await
        .unwrap();
}

/// `set_shared_projects` runs in the owning module's transaction (widgets here), so the row is
/// a widget for the call and a meeting again afterwards.
async fn share(g: &GraphDb, id: Uuid, projects: &[Uuid]) {
    set_module(g, id, "widgets").await;
    let mut tx = widgets_tx(g, "alice").await;
    g.graph
        .set_shared_projects(&mut tx, id, projects)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    set_module(g, id, "meetings").await;
}

fn member(projects: ProjectSet) -> Principal {
    Principal::new(UserId::from_uuid(ME), Role::Member, PrincipalKind::Session)
        .with_projects(projects)
}

fn off(module: &str, project: Uuid) -> ModuleOff {
    ModuleOff {
        module: module.to_owned(),
        project,
    }
}

async fn entry(g: &GraphDb, subject: Uuid, related: &[Uuid], project: Option<Uuid>) -> Uuid {
    let id = Uuid::now_v7();
    query(
        "INSERT INTO events.activity (id, event_id, occurred_at, subject_id, subject_ref, \
         related_ids, actor, actor_user_id, kind, data, summary, visibility, acl_principals, \
         data_class, data_classes, project_id, acl_projects) \
         VALUES ($1, $2, now(), $3, 'WG-1', $4, '{\"type\":\"system\"}', $5, 'updated', '{}', \
         'Updated', 'org', '{}', NULL, '{}', $6, NULL)",
    )
    .bind(id)
    .bind(Uuid::now_v7())
    .bind(subject)
    .bind(related)
    .bind(ME)
    .bind(project)
    .execute(g.test.admin())
    .await
    .unwrap();
    id
}

async fn shown(g: &GraphDb, who: &Principal, ids: &[Uuid]) -> BTreeSet<Uuid> {
    let mut qb =
        QueryBuilder::<Postgres>::new("SELECT a.id FROM events.activity a WHERE a.id = ANY(");
    qb.push_bind(ids.to_vec());
    qb.push(") AND ");
    sql::push_activity_visible(&mut qb, who, "a").unwrap();
    let rows: Vec<(Uuid,)> = qb.build_query_as().fetch_all(g.test.admin()).await.unwrap();
    rows.into_iter().map(|(id,)| id).collect()
}

async fn in_project(g: &GraphDb, who: &Principal, ids: &[Uuid], p: Uuid) -> BTreeSet<Uuid> {
    let mut qb =
        QueryBuilder::<Postgres>::new("SELECT a.id FROM events.activity a WHERE a.id = ANY(");
    qb.push_bind(ids.to_vec());
    qb.push(") AND ");
    sql::push_activity_in_project(&mut qb, who, "a", p).unwrap();
    let rows: Vec<(Uuid,)> = qb.build_query_as().fetch_all(g.test.admin()).await.unwrap();
    rows.into_iter().map(|(id,)| id).collect()
}

fn one(id: Uuid) -> BTreeSet<Uuid> {
    BTreeSet::from([id])
}

#[tokio::test]
async fn a_target_member_reads_the_entry_only_while_the_entity_is_shared() {
    let g = support::graph_db().await;
    seed_projects(&g).await;
    let m = entity(&g, true).await;
    let e = entry(&g, m, &[], Some(A)).await;
    let in_b = member(ProjectSet::list([B]));
    assert!(shown(&g, &in_b, &[e]).await.is_empty(), "before the share");
    share(&g, m, &[B]).await;
    assert_eq!(shown(&g, &in_b, &[e]).await, one(e), "after the share");
    share(&g, m, &[]).await;
    assert!(shown(&g, &in_b, &[e]).await.is_empty(), "after the unshare");
}

#[tokio::test]
async fn home_both_admin_and_system_are_unchanged_and_a_non_member_never_sees_it() {
    let g = support::graph_db().await;
    seed_projects(&g).await;
    let m = entity(&g, true).await;
    share(&g, m, &[B]).await;
    let e = entry(&g, m, &[], Some(A)).await;
    for (who, p, sees) in [
        ("member of A", member(ProjectSet::list([A])), true),
        ("member of both", member(ProjectSet::list([A, B])), true),
        ("workspace admin", member(ProjectSet::All), true),
        ("system", Principal::system(), true),
        ("isolation off", member(ProjectSet::Unscoped), true),
        ("non-member", member(ProjectSet::list([])), false),
    ] {
        assert_eq!(shown(&g, &p, &[e]).await.contains(&e), sees, "{who}");
    }
}

#[tokio::test]
async fn module_off_in_the_target_hides_the_entry_from_that_reader() {
    let g = support::graph_db().await;
    seed_projects(&g).await;
    let m = entity(&g, true).await;
    share(&g, m, &[B]).await;
    let e = entry(&g, m, &[], Some(A)).await;
    let off_b = member(ProjectSet::list([B])).with_modules_off([off("meetings", B)]);
    assert!(shown(&g, &off_b, &[e]).await.is_empty());
}

#[tokio::test]
async fn the_project_filter_honours_module_off_on_both_branches() {
    let g = support::graph_db().await;
    seed_projects(&g).await;
    let m = entity(&g, true).await;
    share(&g, m, &[B]).await;
    let e = entry(&g, m, &[], Some(A)).await;
    let both = || member(ProjectSet::list([A, B]));
    let plain = both();
    assert_eq!(in_project(&g, &plain, &[e], A).await, one(e));
    assert_eq!(in_project(&g, &plain, &[e], B).await, one(e));
    // off in the home project, on in the target
    let off_a = both().with_modules_off([off("meetings", A)]);
    assert!(in_project(&g, &off_a, &[e], A).await.is_empty());
    assert_eq!(in_project(&g, &off_a, &[e], B).await, one(e));
    // on in the home project, off in the target
    let off_b = both().with_modules_off([off("meetings", B)]);
    assert_eq!(in_project(&g, &off_b, &[e], A).await, one(e));
    assert!(in_project(&g, &off_b, &[e], B).await.is_empty());
}

#[tokio::test]
async fn a_restricted_or_deleted_entity_hides_its_entry_from_the_target_reader() {
    let g = support::graph_db().await;
    seed_projects(&g).await;
    let in_b = member(ProjectSet::list([B]));
    let restricted = entity(&g, true).await;
    share(&g, restricted, &[B]).await;
    let deleted = entity(&g, true).await;
    share(&g, deleted, &[B]).await;
    let er = entry(&g, restricted, &[], Some(A)).await;
    let ed = entry(&g, deleted, &[], Some(A)).await;
    assert_eq!(shown(&g, &in_b, &[er, ed]).await, BTreeSet::from([er, ed]));
    query("UPDATE graph.entity SET visibility = 'restricted', acl_principals = '{}' WHERE id = $1")
        .bind(restricted)
        .execute(g.test.admin())
        .await
        .unwrap();
    query("UPDATE graph.entity SET state = 'deleted' WHERE id = $1")
        .bind(deleted)
        .execute(g.test.admin())
        .await
        .unwrap();
    assert!(shown(&g, &in_b, &[er, ed]).await.is_empty());
}

#[tokio::test]
async fn only_a_shareable_module_is_shared() {
    let g = support::graph_db().await;
    seed_projects(&g).await;
    let w = entity(&g, false).await;
    query("UPDATE graph.entity SET shared_project_ids = ARRAY[$2]::uuid[] WHERE id = $1")
        .bind(w)
        .bind(B)
        .execute(g.test.admin())
        .await
        .unwrap();
    let e = entry(&g, w, &[], Some(A)).await;
    assert!(
        shown(&g, &member(ProjectSet::list([B])), &[e])
            .await
            .is_empty()
    );
    assert!(
        in_project(&g, &member(ProjectSet::list([B])), &[e], B)
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn a_link_entry_naming_a_home_only_entity_stays_hidden() {
    let g = support::graph_db().await;
    seed_projects(&g).await;
    let m = entity(&g, true).await;
    share(&g, m, &[B]).await;
    let home_only = entity(&g, false).await;
    let e = entry(&g, m, &[home_only], Some(A)).await;
    assert!(
        shown(&g, &member(ProjectSet::list([B])), &[e])
            .await
            .is_empty()
    );
    assert_eq!(
        shown(&g, &member(ProjectSet::list([A])), &[e]).await,
        one(e)
    );
}

#[test]
/// (The entity predicate inside the live check has its own shared arm for `All`; the activity
/// clause does not.)
fn unscoped_all_and_system_sql_has_no_activity_shared_arm() {
    for who in [
        member(ProjectSet::Unscoped),
        member(ProjectSet::All),
        Principal::system(),
    ] {
        let mut qb = QueryBuilder::<Postgres>::new("");
        sql::push_activity_visible(&mut qb, &who, "a").unwrap();
        assert!(
            !qb.sql().as_str().contains("graph_activity_shared"),
            "{}",
            qb.sql().as_str()
        );
    }
    let mut qb = QueryBuilder::<Postgres>::new("");
    sql::push_activity_visible(&mut qb, &member(ProjectSet::list([A])), "a").unwrap();
    assert!(qb.sql().as_str().contains("graph_activity_shared"));
}
