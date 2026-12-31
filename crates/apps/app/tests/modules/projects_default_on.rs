//! Multi-project by default (plan `projects-default-on`, T4): the automatic one-time switch of
//! `projects.isolation` in the composed app: `activate_when_ready`, the scheduled job's pass and
//! `seed`. The module adoption reports are replaced by ready fakes and the platform's real
//! readiness checker is kept. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use support::settings::{BOOTSTRAP, SettingsApi};
use support::{TestApp, build_on, config, grant_platform_roles, sync_jobs};
use wrapt_app::ProcessRole;
use wrapt_app::seed::{self, Dataset};
use wrapt_app::{SWITCHABLE, activate_when_ready, auto_activate_job_pass};
use wrapt_core::Ctx;
use wrapt_projects::AutoActivation;
use wrapt_projects_api::{DEFAULT_PROJECT_ID, ModuleAdoption};
use wrapt_testkit::TestDb;

const ACTIVATE: &str = "/api/v1/projects:activateIsolation";

/// A module that reports ready.
struct Ready(&'static str);

#[async_trait]
impl ModuleAdoption for Ready {
    fn module(&self) -> &str {
        self.0
    }
    async fn project_adopted(&self) -> Result<bool, String> {
        Ok(true)
    }
    async fn count_unscoped(&self) -> Result<i64, String> {
        Ok(0)
    }
}

/// Replaces every switchable module's report with a ready one; the platform checker stays real.
fn make_ready(t: &TestApp) {
    for module in SWITCHABLE {
        t.app
            .platform
            .projects
            .register_adoption(Arc::new(Ready(module)));
    }
}

fn isolation(t: &TestApp) -> bool {
    t.app.platform.projects.isolation_on()
}

async fn activate_audits(t: &TestApp) -> Vec<Value> {
    sqlx::query_scalar("SELECT actor FROM audit.entry WHERE action = 'projects.isolation.activate'")
        .fetch_all(t.test.admin())
        .await
        .unwrap()
}

/// A graph entity with no project: a legacy row.
async fn leftover(t: &TestApp) {
    sqlx::query(
        "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility) \
         VALUES ($1, 'TH', 9001, 'threads', 'thread', 'Fictional leftover thread', 'org')",
    )
    .bind(uuid::Uuid::now_v7())
    .execute(t.test.admin())
    .await
    .unwrap();
}

async fn stamp(t: &TestApp) {
    let platform = &t.app.platform;
    let cx = Ctx::system("test", platform.clock.clone());
    platform
        .graph
        .backfill_project(
            &platform.db,
            wrapt_graph::SCHEMA,
            &cx,
            DEFAULT_PROJECT_ID,
            &[],
            0,
        )
        .await
        .unwrap();
}

fn names(outcome: &AutoActivation) -> Vec<String> {
    match outcome {
        AutoActivation::NotReady(items) => items.iter().map(|i| i.what.clone()).collect(),
        other => panic!("expected NotReady, got {other:?}"),
    }
}

/// A server app (with Maya and Tom signed in) made ready.
async fn ready_api() -> SettingsApi {
    let api = SettingsApi::new().await;
    make_ready(&api.t);
    let cx = Ctx::system("test", api.t.clock.clone());
    api.t
        .app
        .platform
        .graph
        .sync_registry(&api.t.app.platform.db, &cx)
        .await
        .unwrap();
    api
}

#[tokio::test]
async fn a_fresh_ready_workspace_switches_on_once_with_one_system_audit_entry() {
    let api = ready_api().await;
    let t = &api.t;
    assert!(!isolation(t));
    let outcome = activate_when_ready(&t.app.platform).await.unwrap();
    assert_eq!(outcome, AutoActivation::Activated);
    assert!(isolation(t));
    let (body, _) = api
        .check(api.maya.request("GET", BOOTSTRAP, None), 200)
        .await;
    assert_eq!(body["isolation"], true);
    let audits = activate_audits(t).await;
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0]["type"], json!("system"));
    assert_eq!(
        activate_when_ready(&t.app.platform).await.unwrap(),
        AutoActivation::AlreadyOn
    );
    assert_eq!(activate_audits(t).await.len(), 1);
}

#[tokio::test]
async fn a_leftover_row_keeps_it_off_until_it_is_stamped() {
    let api = ready_api().await;
    let t = &api.t;
    leftover(t).await;
    let outcome = activate_when_ready(&t.app.platform).await.unwrap();
    assert!(
        names(&outcome).contains(&"graph.entity".to_owned()),
        "{outcome:?}"
    );
    assert!(!isolation(t));
    assert!(activate_audits(t).await.is_empty());
    stamp(t).await;
    assert_eq!(
        activate_when_ready(&t.app.platform).await.unwrap(),
        AutoActivation::Activated
    );
    assert!(isolation(t));
    assert_eq!(
        activate_when_ready(&t.app.platform).await.unwrap(),
        AutoActivation::AlreadyOn
    );
    assert_eq!(activate_audits(t).await.len(), 1);
}

#[tokio::test]
async fn the_scheduled_job_pass_activates_when_ready_and_is_a_no_op_after() {
    let api = ready_api().await;
    let t = &api.t;
    let cx = Ctx::system("test", t.clock.clone());
    leftover(t).await;
    // Not ready is not an error: the job succeeds and retries on the next fire.
    auto_activate_job_pass(&t.app.platform.projects, &cx)
        .await
        .unwrap();
    assert!(!isolation(t));
    stamp(t).await;
    auto_activate_job_pass(&t.app.platform.projects, &cx)
        .await
        .unwrap();
    assert!(isolation(t));
    auto_activate_job_pass(&t.app.platform.projects, &cx)
        .await
        .unwrap();
    assert_eq!(activate_audits(t).await.len(), 1);
}

async fn seeded_app() -> TestApp {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let config = config(&test, &[]);
    let t = build_on(test, config, ProcessRole::Server, vec![]).await;
    make_ready(&t);
    sync_jobs(&t).await;
    t
}

async fn tasks_outside_default(t: &TestApp) -> (i64, i64) {
    let total: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks.task")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    let in_default: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tasks.task WHERE platform_project_id = $1")
            .bind(DEFAULT_PROJECT_ID)
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    (total, in_default)
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn seed_ends_on_and_a_second_seed_on_an_on_database_creates_in_default() {
    let t = seeded_app().await;
    seed::run(&t.app, Dataset::Sample).await.unwrap();
    assert!(isolation(&t), "the first seed ends with isolation on");
    let (total, in_default) = tasks_outside_default(&t).await;
    assert!(total > 0);
    assert_eq!(total, in_default);
    assert_eq!(activate_audits(&t).await.len(), 1);
    // The second run starts on: every create resolves to Default.
    seed::run(&t.app, Dataset::Sample).await.unwrap();
    assert!(isolation(&t));
    let (total, in_default) = tasks_outside_default(&t).await;
    assert_eq!(total, in_default);
    assert_eq!(activate_audits(&t).await.len(), 1);
}

#[tokio::test]
async fn activate_isolation_after_the_automatic_switch_is_a_no_op_and_stays_admin_only() {
    let api = ready_api().await;
    activate_when_ready(&api.t.app.platform).await.unwrap();
    let (body, _) = api
        .check(api.maya.request("POST", ACTIVATE, None), 200)
        .await;
    assert_eq!(body["isolation_on"], true);
    assert_eq!(body["activated_now"], false);
    api.problem(api.tom.request("POST", ACTIVATE, None), 403, "forbidden")
        .await;
    api.problem(
        api.maya.request(
            "PATCH",
            "/api/v1/admin/settings/projects.isolation",
            Some(json!({"value": false})),
        ),
        409,
        "projects.isolation_guarded",
    )
    .await;
    assert!(isolation(&api.t));
}

/// Supplementary: with the real module reporters the pass activates exactly when the gate is
/// clear, and otherwise leaves isolation off.
#[tokio::test]
async fn with_the_real_reporters_the_outcome_follows_readiness() {
    let api = SettingsApi::new().await;
    let t = &api.t;
    let outcome = activate_when_ready(&t.app.platform).await.unwrap();
    match outcome {
        AutoActivation::Activated => assert!(isolation(t)),
        AutoActivation::NotReady(items) => {
            assert!(!items.is_empty());
            assert!(!isolation(t));
        }
        AutoActivation::AlreadyOn => panic!("a fresh database starts off"),
    }
}

/// With the real reporters (no fakes) a freshly seeded database ends with isolation on;
/// this guards the seed path of a fresh dev or e2e database.
#[tokio::test]
async fn a_freshly_seeded_database_with_the_real_reporters_ends_on() {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let config = config(&test, &[]);
    let t = build_on(test, config, ProcessRole::Server, vec![]).await;
    sync_jobs(&t).await;
    seed::run(&t.app, Dataset::Sample).await.unwrap();
    let again = activate_when_ready(&t.app.platform).await.unwrap();
    assert!(
        isolation(&t),
        "a seeded fresh database should be on; the pass says {again:?}"
    );
}
