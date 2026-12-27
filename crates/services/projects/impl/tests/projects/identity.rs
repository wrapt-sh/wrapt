//! The registry as identity's provider and the cache consumer (PJ1a T4 side of T3): member sets,
//! off pairs, slug resolution, the new-user hook and eviction. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use support::{MAYA, TOM, World, ZOE};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::Role;
use wrapt_db::Tx;
use wrapt_identity::{ProjectMemberRole, ProjectsProvider, SeedUser};
use wrapt_projects_api::{DEFAULT_PROJECT_ID, NewProject, ProjectId, ProjectRole, ProjectsService};
use wrapt_testkit::events::drain;

const KAI: UserId = UserId::from_uuid(Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_0010));
const LEA: UserId = UserId::from_uuid(Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_0011));

fn seed(id: UserId, handle: &'static str) -> SeedUser<'static> {
    SeedUser {
        id,
        email: Box::leak(format!("{}@wrapt.example", &handle[1..]).into_boxed_str()),
        handle,
        display_name: "Fictional Person",
        role: Role::Member,
    }
}

async fn memberships(w: &World, user: UserId) -> Vec<(Uuid, String)> {
    sqlx::query_as(
        "SELECT project_id, role FROM projects.member WHERE user_id = $1 ORDER BY project_id",
    )
    .bind(user.as_uuid())
    .fetch_all(w.test.admin())
    .await
    .unwrap()
}

async fn init_members(w: &World) {
    let users = wrapt_projects::IdentityUsers::new(w.identity.clone(), w.clock.clone());
    w.projects
        .ensure_default_members(&w.system(), &users)
        .await
        .unwrap();
}

#[tokio::test]
async fn views_are_empty_while_isolation_is_off_and_member_sets_once_on() {
    let w = World::new().await;
    init_members(&w).await;
    let off = w.projects.projects_for_many(&[TOM, MAYA]).await.unwrap();
    assert!(off.values().all(|v| !v.isolation_on));
    w.force_isolation().await;
    let p = w
        .projects
        .create(
            &w.admin(),
            NewProject {
                slug: "halcyon".into(),
                name: "Halcyon".into(),
                description: String::new(),
                currency: None,
            },
        )
        .await
        .unwrap();
    w.projects
        .add_member(&w.admin(), p.id, ZOE, ProjectRole::Member)
        .await
        .unwrap();
    w.projects
        .set_module(&w.admin(), p.id, "crm", false)
        .await
        .unwrap();
    let views = w.projects.projects_for_many(&[TOM, ZOE]).await.unwrap();
    assert!(views[&TOM].isolation_on);
    assert_eq!(views[&TOM].member_projects, vec![DEFAULT_PROJECT_ID]);
    let mut zoe = views[&ZOE].member_projects.clone();
    zoe.sort();
    assert_eq!(zoe.len(), 2);
    assert_eq!(views[&ZOE].off.len(), 1);
    assert_eq!(views[&ZOE].off[0].module, "crm");
    assert_eq!(views[&ZOE].off[0].project, p.id.as_uuid());
    // A user in no project maps to an empty list.
    let nobody = w.projects.projects_for(UserId::new()).await.unwrap();
    assert!(nobody.isolation_on && nobody.member_projects.is_empty());
}

#[tokio::test]
async fn slugs_resolve_including_old_ones() {
    let w = World::new().await;
    init_members(&w).await;
    assert_eq!(
        w.projects.resolve_slug("default").await.unwrap(),
        Some(DEFAULT_PROJECT_ID)
    );
    assert_eq!(w.projects.resolve_slug("nope").await.unwrap(), None);
    w.projects
        .update(
            &w.admin(),
            ProjectId::from_uuid(DEFAULT_PROJECT_ID),
            None,
            wrapt_projects_api::ProjectPatch {
                slug: Some("main".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        w.projects.resolve_slug("main").await.unwrap(),
        Some(DEFAULT_PROJECT_ID)
    );
    assert_eq!(
        w.projects.resolve_slug("default").await.unwrap(),
        Some(DEFAULT_PROJECT_ID)
    );
}

#[tokio::test]
async fn a_new_user_joins_default_while_isolation_is_off() {
    let w = World::with(&[], false).await;
    w.identity
        .set_projects_provider(Arc::new(w.projects.clone()));
    // Created through identity, under identity's role: the narrow INSERT grant is enough.
    w.identity.seed_users(&[seed(KAI, "@kai")]).await.unwrap();
    assert_eq!(
        memberships(&w, KAI).await,
        vec![(DEFAULT_PROJECT_ID, "member".to_owned())]
    );
}

#[tokio::test]
async fn after_activation_a_new_user_gets_only_the_requested_projects() {
    let w = World::with(&[], false).await;
    w.identity
        .set_projects_provider(Arc::new(w.projects.clone()));
    w.force_isolation().await;
    let halcyon = w
        .projects
        .create(
            &w.system(),
            NewProject {
                slug: "halcyon".into(),
                name: "Halcyon".into(),
                description: String::new(),
                currency: None,
            },
        )
        .await
        .unwrap();
    // The default hook (no explicit list) still puts the person in Default once isolation is on
    // (amendment 2026-11-16: isolation switches on by itself, so a person who names no project,
    // such as a first sign-in or an invite before Onboarding picks projects, must not be left
    // with none).
    w.identity.seed_users(&[seed(KAI, "@kai")]).await.unwrap();
    assert_eq!(
        memberships(&w, KAI).await,
        vec![(DEFAULT_PROJECT_ID, "member".to_owned())],
        "an empty list falls back to Default"
    );
    // An explicit list (invite or review decision) is honoured: Halcyon only.
    w.identity.seed_users(&[seed(LEA, "@lea")]).await.unwrap();
    let mut tx = Tx::begin(&w.db, wrapt_identity::SCHEMA, &w.system())
        .await
        .unwrap();
    w.projects
        .on_user_created(
            &mut tx,
            LEA,
            &[(halcyon.id.as_uuid(), ProjectMemberRole::Admin)],
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    // (Lea's creation by `seed_users` already joined her to Default, the empty-list fallback.)
    assert_eq!(
        memberships(&w, LEA).await,
        vec![
            (DEFAULT_PROJECT_ID, "member".to_owned()),
            (halcyon.id.as_uuid(), "admin".to_owned())
        ]
    );
    // An unknown project aborts the creation transaction.
    let mut tx = Tx::begin(&w.db, wrapt_identity::SCHEMA, &w.system())
        .await
        .unwrap();
    let err = w
        .projects
        .on_user_created(&mut tx, LEA, &[(Uuid::now_v7(), ProjectMemberRole::Member)])
        .await
        .unwrap_err();
    assert!(matches!(err, wrapt_identity::IdentityError::Invalid(_)));
}

#[tokio::test]
async fn identity_role_can_only_insert_members() {
    let w = World::with(&[], false).await;
    w.identity.seed_users(&[seed(KAI, "@kai")]).await.unwrap();
    let mut conn = w.test.connect_admin().await.unwrap();
    use sqlx::Executor;
    conn.execute("SET ROLE harness_identity").await.unwrap();
    for sql in [
        "SELECT * FROM projects.member",
        "UPDATE projects.member SET role = 'admin'",
        "DELETE FROM projects.member",
        "INSERT INTO projects.project (id, slug, name) VALUES (gen_random_uuid(), 'zzz', 'Zzz')",
        "SELECT * FROM projects.project",
    ] {
        let err = conn.execute(sql).await.unwrap_err();
        assert_eq!(
            err.as_database_error()
                .and_then(|d| d.code().map(|c| c.to_string()))
                .as_deref(),
            Some("42501"),
            "{sql}"
        );
    }
    conn.execute(sqlx::AssertSqlSafe(format!(
        "INSERT INTO projects.member (project_id, user_id, role) VALUES ('{DEFAULT_PROJECT_ID}', '{}', 'member')",
        KAI.as_uuid()
    )))
    .await
    .unwrap();
}

#[tokio::test]
async fn member_and_module_events_evict_the_principal_cache() {
    let w = World::new().await;
    init_members(&w).await;
    w.force_isolation().await;
    let p = w
        .projects
        .create(
            &w.admin(),
            NewProject {
                slug: "halcyon".into(),
                name: "Halcyon".into(),
                description: String::new(),
                currency: None,
            },
        )
        .await
        .unwrap();
    drain(&w.events, &w.db).await.unwrap();
    w.cache.users.lock().unwrap().clear();
    let all_before = w.cache.all.load(std::sync::atomic::Ordering::SeqCst);
    w.projects
        .add_member(&w.admin(), p.id, TOM, ProjectRole::Member)
        .await
        .unwrap();
    w.projects
        .set_member_role(&w.admin(), p.id, TOM, ProjectRole::Admin)
        .await
        .unwrap();
    w.projects
        .remove_member(&w.admin(), p.id, TOM)
        .await
        .unwrap();
    drain(&w.events, &w.db).await.unwrap();
    let users = w.cache.users.lock().unwrap().clone();
    assert_eq!(users, vec![TOM, TOM, TOM]);
    assert_eq!(
        w.cache.all.load(std::sync::atomic::Ordering::SeqCst),
        all_before
    );
    w.projects
        .set_module(&w.admin(), p.id, "tasks", false)
        .await
        .unwrap();
    drain(&w.events, &w.db).await.unwrap();
    assert_eq!(
        w.cache.all.load(std::sync::atomic::Ordering::SeqCst),
        all_before + 1
    );
}
