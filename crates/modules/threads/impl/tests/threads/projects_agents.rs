//! Threads' agents and the rollout gate (PJ5 T6): a thread's and a loop run's grant is bound to its
//! project, the grants issued before projects are bound by a one-time pass, and the module
//! reports adoption.

use serde_json::json;
use uuid::Uuid;
use wrapt_identity::AgentGrant;
use wrapt_projects_api::DEFAULT_PROJECT_ID;
use wrapt_threads::grants;

use super::loop_runs::{RUN, spec, start};
use super::support::*;

async fn live_grant(fx: &Fx, sandbox: &str) -> AgentGrant {
    fx.deps
        .identity
        .agent_grants()
        .latest_for_sandbox(&fx.system_cx(), sandbox)
        .await
        .unwrap()
}

async fn forget_project(fx: &Fx) {
    sqlx::query("UPDATE identity.agent_grant SET project_id = NULL")
        .execute(fx.test.admin())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_threads_grant_carries_the_threads_project() {
    let fx = Fx::new().await;
    let project = fx.pproject("Halcyon", &[("acme/app", "main")]).await;
    fx.service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "in a project", "project": project})),
        )
        .await
        .unwrap();
    fx.start("in the first project").await;
    assert_eq!(live_grant(&fx, "th-1").await.project_id, Some(project));
    assert_eq!(
        live_grant(&fx, "th-2").await.project_id,
        Some(DEFAULT_PROJECT_ID)
    );
}

#[tokio::test]
async fn a_loop_runs_grant_carries_the_loops_project_and_the_run_starts_there() {
    let fx = Fx::new().await;
    let project = fx.pproject("Shop", &[("acme/docs", "trunk")]).await;
    let mut s = spec(RUN);
    s.project = Some(project);
    s.machine = json!({"size": "4x16"});
    let key = start(&fx, s).await;
    assert_eq!(live_grant(&fx, "th-1").await.project_id, Some(project));
    let stored: Option<Uuid> =
        sqlx::query_scalar("SELECT platform_project_id FROM threads.thread WHERE number = 1")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(stored, Some(project));
    // The loop's project governs: its repos are the thread's, and the graph entity is in it.
    let repos: Vec<String> =
        sqlx::query_scalar("SELECT repo FROM threads.thread_repo ORDER BY repo")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(repos, ["acme/docs"]);
    let graph: Option<Uuid> = sqlx::query_scalar(
        "SELECT project_id FROM graph.entity WHERE prefix = 'TH' AND number = 1",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(graph, Some(project));
    assert_eq!(key, "TH-1");
}

/// PJ8e (ADR-0112 "In N+2 `machine.project` is ignored"): whatever a stored loop version's
/// `machine.project` holds, a legacy Threads project name or id, a platform project's id or slug,
/// or a name nothing has, the run starts in the owner's only project, copies no repos from it,
/// and the loop's own project (`spec.project`) is what governs.
#[tokio::test]
async fn a_machine_project_is_ignored_whether_it_resolves_or_not() {
    let fx = Fx::new().await;
    fx.bindings.bind(DEFAULT_PROJECT_ID, "acme/app", "main");
    let legacy = Uuid::now_v7();
    let shop = fx.pproject("Shop", &[("acme/docs", "trunk")]).await;
    let values = [
        json!("Website"),
        json!(legacy),
        json!(shop),
        json!("shop"),
        json!("nowhere"),
    ];
    for (i, value) in values.iter().enumerate() {
        let mut s = spec(&format!("L-6/run-{}", 100 + i));
        s.machine = json!({"project": value});
        start(&fx, s).await;
        let n = i64::try_from(i).unwrap() + 1;
        let stored: Option<Uuid> =
            sqlx::query_scalar("SELECT platform_project_id FROM threads.thread WHERE number = $1")
                .bind(n)
                .fetch_one(fx.test.admin())
                .await
                .unwrap();
        assert_eq!(stored, Some(DEFAULT_PROJECT_ID), "{value}");
        assert_eq!(
            live_grant(&fx, &format!("th-{n}")).await.project_id,
            Some(DEFAULT_PROJECT_ID),
            "{value}"
        );
    }
    // No repos came from any machine project.
    let repos: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.thread_repo")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(repos, 0);
    // The loop's own project still governs next to a machine project that names another one.
    let mut s = spec("L-6/run-200");
    s.project = Some(shop);
    s.machine = json!({"project": "Website"});
    start(&fx, s).await;
    let stored: Option<Uuid> =
        sqlx::query_scalar("SELECT platform_project_id FROM threads.thread WHERE number = 6")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(stored, Some(shop));
    let repos: Vec<String> =
        sqlx::query_scalar("SELECT repo FROM threads.thread_repo ORDER BY repo")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(repos, ["acme/docs"]);
}

#[tokio::test]
async fn grants_issued_before_projects_are_bound_once_and_renewal_keeps_the_binding() {
    let fx = Fx::new().await;
    let project = fx.pproject("Halcyon", &[]).await;
    fx.service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "a", "project": project})),
        )
        .await
        .unwrap();
    fx.start("b").await;
    // What a release before PJ5 left behind: grants with no project.
    forget_project(&fx).await;
    assert_eq!(live_grant(&fx, "th-1").await.project_id, None);
    let summary = grants::bind_live_grants(&fx.deps).await.unwrap();
    assert_eq!(
        (summary.bound, summary.already, summary.skipped),
        (2, 0, false)
    );
    assert_eq!(live_grant(&fx, "th-1").await.project_id, Some(project));
    assert_eq!(
        live_grant(&fx, "th-2").await.project_id,
        Some(DEFAULT_PROJECT_ID)
    );
    // One time: the marker is written and a second pass reads nothing.
    assert!(grants::grants_bound(&fx.deps).await.unwrap());
    let again = grants::bind_live_grants(&fx.deps).await.unwrap();
    assert!(again.skipped);
    // A binding is never rewritten by a pass.
    sqlx::query("DELETE FROM threads.migration_state WHERE key = $1")
        .bind(grants::GRANTS_BOUND_MARKER)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let rerun = grants::bind_live_grants(&fx.deps).await.unwrap();
    assert_eq!((rerun.bound, rerun.already), (0, 2));
    // Renewal changes only the expiry; rotation issues from the thread's project.
    let first = live_grant(&fx, "th-1").await;
    fx.advance(8 * 3600);
    grants::renew(&fx.deps).await.unwrap();
    let renewed = live_grant(&fx, "th-1").await;
    assert_eq!((renewed.id, renewed.project_id), (first.id, Some(project)));
    let mut rotated = false;
    for _ in 0..100 {
        fx.advance(2 * 3600);
        if grants::renew(&fx.deps).await.unwrap().rotated >= 1 {
            rotated = true;
            break;
        }
    }
    assert!(rotated);
    let next = live_grant(&fx, "th-1").await;
    assert_ne!(next.id, first.id);
    assert_eq!(next.project_id, Some(project));
}

#[tokio::test]
async fn the_module_reports_adoption_only_when_the_work_is_done() {
    let fx = Fx::new().await;
    let report = wrapt_threads::adoption::module_adoption(fx.deps.clone());
    assert_eq!(report.module(), "threads");
    fx.start("a").await;
    // A thread and its graph row that the backfills have not reached.
    // pre-contract shape: the job still serves held tables and resumability.
    sqlx::query("ALTER TABLE threads.thread ALTER COLUMN platform_project_id DROP NOT NULL")
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE threads.thread SET platform_project_id = NULL")
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE graph.entity SET project_id = NULL WHERE prefix = 'TH'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    forget_project(&fx).await;
    assert!(
        !report.project_adopted().await.unwrap(),
        "the job has not run"
    );
    assert_eq!(report.count_unscoped().await.unwrap(), 2);
    wrapt_threads::migrate_projects::run(&fx.deps)
        .await
        .unwrap();
    assert!(report.project_adopted().await.unwrap());
    assert_eq!(report.count_unscoped().await.unwrap(), 0);
    assert_eq!(
        live_grant(&fx, "th-1").await.project_id,
        Some(DEFAULT_PROJECT_ID)
    );
}

#[tokio::test]
async fn before_the_app_wires_threads_the_report_says_not_ready() {
    let late = wrapt_threads::LateThreads::new();
    let report = late.adoption();
    assert!(report.project_adopted().await.is_err());
    assert!(report.count_unscoped().await.is_err());
}
