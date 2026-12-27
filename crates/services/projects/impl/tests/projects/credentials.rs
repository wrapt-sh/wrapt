//! The registry honours the credential's scopes and project restriction and the
//! workspace-role ceiling (B2). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{IVY, MAYA, World, ZOE};
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, ProjectSet, Role, Scope, ScopeSet};
use wrapt_projects_api::{
    DEFAULT_PROJECT_ID, NewProject, ProjectId, ProjectPatch, ProjectRole, ProjectsError,
    ProjectsService,
};
use wrapt_testkit::ctx_for;

fn pat(w: &World, user: UserId, role: Role, scopes: &[&str], projects: ProjectSet) -> Ctx {
    let set: ScopeSet = scopes.iter().map(|s| s.parse::<Scope>().unwrap()).collect();
    ctx_for(
        Principal::new(user, role, PrincipalKind::Pat)
            .with_scopes(set)
            .with_projects(projects),
        w.clock.clone(),
    )
}

fn patch_name(name: &str) -> ProjectPatch {
    ProjectPatch {
        name: Some(name.to_owned()),
        ..ProjectPatch::default()
    }
}

#[tokio::test]
async fn a_token_without_wrapt_scope_cannot_use_the_registry() {
    let w = World::new().await;
    let default = ProjectId::from_uuid(DEFAULT_PROJECT_ID);
    let tasks_read = pat(&w, MAYA, Role::Admin, &["tasks:read"], ProjectSet::Unscoped);
    assert_eq!(
        w.projects
            .update(&tasks_read, default, None, patch_name("Renamed"))
            .await
            .unwrap_err(),
        ProjectsError::Forbidden
    );
    assert_eq!(
        w.projects
            .add_member(&tasks_read, default, ZOE, ProjectRole::Admin)
            .await
            .unwrap_err(),
        ProjectsError::Forbidden
    );
    assert_eq!(
        w.projects.list(&tasks_read, true).await.unwrap_err(),
        ProjectsError::Forbidden
    );
    // harness:read reads but does not write; harness:admin does both.
    let read = pat(
        &w,
        MAYA,
        Role::Admin,
        &["harness:read"],
        ProjectSet::Unscoped,
    );
    assert!(w.projects.list(&read, true).await.is_ok());
    assert_eq!(
        w.projects
            .update(&read, default, None, patch_name("Renamed"))
            .await
            .unwrap_err(),
        ProjectsError::Forbidden
    );
    let admin = pat(
        &w,
        MAYA,
        Role::Admin,
        &["harness:admin"],
        ProjectSet::Unscoped,
    );
    assert!(
        w.projects
            .update(&admin, default, None, patch_name("Renamed"))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_project_narrowed_token_cannot_reach_other_projects() {
    let w = World::new().await;
    let t = w.two_projects().await;
    let narrowed = pat(
        &w,
        MAYA,
        Role::Admin,
        &["harness:admin", "prj:alpha"],
        ProjectSet::list([t.alpha.as_uuid()]),
    );
    assert!(w.projects.resolve(&narrowed, "alpha").await.is_ok());
    assert_eq!(
        w.projects.resolve(&narrowed, "beta").await.unwrap_err(),
        ProjectsError::NotFound
    );
    let listed = w.projects.list(&narrowed, true).await.unwrap();
    assert_eq!(
        listed
            .iter()
            .map(|v| v.project.slug.as_str())
            .collect::<Vec<_>>(),
        vec!["alpha"]
    );
    assert_eq!(
        w.projects.members(&narrowed, t.beta).await.unwrap_err(),
        ProjectsError::NotFound
    );
    assert_eq!(
        w.projects
            .update(&narrowed, t.beta, None, patch_name("Hijack"))
            .await
            .unwrap_err(),
        ProjectsError::NotFound
    );
    assert_eq!(
        w.projects.archive(&narrowed, t.beta).await.unwrap_err(),
        ProjectsError::NotFound
    );
    assert!(w.projects.members(&narrowed, t.alpha).await.is_ok());
    // A narrowed token may not create projects.
    assert_eq!(
        w.projects
            .create(
                &narrowed,
                NewProject {
                    slug: "gamma".into(),
                    name: "Gamma".into(),
                    description: String::new(),
                    currency: None,
                }
            )
            .await
            .unwrap_err(),
        ProjectsError::Forbidden
    );
}

#[tokio::test]
async fn a_guest_never_administers_a_project() {
    let w = World::new().await;
    let t = w.two_projects().await;
    // Assigning the admin role to a guest is refused, on add and on role change.
    let err = w
        .projects
        .add_member(&w.admin(), t.beta, IVY, ProjectRole::Admin)
        .await
        .unwrap_err();
    assert!(matches!(err, ProjectsError::Invalid(_)), "{err:?}");
    let err = w
        .projects
        .set_member_role(&w.admin(), t.alpha, IVY, ProjectRole::Admin)
        .await
        .unwrap_err();
    assert!(matches!(err, ProjectsError::Invalid(_)), "{err:?}");
    // A stored admin role on a user who later became a guest is ignored.
    sqlx::query("UPDATE projects.member SET role = 'admin' WHERE project_id = $1 AND user_id = $2")
        .bind(t.alpha.as_uuid())
        .bind(IVY.as_uuid())
        .execute(w.test.admin())
        .await
        .unwrap();
    let guest = w.cx(IVY, Role::Guest);
    assert_eq!(
        w.projects
            .update(&guest, t.alpha, None, patch_name("Mine"))
            .await
            .unwrap_err(),
        ProjectsError::Forbidden
    );
    assert_eq!(
        w.projects
            .add_member(&guest, t.alpha, ZOE, ProjectRole::Member)
            .await
            .unwrap_err(),
        ProjectsError::Forbidden
    );
}
