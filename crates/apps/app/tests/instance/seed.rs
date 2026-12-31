//! `wrapt_app::seed::run` (plan C2). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{TestApp, build_on, config, grant_platform_roles, sync_jobs};
use wrapt_app::ProcessRole;
use wrapt_app::seed::{self, Dataset, SeedError};
use wrapt_testkit::TestDb;

async fn app(settings: &[(&str, &str)], role: ProcessRole) -> TestApp {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let config = config(&test, settings);
    build_on(test, config, role, vec![]).await
}

async fn users(t: &TestApp) -> Vec<(String, String)> {
    sqlx::query_as("SELECT handle, role FROM identity.\"user\" WHERE NOT is_system ORDER BY handle")
        .fetch_all(t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn sample_creates_maya_and_tom_and_is_idempotent() {
    let t = app(&[], ProcessRole::Server).await;
    sync_jobs(&t).await;
    seed::run(&t.app, Dataset::Sample).await.unwrap();
    let first = users(&t).await;
    assert!(
        first.iter().any(|(h, r)| h == "@maya" && r == "admin"),
        "{first:?}"
    );
    assert!(
        first.iter().any(|(h, r)| h == "@tom" && r == "member"),
        "{first:?}"
    );

    seed::run(&t.app, Dataset::Sample).await.unwrap();
    assert_eq!(users(&t).await, first);
}

#[tokio::test]
async fn the_sample_users_sign_in_with_their_fixture_passwords() {
    let t = app(&[], ProcessRole::Server).await;
    sync_jobs(&t).await;
    seed::run(&t.app, Dataset::Sample).await.unwrap();
    let http = support::http_app(&t);
    let cookie = support::sign_in(&http, support::MAYA).await;
    assert!(cookie.starts_with("wrapt_session="), "{cookie}");
}

#[tokio::test]
async fn seeding_is_refused_outside_development() {
    // The environment name is changed on an app built for development.
    let mut t = app(&[], ProcessRole::Server).await;
    t.app.platform.env_name = "staging".to_owned();
    let error = seed::run(&t.app, Dataset::Sample).await.unwrap_err();
    assert!(matches!(error, SeedError::NotDevelopment { .. }), "{error}");
}

#[tokio::test]
async fn a_failing_module_seeder_fails_the_run() {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let config = config(&test, &[]);
    let boom: support::Adapter = Box::new(|app| {
        app.seeder("boom", |_, _| Box::pin(async { Err("no luck".to_owned()) }));
    });
    let t = build_on(test, config, ProcessRole::Server, vec![boom]).await;
    sync_jobs(&t).await;
    let error = seed::run(&t.app, Dataset::Sample).await.unwrap_err();
    assert!(
        matches!(&error, SeedError::Module { module, message } if module == "boom" && message == "no luck"),
        "{error}"
    );
    if cfg!(not(feature = "bundled-plugins")) {
        return;
    }
    // The seeders before it ran, in registration order.
    let tasks: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tasks.task WHERE idempotency_key NOT LIKE 'crm:next_action:%' AND created_via->>'component' IS DISTINCT FROM 'meetings'",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    assert_eq!(tasks, 15);
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn tasks_seed_covers_the_catalog_workflow_links_and_privacy_once_in_a_worker() {
    use serde_json::Value;
    use wrapt_core::Actor;
    let t = app(&[], ProcessRole::Worker).await;
    // The shell's email consumer enqueues `shell.deliver` for the seeded assignments, which
    // needs the queue rows the startup reconcile writes.
    let sync_cx = wrapt_core::Ctx::system("test", t.clock.clone());
    t.app
        .jobs
        .sync(t.test.db(), &sync_cx, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    seed::run(&t.app, Dataset::Sample).await.unwrap();
    let rows:Vec<(uuid::Uuid,String,String,String,Value,String)>=sqlx::query_as("SELECT t.id,t.type_key,t.status,t.visibility,t.created_via,u.handle FROM tasks.task t JOIN identity.\"user\" u ON u.id=t.created_by WHERE t.idempotency_key NOT LIKE 'crm:next_action:%' AND t.created_via->>'component' IS DISTINCT FROM 'meetings' ORDER BY t.number").fetch_all(t.test.admin()).await.unwrap();
    assert_eq!(rows.len(), 15);
    let types: std::collections::BTreeSet<_> = rows.iter().map(|r| r.1.as_str()).collect();
    assert_eq!(
        types,
        ["ab", "dev", "harness", "infra", "mkt", "sales"]
            .into_iter()
            .collect()
    );
    let statuses: std::collections::BTreeSet<_> = rows.iter().map(|r| r.2.as_str()).collect();
    assert_eq!(
        statuses,
        [
            "backlog",
            "todo",
            "in_progress",
            "in_review",
            "done",
            "canceled",
            "suggested"
        ]
        .into_iter()
        .collect()
    );
    assert_eq!(rows.iter().filter(|r| r.3 == "restricted").count(), 1);
    assert!(rows.iter().all(|r| r.5 == "@maya"));
    assert_eq!(rows.iter().filter(|r| r.2 == "suggested").count(), 2);
    for row in rows.iter().filter(|r| r.2 == "suggested") {
        let actor: Actor = serde_json::from_value(row.4.clone()).unwrap();
        assert!(matches!(actor, Actor::System { .. }));
    }
    let shape:(i64,i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM tasks.task WHERE parent_id=(SELECT id FROM tasks.task WHERE idempotency_key='seed:tasks:1')), (SELECT count(*) FROM tasks.relation WHERE kind='blocks'), (SELECT count(*) FROM tasks.task WHERE status='suggested' AND source_ref IS NOT NULL AND created_via->>'component' IS DISTINCT FROM 'meetings'), (SELECT count(*) FROM tasks.task_label)").fetch_one(t.test.admin()).await.unwrap();
    assert_eq!((shape.0, shape.1, shape.2), (2, 1, 2));
    assert!(shape.3 > 0);
    let before: Vec<(uuid::Uuid, i64, String)> =
        sqlx::query_as("SELECT id,version,idempotency_key FROM tasks.task WHERE idempotency_key NOT LIKE 'crm:next_action:%' AND created_via->>'component' IS DISTINCT FROM 'meetings' ORDER BY number")
            .fetch_all(t.test.admin())
            .await
            .unwrap();
    assert_eq!(
        before.iter().map(|r| r.2.clone()).collect::<Vec<_>>(),
        (1..=15)
            .map(|n| format!("seed:tasks:{n}"))
            .collect::<Vec<_>>()
    );
    let events_before: i64 =
        sqlx::query_scalar("SELECT count(*) FROM events.outbox WHERE type LIKE 'tasks.%'")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    seed::run(&t.app, Dataset::Sample).await.unwrap();
    let after: Vec<(uuid::Uuid, i64, String)> =
        sqlx::query_as("SELECT id,version,idempotency_key FROM tasks.task WHERE idempotency_key NOT LIKE 'crm:next_action:%' AND created_via->>'component' IS DISTINCT FROM 'meetings' ORDER BY number")
            .fetch_all(t.test.admin())
            .await
            .unwrap();
    assert_eq!(after, before);
    let events_after: i64 =
        sqlx::query_scalar("SELECT count(*) FROM events.outbox WHERE type LIKE 'tasks.%'")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!(events_after, events_before);
    let report = wrapt_testkit::events::drain(&t.app.platform.events, &t.app.platform.db)
        .await
        .unwrap();
    assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn loops_seed_creates_an_active_digest_once() {
    let t = app(&[], ProcessRole::Server).await;
    sync_jobs(&t).await;
    seed::run(&t.app, Dataset::Sample).await.unwrap();
    let rows: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT 'L-' || l.number, l.name, l.status, u.handle FROM loops.loop l \
         JOIN identity.\"user\" u ON u.id = l.owner_id ORDER BY l.number",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    // The digest's body is registered, so its seeded loop is published and active.
    assert_eq!(
        rows,
        [(
            "L-1".to_owned(),
            "Weekly work digest".to_owned(),
            "active".to_owned(),
            "@maya".to_owned()
        )]
    );
    // The digest points at a real Notes space the seed admin can see.
    let space: String = sqlx::query_scalar(
        "SELECT v.inputs->>'space' FROM loops.loop_version v JOIN loops.loop l ON l.id = v.loop_id \
         WHERE l.number = 1",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    let known: i64 = sqlx::query_scalar("SELECT count(*) FROM notes.space WHERE id = $1::uuid")
        .bind(&space)
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(known, 1);
    let events: i64 =
        sqlx::query_scalar("SELECT count(*) FROM events.outbox WHERE type = 'loops.loop.created'")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!(events, 1);

    seed::run(&t.app, Dataset::Sample).await.unwrap();
    let again: i64 = sqlx::query_scalar("SELECT count(*) FROM loops.loop")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(again, 1);
}

/// CP3b: a fresh development database is migrated, seeded and then started (`dev/e2e.sh`, every
/// new dev setup). The seed writes CRM deal amounts, so it must initialize the first project's
/// currency first, or the start-up refusal for "amounts before an initialized currency" would
/// stop every fresh database.
#[tokio::test]
async fn a_seeded_fresh_database_passes_the_start_up_checks() {
    let t = app(&[], ProcessRole::Server).await;
    sync_jobs(&t).await;
    seed::run(&t.app, Dataset::Sample).await.unwrap();
    if cfg!(feature = "bundled-plugins") {
        let amounts: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM crm.deal WHERE value_cents IS NOT NULL OR value_one_time_cents IS NOT NULL",
        )
        .fetch_one(t.test.admin())
        .await
        .unwrap();
        assert!(amounts > 0, "the seed stores CRM deal amounts");
    }
    let initialized: bool = sqlx::query_scalar(
        "SELECT currency_initialized FROM projects.project WHERE slug = 'default'",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    assert!(
        initialized,
        "the seed initialized the first project's currency"
    );
    t.app.startup_checks(None).await.unwrap();
}
