//! The development seed of the metric catalog (DT4b B7): PA-FR-25's drafts, created through the
//! catalog service and safe to run twice. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{TestApp, build_on, config, grant_platform_roles, sync_jobs};
use wrapt_app::ProcessRole;
use wrapt_app::seed::{self, Dataset};
use wrapt_testkit::TestDb;

async fn app() -> TestApp {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let config = config(&test, &[]);
    let t = build_on(test, config, ProcessRole::Server, vec![]).await;
    sync_jobs(&t).await;
    t
}

async fn metrics(t: &TestApp) -> Vec<(String, String, String, String, i32, String)> {
    sqlx::query_as(
        "SELECT m.key, m.slug, m.name, m.status, m.current_version, u.handle
         FROM analytics.metric m JOIN identity.\"user\" u ON u.id = m.owner_id ORDER BY m.slug",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn the_seed_creates_the_initial_drafts_and_runs_twice_without_changes() {
    let t = app().await;
    seed::run(&t.app, Dataset::Sample).await.unwrap();
    let expected = wrapt_analytics::initial_definitions().unwrap();
    // Revenue's seeder adds its own drafts (DT7c); this test counts the catalog's initial ones.
    let first: Vec<_> = metrics(&t)
        .await
        .into_iter()
        .filter(|m| expected.iter().any(|spec| spec.slug == m.1))
        .collect();
    assert_eq!(first.len(), expected.len(), "{first:?}");
    // The neutral namespace and slugs of the demo pack's catalog.
    let namespaces: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT namespace FROM analytics.metric WHERE source <> 'revenue'",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    assert_eq!(namespaces, ["demo"]);
    for slug in [
        "items_created_per_week",
        "item_completion_rate",
        "app_installs_per_quickstart_visitor",
    ] {
        assert!(first.iter().any(|m| m.1 == slug), "{slug}");
    }
    for old in [
        "imports_per_week",
        "quality_check_pass_rate",
        "cli_installs_per_quickstart_visitor",
    ] {
        assert!(first.iter().all(|m| m.1 != old), "{old}");
    }
    assert!(
        first
            .iter()
            .all(|m| m.3 == "draft" && m.4 == 1 && m.5 == "@maya"),
        "{first:?}"
    );
    for spec in &expected {
        let row = first.iter().find(|m| m.1 == spec.slug).unwrap();
        assert_eq!(row.2, spec.name);
    }

    // A person renames one; a second run creates nothing and leaves it alone.
    sqlx::query("UPDATE analytics.metric SET name = 'Renamed by hand' WHERE slug = 'visitors'")
        .execute(t.test.admin())
        .await
        .unwrap();
    let renamed = metrics(&t).await;
    seed::run(&t.app, Dataset::Sample).await.unwrap();
    assert_eq!(metrics(&t).await, renamed);
}
