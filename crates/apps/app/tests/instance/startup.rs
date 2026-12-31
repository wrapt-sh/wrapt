//! The startup checks (plan B3, D9). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::build::of_this_build;
use support::{
    TestApp, app_with, build_on, config, create_fixture_sequences, grant_platform_roles, widgets,
};
use wrapt_app::{ProcessRole, StartupProblem};
use wrapt_core::Ctx;
use wrapt_db::Schema;
use wrapt_db::migrate::{VersionCheckError, VersionProblem};
use wrapt_jobs::{Generation, JobsError};
use wrapt_testkit::TestDb;

async fn sync_jobs(t: &TestApp) {
    let cx = Ctx::system("test", t.clock.clone());
    t.app
        .jobs
        .sync(t.test.db(), &cx, Generation(1))
        .await
        .unwrap();
}

/// A migrated database with the widgets fixture module, its key sequences and the platform
/// grants, as `wrapt-server migrate` leaves a real one (jobs not yet synced).
async fn ready() -> TestApp {
    let t = app_with(vec![widgets()]).await;
    create_fixture_sequences(&t.test).await;
    t
}

#[tokio::test]
async fn a_migrated_database_passes_once_jobs_are_synced() {
    let t = ready().await;
    // Before `sync` the queue rows are missing: `Jobs::check` refuses and nothing else does.
    let error = t.app.startup_checks(None).await.unwrap_err();
    assert_eq!(error.problems.len(), 1, "{error}");
    assert!(
        matches!(
            &error.problems[0],
            StartupProblem::JobsReconcile(JobsError::NotReconciled { .. })
        ),
        "{error}"
    );

    sync_jobs(&t).await;
    t.app.startup_checks(None).await.unwrap();
    // Running the checks twice is the same: sync_registry is idempotent.
    t.app.startup_checks(None).await.unwrap();
}

#[tokio::test]
async fn a_database_migrated_by_the_deploy_step_passes_with_the_tasks_module() {
    // Every registered migrator, applied by `wrapt-server migrate`'s own code path: the module's
    // schema, the derived grants and the `T` key sequence come from its migrations alone.
    let test = TestDb::empty().await.unwrap();
    let cfg = config(&test, &[]);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    wrapt_app::migrate::run(&t.app, Some(1)).await.unwrap();
    t.app.startup_checks(None).await.unwrap();
    if cfg!(not(feature = "bundled-plugins")) {
        return;
    }

    let sequence = wrapt_core::refs::keyseq::sequence_name(wrapt_tasks_api::PREFIX);
    let (schema, name) = sequence.split_once('.').unwrap();
    let found: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relkind = 'S' AND n.nspname = $1 AND c.relname = $2",
    )
    .bind(schema)
    .bind(name)
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    assert_eq!(found, 1, "the T key sequence {sequence}");
    let usage: bool =
        sqlx::query_scalar("SELECT has_sequence_privilege('harness_tasks', $1::text, 'USAGE')")
            .bind(&sequence)
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert!(usage, "harness_tasks can use {sequence}");
}

#[tokio::test]
async fn a_worker_with_queues_checks_only_those_queues() {
    let t = ready().await;
    let error = t
        .app
        .startup_checks(Some(&["maintenance"]))
        .await
        .unwrap_err();
    match &error.problems[..] {
        [StartupProblem::JobsReconcile(JobsError::NotReconciled { missing })] => {
            assert_eq!(missing, &["maintenance"], "{error}");
        }
        other => panic!("unexpected problems {other:?}"),
    }
    sync_jobs(&t).await;
    t.app.startup_checks(Some(&["maintenance"])).await.unwrap();
}

#[tokio::test]
async fn an_unmigrated_database_is_not_migrated_for_every_platform_schema() {
    let test = TestDb::empty().await.unwrap();
    let cfg = config(&test, &[]);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    let error = t.app.startup_checks(None).await.unwrap_err();
    assert_eq!(error.problems.len(), 1, "{error}");
    let StartupProblem::Versions(VersionCheckError::NotReady { problems }) = &error.problems[0]
    else {
        panic!("expected the version check, got {error}");
    };
    let mut missing: Vec<&str> = problems
        .iter()
        .map(|p| match p {
            VersionProblem::NotMigrated { schema, .. } => schema.as_str(),
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    missing.sort_unstable();
    assert_eq!(
        missing,
        of_this_build(&[
            "ai",
            "analytics",
            "api",
            "audit",
            "boards",
            "campaigns",
            "console",
            "crm",
            "directory",
            "events",
            "experiments",
            "files",
            "graph",
            "identity",
            "integrations",
            "jobs",
            "loops",
            "mail",
            "meetings",
            "notes",
            "outreach",
            "plugins",
            "privacy",
            "product",
            "projects",
            "relocation",
            "revenue",
            "search",
            "settings",
            "shell",
            "tasks",
            "threads",
            "web",
            "wrapt_api_v1",
            "wrapt_foundation_v1"
        ])
    );
    assert!(
        error.to_string().contains("wrapt-server migrate"),
        "{error}"
    );
}

#[tokio::test]
async fn a_missing_settings_audit_grant_fails_startup() {
    let t = ready().await;
    sync_jobs(&t).await;
    sqlx::raw_sql("REVOKE INSERT ON audit.entry FROM harness_settings")
        .execute(t.test.admin())
        .await
        .unwrap();
    let error = t
        .app
        .startup_checks(None)
        .await
        .expect_err("settings must be able to audit");
    assert!(error.problems.iter().any(|p| matches!(p, StartupProblem::Events(e)
        if e.problems.iter().any(|p| p.to_string() == "role harness_settings lacks INSERT on audit.entry"))), "{error}");
    grant_platform_roles(&t.test).await;
    t.app.startup_checks(None).await.unwrap();
}

#[tokio::test]
async fn missing_identity_events_grants_are_named_and_the_deploy_step_grants_fix_them() {
    // Migrated like the test template is, but without the platform grants `migrate` adds.
    let test = TestDb::new().await.unwrap();
    let cfg = config(&test, &[]);
    let t = build_on(test, cfg, ProcessRole::Server, vec![widgets()]).await;
    create_fixture_sequences(&t.test).await;
    sync_jobs(&t).await;

    let error = t.app.startup_checks(None).await.unwrap_err();
    assert_eq!(error.problems.len(), 1, "{error}");
    let StartupProblem::Events(events) = &error.problems[0] else {
        panic!("expected the events check, got {error}");
    };
    let named: Vec<String> = events.problems.iter().map(ToString::to_string).collect();
    for expected in [
        "role harness_identity lacks USAGE on schema events",
        "role harness_identity lacks USAGE on schema audit",
        "role harness_identity lacks INSERT on events.outbox",
        "role harness_identity lacks INSERT on audit.entry",
    ] {
        assert!(
            named.iter().any(|n| n == expected),
            "{expected} in {named:?}"
        );
    }

    grant_platform_roles(&t.test).await;
    t.app.startup_checks(None).await.unwrap();
}

#[tokio::test]
async fn a_module_schema_without_the_jobs_grants_has_its_missing_privileges_listed() {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    // The gadgets fixture carries the derived grants; take the platform ones away from its role
    // so it is as bare as a module whose migrations forgot `new-grants`.
    for statement in [
        "REVOKE ALL ON ALL TABLES IN SCHEMA jobs FROM harness_fx_gadgets",
        "REVOKE ALL ON ALL SEQUENCES IN SCHEMA jobs FROM harness_fx_gadgets",
        "REVOKE ALL ON SCHEMA jobs FROM harness_fx_gadgets",
        "REVOKE ALL ON ALL TABLES IN SCHEMA events FROM harness_fx_gadgets",
        "REVOKE ALL ON SCHEMA events FROM harness_fx_gadgets",
    ] {
        sqlx::raw_sql(statement)
            .execute(test.admin())
            .await
            .unwrap();
    }
    let cfg = config(&test, &[]);
    let t = build_on(
        test,
        cfg,
        ProcessRole::Server,
        vec![Box::new(|app| {
            // a module needs a migrator for its schema (plan D9)
            app.module("bare", Schema::new("fx_gadgets"))
                .migrations(wrapt_fixture_gadgets::migrator_spec());
        })],
    )
    .await;
    sync_jobs(&t).await;

    let error = t.app.startup_checks(None).await.unwrap_err();
    let jobs = error
        .problems
        .iter()
        .find_map(|p| match p {
            StartupProblem::JobsGrants(e) => Some(e),
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected the jobs grants check in {error}"));
    let named: Vec<String> = jobs.problems.iter().map(ToString::to_string).collect();
    assert!(
        named
            .iter()
            .any(|n| n == "role harness_fx_gadgets lacks USAGE on schema jobs"),
        "{named:?}"
    );
    assert!(
        named
            .iter()
            .any(|n| n.starts_with("role harness_fx_gadgets lacks ") && n.contains(" on jobs.")),
        "{named:?}"
    );
    // The events check lists the same role, so one run shows every module's gaps.
    assert!(
        error
            .problems
            .iter()
            .any(|p| matches!(p, StartupProblem::Events(_))),
        "{error}"
    );
}

#[tokio::test]
async fn a_service_schema_is_checked_for_grants_like_a_module_schema() {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    for statement in [
        "REVOKE ALL ON ALL TABLES IN SCHEMA jobs FROM harness_files",
        "REVOKE ALL ON ALL SEQUENCES IN SCHEMA jobs FROM harness_files",
        "REVOKE ALL ON SCHEMA jobs FROM harness_files",
        "REVOKE ALL ON ALL TABLES IN SCHEMA events FROM harness_files",
        "REVOKE ALL ON SCHEMA events FROM harness_files",
    ] {
        sqlx::raw_sql(statement)
            .execute(test.admin())
            .await
            .unwrap();
    }
    let cfg = config(&test, &[]);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    sync_jobs(&t).await;

    let error = t.app.startup_checks(None).await.unwrap_err();
    let jobs = error
        .problems
        .iter()
        .find_map(|p| match p {
            StartupProblem::JobsGrants(e) => Some(e),
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected the jobs grants check in {error}"));
    let named: Vec<String> = jobs.problems.iter().map(ToString::to_string).collect();
    assert!(
        named
            .iter()
            .any(|n| n == "role harness_files lacks USAGE on schema jobs"),
        "{named:?}"
    );
    assert!(
        error
            .problems
            .iter()
            .any(|p| matches!(p, StartupProblem::Events(_))),
        "{error}"
    );
}
