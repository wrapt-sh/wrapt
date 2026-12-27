//! `ResourceRouter::projects_for` (PJ1b T8): the reverse lookup of resource bindings. Empty while
//! isolation is off, every active project that binds a shared repo once it is on, an unrelated repo
//! gives none, archived projects are left out. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::World;
use wrapt_projects_api::{
    DEFAULT_PROJECT_ID, NewProject, NewResource, ProjectId, ProjectsService, ResourceRouter,
};

fn repo(name: &str) -> NewResource {
    NewResource {
        kind: "github_repo".into(),
        external_id: name.into(),
        connection_id: None,
        label: None,
        config: None,
    }
}

fn project(slug: &str, name: &str) -> NewProject {
    NewProject {
        slug: slug.to_owned(),
        name: name.to_owned(),
        description: String::new(),
        currency: None,
    }
}

#[tokio::test]
async fn nothing_is_routed_while_isolation_is_off() {
    let w = World::new().await;
    let default = ProjectId::from_uuid(DEFAULT_PROJECT_ID);
    w.projects
        .bind_resource(&w.admin(), default, repo("acme/web"))
        .await
        .unwrap();
    assert!(
        w.projects
            .projects_for("github_repo", "acme/web")
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_shared_repo_routes_to_every_active_project_that_binds_it() {
    let w = World::new().await;
    w.force_isolation().await;
    let default = ProjectId::from_uuid(DEFAULT_PROJECT_ID);
    let halcyon = w
        .projects
        .create(&w.admin(), project("halcyon", "Halcyon"))
        .await
        .unwrap();
    let borealis = w
        .projects
        .create(&w.admin(), project("borealis", "Borealis"))
        .await
        .unwrap();
    for target in [default, halcyon.id] {
        w.projects
            .bind_resource(&w.admin(), target, repo("acme/web"))
            .await
            .unwrap();
    }
    w.projects
        .bind_resource(&w.admin(), borealis.id, repo("acme/other"))
        .await
        .unwrap();

    let mut want = vec![default, halcyon.id];
    want.sort_by_key(wrapt_projects_api::ProjectId::as_uuid);
    assert_eq!(
        w.projects
            .projects_for("github_repo", "acme/web")
            .await
            .unwrap(),
        want
    );
    assert_eq!(
        w.projects
            .projects_for("github_repo", "acme/other")
            .await
            .unwrap(),
        vec![borealis.id],
        "an unrelated project gets only its own"
    );
    assert!(
        w.projects
            .projects_for("github_repo", "acme/unbound")
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        w.projects
            .projects_for("stripe_account", "acme/web")
            .await
            .unwrap()
            .is_empty(),
        "the kind is part of the key"
    );

    // An archived project takes no inbound writes.
    w.projects.archive(&w.admin(), halcyon.id).await.unwrap();
    assert_eq!(
        w.projects
            .projects_for("github_repo", "acme/web")
            .await
            .unwrap(),
        vec![default]
    );
}
