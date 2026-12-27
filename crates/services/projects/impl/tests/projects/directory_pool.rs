//! The registry answers `ProjectDirectory` lookups from its own pool (PJ8i): a request that holds
//! every main-pool connection (each waiting for its lookup) must still get an answer.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::{Duration, Instant};

use support::World;
use wrapt_projects_api::{DEFAULT_PROJECT_ID, ProjectDirectory, ProjectsError};

async fn hold_main_pool(w: &World) -> Vec<sqlx::pool::PoolConnection<sqlx::Postgres>> {
    let max = w.db.pool().options().get_max_connections();
    let mut held = Vec::new();
    for _ in 0..max {
        held.push(w.db.pool().acquire().await.unwrap());
    }
    held
}

#[tokio::test]
async fn lookups_answer_while_the_main_pool_is_exhausted() {
    let w = World::new().await;
    // Isolation on, two projects and members, so `memberships` and `is_project_admin` query.
    let t = w.two_projects().await;
    let (alpha, beta) = (t.alpha.as_uuid(), t.beta.as_uuid());
    let _held = hold_main_pool(&w).await;
    let started = Instant::now();
    assert!(
        w.projects
            .find(&DEFAULT_PROJECT_ID.to_string())
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(w.projects.find_many(&[alpha, beta]).await.unwrap().len(), 2);
    let sam = w
        .projects
        .memberships(t.both_member.as_uuid())
        .await
        .unwrap();
    assert!(sam.isolation_on);
    assert_eq!(sam.projects.len(), 2);
    assert!(
        !w.projects
            .is_project_admin(t.both_member.as_uuid(), alpha)
            .await
            .unwrap()
    );
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn an_exhausted_lookup_pool_fails_fast_with_unavailable() {
    let w = World::new().await;
    let max = w.lookup_db.pool().options().get_max_connections();
    let mut held = Vec::new();
    for _ in 0..max {
        held.push(w.lookup_db.pool().acquire().await.unwrap());
    }
    let started = Instant::now();
    let err = w
        .projects
        .find(&DEFAULT_PROJECT_ID.to_string())
        .await
        .unwrap_err();
    assert!(matches!(err, ProjectsError::Unavailable), "{err:?}");
    assert!(started.elapsed() < Duration::from_secs(5));
}
