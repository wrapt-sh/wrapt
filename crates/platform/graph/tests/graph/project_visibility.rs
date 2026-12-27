//! Graph reads are project-aware (ADR-0112, PJ1b plan decision 14): resolve (single and batch),
//! `filter_visible`, a `prj:`-narrowed caller and a module switched off in the project show no
//! title, URL or id of an entity in a project the caller does not reach, and `Resolution` carries the
//! project of what the caller may read. Isolation off (`Unscoped`) changes nothing. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::HashSet;

use support::write::{new_widget, widget_with};
use support::{GraphDb, graph_db, principal, widgets_tx};
use uuid::Uuid;
use wrapt_core::principal::{ModuleOff, Principal, ProjectSet, Role};
use wrapt_core::refs::Ref;
use wrapt_graph::{NewEntity, Resolution, ResolveState};

const A: Uuid = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0a01);
const B: Uuid = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0b01);

struct World {
    g: GraphDb,
    in_a: Uuid,
    in_b: Uuid,
    loose: Uuid,
}

async fn world() -> World {
    let g = graph_db().await;
    for (id, slug) in [(A, "halcyon"), (B, "borealis")] {
        sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $2)")
            .bind(id)
            .bind(slug)
            .execute(g.test.admin())
            .await
            .unwrap();
    }
    let mut ids = Vec::new();
    for (title, project) in [("In A", Some(A)), ("In B", Some(B)), ("Loose", None)] {
        let (id, _) = widget_with(
            &g,
            NewEntity {
                ..new_widget(title)
            },
        )
        .await;
        sqlx::query("UPDATE graph.entity SET project_id = $2 WHERE id = $1")
            .bind(id)
            .bind(project)
            .execute(g.test.admin())
            .await
            .unwrap();
        ids.push(id);
    }
    World {
        g,
        in_a: ids[0],
        in_b: ids[1],
        loose: ids[2],
    }
}

fn viewer(projects: ProjectSet) -> Principal {
    principal(Role::Member, &[Uuid::from_u128(1)], &[]).with_projects(projects)
}

async fn resolve(w: &World, who: &Principal, refs: &[&str]) -> Vec<Resolution> {
    let refs: Vec<Ref> = refs.iter().map(|s| s.parse().unwrap()).collect();
    let mut tx = widgets_tx(&w.g, "alice").await;
    let out = w.g.graph.resolve(&mut tx, who, &refs).await.unwrap();
    tx.rollback().await.unwrap();
    out
}

async fn visible(w: &World, who: &Principal, ids: &[Uuid]) -> HashSet<Uuid> {
    let mut tx = widgets_tx(&w.g, "alice").await;
    let out = w.g.graph.filter_visible(&mut tx, who, ids).await.unwrap();
    tx.rollback().await.unwrap();
    out
}

/// Nothing of the entity leaks: unavailable, with no id, title, url, module or project.
fn assert_hidden(r: &Resolution) {
    assert_eq!(r.state, ResolveState::Unavailable, "{r:?}");
    assert!(
        r.id.is_none()
            && r.title.is_none()
            && r.url.is_none()
            && r.module.is_none()
            && r.project_id.is_none(),
        "{r:?}"
    );
}

#[tokio::test]
async fn a_member_of_a_sees_a_and_the_resolution_names_the_project() {
    let w = world().await;
    let who = viewer(ProjectSet::list([A]));
    // single and batch resolve the same way
    let single = resolve(&w, &who, &["WG-2"]).await;
    assert_hidden(&single[0]);
    let batch = resolve(&w, &who, &["WG-1", "WG-2", "WG-3"]).await;
    assert_eq!(batch[0].state, ResolveState::Active);
    assert_eq!(batch[0].project_id, Some(A));
    assert_eq!(batch[0].title.as_deref(), Some("In A"));
    assert!(batch[0].url.is_some());
    assert_hidden(&batch[1]);
    // a row with no project is a per-project module's unmigrated row: nobody but the system sees it
    // while isolation is on (the rollout gate refuses activation while any exist)
    assert_hidden(&batch[2]);
    assert_eq!(
        visible(&w, &who, &[w.in_a, w.in_b, w.loose]).await,
        HashSet::from([w.in_a])
    );
}

#[tokio::test]
async fn a_non_member_sees_nothing_of_any_project() {
    let w = world().await;
    let who = viewer(ProjectSet::list([Uuid::from_u128(0xdead)]));
    let batch = resolve(&w, &who, &["WG-1", "WG-2", "WG-3"]).await;
    for r in &batch {
        assert_hidden(r);
    }
    assert!(
        visible(&w, &who, &[w.in_a, w.in_b, w.loose])
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn a_workspace_admin_sees_every_project_and_isolation_off_changes_nothing() {
    let w = world().await;
    let admin = viewer(ProjectSet::All);
    let batch = resolve(&w, &admin, &["WG-1", "WG-2", "WG-3"]).await;
    assert_eq!(batch[0].project_id, Some(A));
    assert_eq!(batch[1].project_id, Some(B));
    assert!(batch[0].title.is_some() && batch[1].title.is_some());
    assert_hidden(&batch[2]);
    assert_eq!(
        visible(&w, &admin, &[w.in_a, w.in_b, w.loose]).await,
        HashSet::from([w.in_a, w.in_b])
    );

    // isolation off: every legacy read is as before, the null row included
    let off = viewer(ProjectSet::Unscoped);
    let batch = resolve(&w, &off, &["WG-1", "WG-2", "WG-3"]).await;
    assert!(batch.iter().all(|r| r.title.is_some() && r.url.is_some()));
    assert_eq!(batch[2].project_id, None);
    assert_eq!(
        visible(&w, &off, &[w.in_a, w.in_b, w.loose]).await,
        HashSet::from([w.in_a, w.in_b, w.loose])
    );
}

#[tokio::test]
async fn a_project_token_narrows_the_caller_to_its_project() {
    // `prj:halcyon` on a member of both projects: the principal carries the intersection.
    let w = world().await;
    let member_of_both = ProjectSet::list([A, B]);
    let token = ProjectSet::list([A]);
    let who = viewer(member_of_both.intersect(&token));
    let batch = resolve(&w, &who, &["WG-1", "WG-2"]).await;
    assert_eq!(batch[0].project_id, Some(A));
    assert_hidden(&batch[1]);
    assert_eq!(
        visible(&w, &who, &[w.in_a, w.in_b]).await,
        HashSet::from([w.in_a])
    );
}

#[tokio::test]
async fn a_module_switched_off_in_the_project_is_not_found_there() {
    let w = world().await;
    let off = |project| ModuleOff {
        module: "widgets".to_owned(),
        project,
    };
    let who = viewer(ProjectSet::list([A, B])).with_modules_off([off(A)]);
    let batch = resolve(&w, &who, &["WG-1", "WG-2"]).await;
    assert_hidden(&batch[0]);
    assert_eq!(batch[1].project_id, Some(B), "still on in B");
    assert_eq!(
        visible(&w, &who, &[w.in_a, w.in_b]).await,
        HashSet::from([w.in_b])
    );
}
