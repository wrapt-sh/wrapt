//! Why `:activateIsolation` could never succeed (2026-11-16): the phantom `mail` module key, the
//! entities a retired module left behind, and platform backfills that ran before the module jobs
//! they depend on. Seeds a development database, puts it into the state a database has after the
//! project migrations, runs the jobs the way the nightly schedule does, and activates isolation.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::json;
use support::settings::{Browser, SettingsApi};
use support::spec::Spec;
use wrapt_app::seed::{self, Dataset};
use wrapt_jobs::JobDraft;
use wrapt_projects_api::DEFAULT_PROJECT_ID;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

const ACTIVATE: &str = "/api/v1/projects:activateIsolation";

/// A seeded development app, as `wrapt-server seed` leaves it.
async fn seeded_api() -> SettingsApi {
    let t = support::app_with(vec![]).await;
    support::sync_jobs(&t).await;
    seed::run(&t.app, Dataset::Sample).await.unwrap();
    t.app.startup_checks(None).await.unwrap();
    let app = support::http_app(&t);
    let spec = Spec::new(&wrapt_app::http::document(&t.app).unwrap());
    let maya = Browser::login(&t, &app, support::MAYA).await;
    let tom = Browser::login(&t, &app, support::TOM).await;
    SettingsApi {
        t,
        app,
        spec,
        maya,
        tom,
    }
}

/// The platform tables' copies as a migration run leaves them on a database that had rows before
/// the columns: no project on search documents, activity, inbox items and proposals.
async fn clear_platform_copies(api: &SettingsApi) {
    let admin = api.t.test.admin();
    for statement in [
        "UPDATE search.document SET project_id = NULL",
        "UPDATE events.activity SET project_id = NULL",
        "UPDATE shell.inbox_item SET project_id = NULL",
        "UPDATE shell.proposal SET project_id = NULL",
    ] {
        sqlx::query(statement).execute(admin).await.unwrap();
    }
}

/// The entity the retired Samples module left in graph: its `SMP` prefix row stays in a database
/// that had the module (ADR-0003), and the entity has no project.
async fn insert_retired_sample(api: &SettingsApi) {
    let admin = api.t.test.admin();
    sqlx::query(
        "INSERT INTO graph.prefix VALUES ('SMP', 'samples', 'sample', false, '{}') \
         ON CONFLICT DO NOTHING",
    )
    .execute(admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility) \
         VALUES ($1, 'SMP', 1, 'samples', 'sample', 'Fictional sample', 'org')",
    )
    .bind(uuid::Uuid::now_v7())
    .execute(admin)
    .await
    .unwrap();
}

/// Seed switches isolation on only when no module is unready (ADR-0112, "on by default"), so a
/// phantom `mail` module key that never reports would leave the seeded database off and make this
/// call a 409 naming `mail:not_reported`. It answers 200 for the already-on workspace instead.
#[tokio::test]
async fn mail_is_not_a_switchable_module() {
    let api = seeded_api().await;
    let (body, _) = api
        .check(api.maya.request("POST", ACTIVATE, None), 200)
        .await;
    assert_eq!(body["isolation_on"], true, "seed activated it: {body}");
    assert!(
        body["not_ready"].as_array().is_none_or(Vec::is_empty),
        "no module can ever report `mail`: {body}"
    );
    assert!(!wrapt_app::SWITCHABLE.contains(&"mail"));
}

#[tokio::test]
async fn the_start_up_pass_gives_a_retired_modules_entity_the_first_project() {
    let api = seeded_api().await;
    insert_retired_sample(&api).await;
    api.t.app.startup_checks(None).await.unwrap();
    let project: Option<uuid::Uuid> =
        sqlx::query_scalar("SELECT project_id FROM graph.entity WHERE module = 'samples'")
            .fetch_one(api.t.test.admin())
            .await
            .unwrap();
    assert_eq!(project, Some(DEFAULT_PROJECT_ID));
}

/// The jobs the nightly schedule runs for projects, in the order their cron fires them.
fn nightly_project_jobs(api: &SettingsApi) -> Vec<&'static str> {
    let mut jobs: Vec<(u32, &'static str)> = api
        .t
        .app
        .jobs
        .schedules()
        .into_iter()
        .filter(|s| s.name.contains("project"))
        .map(|s| (minute_of_day(s.cron), s.name))
        .collect();
    jobs.sort_by_key(|(at, _)| *at);
    jobs.into_iter().map(|(_, name)| name).collect()
}

/// `M H * * *` as a minute of the day; a cron that fires every minute sorts first.
fn minute_of_day(cron: &str) -> u32 {
    let mut parts = cron.split_whitespace();
    let (m, h) = (parts.next().unwrap(), parts.next().unwrap());
    match (m.parse::<u32>(), h.parse::<u32>()) {
        (Ok(m), Ok(h)) => h * 60 + m,
        _ => 0,
    }
}

#[tokio::test]
async fn the_platform_backfills_run_after_every_module_backfill() {
    let api = seeded_api().await;
    let platform = [
        "search.project_sync",
        "inbox.project_backfill",
        "shell.proposal_project_backfill",
        "events.activity_project_backfill",
    ];
    let order = nightly_project_jobs(&api);
    let last_module = order
        .iter()
        .rposition(|n| !platform.contains(n))
        .expect("module jobs");
    let first_platform = order
        .iter()
        .position(|n| platform.contains(n))
        .expect("platform jobs");
    let at = |name: &str| order.iter().position(|n| *n == name).unwrap();
    assert!(
        at("shell.proposal_project_backfill") < at("search.project_sync")
            && at("search.project_sync") < at("inbox.project_backfill")
            && at("inbox.project_backfill") < at("events.activity_project_backfill"),
        "proposals stamp their graph rows first, then search and inbox, then activity: {order:?}"
    );
    assert!(
        last_module < first_platform,
        "the platform copies read the graph's project, which the module jobs write: {order:?}"
    );
}

#[tokio::test]
async fn the_nightly_jobs_run_once_in_order_and_isolation_activates() {
    let api = seeded_api().await;
    // The database after the project migrations: every graph row and copy lacks its project, and
    // a retired module left an entity.
    sqlx::query("UPDATE graph.entity SET project_id = NULL")
        .execute(api.t.test.admin())
        .await
        .unwrap();
    clear_platform_copies(&api).await;
    insert_retired_sample(&api).await;
    api.t.app.startup_checks(None).await.unwrap();

    let platform = &api.t.app.platform;
    let jobs = platform.late_jobs.get().unwrap();
    let cx = wrapt_core::Ctx::system("test", platform.clock.clone());
    for kind in nightly_project_jobs(&api) {
        let mut tx = wrapt_db::Tx::begin(api.t.test.db(), wrapt_shell::SCHEMA, &cx)
            .await
            .unwrap();
        jobs.enqueue(&mut tx, JobDraft::new(kind, &json!({})))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let report = drain_until_idle(&api.t.app.jobs, api.t.test.db(), DrainOptions::new())
            .await
            .unwrap();
        assert_eq!(report.discarded, 0, "{kind}: {report:?}");
    }

    let (body, _) = api
        .check(api.maya.request("POST", ACTIVATE, None), 200)
        .await;
    assert_eq!(body["isolation_on"], true, "one run of each job: {body}");
}
