//! Project-aware graph visibility and events (ADR-0112, PJ1b T2 and plan decisions 14, 14b): the
//! outbox stamps the entity's project, a link names both projects, the activity writer copies
//! them, `push_visible`, `filter_visible` and the activity read hide the other project's rows, and
//! with isolation off everything reads as before. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;

use serde_json::{Value, json};
use sqlx::{Postgres, QueryBuilder, Row, query};
use support::write::{gadget, new_gadget, new_widget, widget};
use support::{GraphDb, outbox_db, widgets_tx};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{ModuleOff, Principal, PrincipalKind, ProjectSet, Role};
use wrapt_graph::{Access, LinkSource, NewLink, sql};
use wrapt_testkit::events::drain;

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

/// A widget registered in `project`.
async fn widget_in(g: &GraphDb, title: &str, project: Option<Uuid>) -> Uuid {
    let e = new_widget(title);
    let id = e.id;
    let mut tx = widgets_tx(g, "alice").await;
    g.graph
        .register_entity_in_project(&mut tx, e, project)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    id
}

async fn gadget_in(g: &GraphDb, title: &str, project: Option<Uuid>) -> Uuid {
    let e = new_gadget(title);
    let id = e.id;
    let mut tx = support::gadgets_tx(g, "alice").await;
    g.graph
        .register_entity_in_project(&mut tx, e, project)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    id
}

fn member(projects: ProjectSet) -> Principal {
    Principal::new(UserId::from_uuid(ME), Role::Member, PrincipalKind::Session)
        .with_projects(projects)
}

fn views() -> Vec<(&'static str, Principal, bool, bool)> {
    // (who, principal, sees A, sees B)
    vec![
        ("member of A", member(ProjectSet::list([A])), true, false),
        ("member of B", member(ProjectSet::list([B])), false, true),
        (
            "member of both",
            member(ProjectSet::list([A, B])),
            true,
            true,
        ),
        ("non-member", member(ProjectSet::list([])), false, false),
        ("workspace admin", member(ProjectSet::All), true, true),
        ("system", Principal::system(), true, true),
        ("isolation off", member(ProjectSet::Unscoped), true, true),
        (
            "prj:alpha token",
            // a token narrowed by `prj:alpha`: the principal's set is already intersected
            member(ProjectSet::list([A, B]).restrict_to(&[A])),
            true,
            false,
        ),
    ]
}

#[tokio::test]
async fn the_outbox_stamps_the_entity_project_and_a_link_names_both() {
    let (g, _events) = outbox_db().await;
    seed_projects(&g).await;
    let wa = widget_in(&g, "In A", Some(A)).await;
    let gb = gadget_in(&g, "In B", Some(B)).await;
    let (plain, _) = widget(&g, "Plain").await;
    let mut tx = widgets_tx(&g, "alice").await;
    for (from, to) in [(wa, gb), (wa, plain)] {
        g.graph
            .link(
                &mut tx,
                Access::System,
                NewLink {
                    from,
                    to,
                    kind: "fx_blocks".into(),
                    source: LinkSource::User,
                    anchor: None,
                },
            )
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    let rows: Vec<Value> = query("SELECT acl FROM events.outbox ORDER BY id")
        .fetch_all(g.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| r.get("acl"))
        .collect();
    assert_eq!(rows.len(), 2);
    let (lo, hi) = if A < B { (A, B) } else { (B, A) };
    assert_eq!(rows[0]["project_id"], json!(lo), "the smallest id of both");
    assert_eq!(rows[0]["also_projects"], json!([hi]));
    // a project-less end adds nothing
    assert_eq!(rows[1]["project_id"], json!(A));
    assert!(rows[1].get("also_projects").is_none());
}

#[tokio::test]
async fn an_entity_without_a_project_keeps_the_legacy_snapshot_bytes() {
    let (g, _events) = outbox_db().await;
    let (w, _) = widget(&g, "One").await;
    let (d, _) = gadget(&g, "One").await;
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph
        .link(
            &mut tx,
            Access::System,
            NewLink {
                from: w,
                to: d,
                kind: "fx_blocks".into(),
                source: LinkSource::User,
                anchor: None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let acl: Value = query_scalar_acl(&g).await;
    assert_eq!(
        acl,
        json!({"visibility": "org", "principals": [], "data_class": null})
    );
}

async fn query_scalar_acl(g: &GraphDb) -> Value {
    sqlx::query_scalar("SELECT acl FROM events.outbox")
        .fetch_one(g.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_activity_writer_copies_the_project_and_the_conjunction() {
    let (g, events) = outbox_db().await;
    seed_projects(&g).await;
    let wa = widget_in(&g, "In A", Some(A)).await;
    let ga = gadget_in(&g, "Also A", Some(A)).await;
    let gb = gadget_in(&g, "In B", Some(B)).await;
    let mut tx = widgets_tx(&g, "alice").await;
    for to in [ga, gb] {
        g.graph
            .link(
                &mut tx,
                Access::System,
                NewLink {
                    from: wa,
                    to,
                    kind: "fx_blocks".into(),
                    source: LinkSource::User,
                    anchor: None,
                },
            )
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    drain(&events, g.test.db()).await.unwrap();
    let rows = query(
        "SELECT related_ids, project_id, acl_projects FROM events.activity ORDER BY occurred_at, id",
    )
    .fetch_all(g.test.admin())
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    for r in &rows {
        let related: Vec<Uuid> = r.get("related_ids");
        let project: Option<Uuid> = r.get("project_id");
        let acl: Option<Vec<Uuid>> = r.get("acl_projects");
        if related == vec![ga] {
            assert_eq!(
                (project, acl),
                (Some(A), None),
                "one project: no containment list"
            );
        } else {
            let mut both = vec![A, B];
            both.sort_unstable();
            assert_eq!(project, Some(both[0]));
            assert_eq!(acl, Some(both));
        }
    }
}

fn id_set(ids: &[Uuid]) -> BTreeSet<Uuid> {
    ids.iter().copied().collect()
}

#[tokio::test]
async fn entity_visibility_and_filter_visible_follow_the_project() {
    let g = support::graph_db().await;
    seed_projects(&g).await;
    let wa = widget_in(&g, "In A", Some(A)).await;
    let wb = widget_in(&g, "In B", Some(B)).await;
    let (loose, _) = widget(&g, "No project").await;
    for (who, p, sees_a, sees_b) in views() {
        let mut tx = widgets_tx(&g, "alice").await;
        let got = g
            .graph
            .filter_visible(&mut tx, &p, &[wa, wb, loose])
            .await
            .unwrap();
        tx.rollback().await.unwrap();
        let mut want = BTreeSet::new();
        if sees_a {
            want.insert(wa);
        }
        if sees_b {
            want.insert(wb);
        }
        // a per-project module's row with no project is for the system and, with isolation off,
        // for everyone (the legacy behaviour)
        if p.projects == ProjectSet::Unscoped {
            want.insert(loose);
        }
        if who == "system" {
            want.insert(loose);
        }
        assert_eq!(got.into_iter().collect::<BTreeSet<_>>(), want, "{who}");
    }
}

#[tokio::test]
async fn a_module_that_is_off_in_a_project_hides_its_rows_there() {
    let g = support::graph_db().await;
    seed_projects(&g).await;
    let wa = widget_in(&g, "In A", Some(A)).await;
    let ga = gadget_in(&g, "Gadget in A", Some(A)).await;
    let p = member(ProjectSet::list([A])).with_modules_off([ModuleOff {
        module: "widgets".into(),
        project: A,
    }]);
    let mut tx = widgets_tx(&g, "alice").await;
    let got = g
        .graph
        .filter_visible(&mut tx, &p, &[wa, ga])
        .await
        .unwrap();
    assert_eq!(got.into_iter().collect::<BTreeSet<_>>(), id_set(&[ga]));
}

async fn entry(
    g: &GraphDb,
    subject: Uuid,
    project: Option<Uuid>,
    acl_projects: Option<&[Uuid]>,
) -> Uuid {
    let id = Uuid::now_v7();
    query(
        "INSERT INTO events.activity (id, event_id, occurred_at, subject_id, subject_ref, \
         related_ids, actor, actor_user_id, kind, data, summary, visibility, acl_principals, \
         data_class, data_classes, project_id, acl_projects) \
         VALUES ($1, $2, now(), $3, 'WG-1', '{}', '{\"type\":\"system\"}', $4, 'updated', '{}', \
         'Updated', 'org', '{}', NULL, '{}', $5, $6)",
    )
    .bind(id)
    .bind(Uuid::now_v7())
    .bind(subject)
    .bind(ME)
    .bind(project)
    .bind(acl_projects)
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

#[tokio::test]
async fn the_activity_read_hides_the_other_projects_rows_and_needs_every_conjunction_project() {
    let g = support::graph_db().await;
    seed_projects(&g).await;
    let wa = widget_in(&g, "In A", Some(A)).await;
    let wb = widget_in(&g, "In B", Some(B)).await;
    let in_a = entry(&g, wa, Some(A), None).await;
    let in_b = entry(&g, wb, Some(B), None).await;
    // a link entry between the two projects: names both
    let (lo, hi) = if A < B { (A, B) } else { (B, A) };
    let across = entry(&g, wa, Some(lo), Some(&[lo, hi])).await;
    let all = [in_a, in_b, across];
    for (who, p, sees_a, sees_b) in views() {
        let got = shown(&g, &p, &all).await;
        let mut want = BTreeSet::new();
        if sees_a {
            want.insert(in_a);
        }
        if sees_b {
            want.insert(in_b);
        }
        if sees_a && sees_b {
            want.insert(across);
        }
        assert_eq!(got, want, "{who}");
    }
    // the entry's own project is not enough: the row names a related entity the viewer cannot
    // read, which the live check hides (unchanged), and acl_projects hides it on its own too
    let only_b = member(ProjectSet::list([B]));
    let hidden_by_list = entry(&g, wb, Some(B), Some(&[A, B])).await;
    assert!(shown(&g, &only_b, &[hidden_by_list]).await.is_empty());
}
