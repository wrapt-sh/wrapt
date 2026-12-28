//! `RevenueService::status` and `RevenueBuilds::data_through` against a real database: what the
//! status reads, and who may read it.

use uuid::Uuid;
#[allow(non_upper_case_globals)]
const Revenue: wrapt_core::principal::DataClass = wrapt_core::principal::DataClass::Revenue;
use wrapt_revenue_api::{BuildStatus, RevenueBuilds, RevenueError, RevenueService};

use crate::support::{World, admin, agent, guest, member};

async fn source(w: &World, key: &str, status: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, currency, reporting_timezone, status, pause_reason, last_webhook_at, project_id)
         VALUES ($1, $2, $3, $4, $5, '2026-01-28', 'usd', 'Europe/London', $6, CASE WHEN $6 = 'paused' THEN 'admin' END, '2026-10-20T13:00:00Z', '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(id)
    .bind(key)
    .bind(format!("Source {key}"))
    .bind(Uuid::now_v7())
    .bind(format!("acct_DT7c{key}"))
    .bind(status)
    .execute(w.test.admin())
    .await
    .unwrap();
    id
}

async fn build(w: &World, number: i64, status: &str, current: bool, through: Option<&str>) {
    sqlx::query(
        "INSERT INTO revenue.build (id, number, database, kind, status, trigger, is_current, data_through, tests_passed, tests_failed)
         VALUES ($1, $2, $3, 'incremental', $4, 'dirty', $5, $6::timestamptz, 18, 0)",
    )
    .bind(Uuid::now_v7())
    .bind(number)
    .bind(format!("revenue_b{number}"))
    .bind(status)
    .bind(current)
    .bind(through)
    .execute(w.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn an_empty_module_reports_no_sources_no_build_and_no_runner() {
    let w = World::new().await;
    let service = wrapt_revenue::service(w.deps.clone());
    let status = service
        .status(&w.cx(member(&[Revenue])), None)
        .await
        .unwrap();
    assert!(status.sources.is_empty());
    assert!(status.current_build.is_none() && status.in_flight_build.is_none());
    assert!(status.data_through.is_none() && status.checks_failing_since.is_none());
    assert!(!status.runner_configured);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn the_status_reads_sources_and_the_current_and_in_flight_builds_from_postgres() {
    let w = World::new().await;
    source(&w, "quince", "active").await;
    source(&w, "toucan", "paused").await;
    build(&w, 1, "published", false, Some("2026-10-19T00:00:00Z")).await;
    build(&w, 2, "published", true, Some("2026-10-20T12:00:00Z")).await;
    build(&w, 3, "running", false, None).await;
    let service = wrapt_revenue::service(w.deps.clone());
    let status = service
        .status(&w.cx(admin(&[Revenue])), None)
        .await
        .unwrap();
    let keys: Vec<_> = status.sources.iter().map(|s| s.key.as_str()).collect();
    assert_eq!(keys, ["quince", "toucan"]);
    assert_eq!(status.sources[1].status.as_str(), "paused");
    assert_eq!(status.sources[1].pause_reason.as_deref(), Some("admin"));
    assert!(status.sources[0].last_webhook_at.is_some());
    let current = status.current_build.unwrap();
    assert_eq!((current.number, current.is_current), (2, true));
    assert_eq!(current.status, BuildStatus::Published);
    assert_eq!(status.in_flight_build.unwrap().number, 3);
    assert_eq!(
        status.data_through.unwrap().to_string(),
        "2026-10-20T12:00:00Z"
    );
    // The same value through the cross-module trait.
    let through = service
        .data_through(&w.cx(member(&[Revenue])))
        .await
        .unwrap();
    assert_eq!(through, status.data_through);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn the_status_needs_the_class_and_refuses_guests() {
    let w = World::new().await;
    let service = wrapt_revenue::service(w.deps.clone());
    let denied = |p| {
        let cx = w.cx(p);
        let service = service.clone();
        async move { service.status(&cx, None).await.unwrap_err() }
    };
    assert_eq!(denied(member(&[])).await, RevenueError::DataClassRequired);
    assert_eq!(denied(admin(&[])).await, RevenueError::DataClassRequired);
    assert_eq!(denied(guest(&[Revenue])).await, RevenueError::NotFound);
    assert_eq!(
        denied(agent(&[Revenue], &["revenue:read"])).await,
        RevenueError::DataClassRequired
    );
    assert!(
        service
            .status(
                &w.cx(agent(&[Revenue], &["revenue:read", "dc:revenue"])),
                None
            )
            .await
            .is_ok()
    );
    // The watermark is a number too.
    let cx = w.cx(member(&[]));
    assert_eq!(
        service.data_through(&cx).await.unwrap_err(),
        RevenueError::DataClassRequired
    );
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn the_gate_off_answers_disabled_before_anything_else() {
    let w = World::new().await;
    w.gate(false).await;
    let service = wrapt_revenue::service(w.deps.clone());
    for p in [member(&[Revenue]), member(&[]), admin(&[Revenue])] {
        assert_eq!(
            service.status(&w.cx(p), None).await.unwrap_err(),
            RevenueError::Disabled
        );
    }
    w.gate(true).await;
    assert!(
        service
            .status(&w.cx(member(&[Revenue])), None)
            .await
            .is_ok()
    );
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn checks_fail_since_the_first_failed_build_after_the_last_published_one() {
    let w = World::new().await;
    let service = wrapt_revenue::service(w.deps.clone());
    let cx = w.cx(member(&[Revenue]));
    build(&w, 1, "failed", false, None).await;
    build(&w, 2, "published", true, Some("2026-10-20T12:00:00Z")).await;
    assert!(
        service
            .status(&cx, None)
            .await
            .unwrap()
            .checks_failing_since
            .is_none()
    );
    build(&w, 3, "failed", false, None).await;
    build(&w, 4, "failed", false, None).await;
    let since = service
        .status(&cx, None)
        .await
        .unwrap()
        .checks_failing_since;
    assert!(since.is_some());
    // A later published build clears it.
    sqlx::query("UPDATE revenue.build SET is_current = false WHERE number = 2")
        .execute(w.test.admin())
        .await
        .unwrap();
    build(&w, 5, "published", true, Some("2026-10-20T13:00:00Z")).await;
    assert!(
        service
            .status(&cx, None)
            .await
            .unwrap()
            .checks_failing_since
            .is_none()
    );
    w.test.close().await.unwrap();
}

async fn window(w: &World, source: Uuid, kind: &str, month: u32, status: &str, objects: i64) {
    sqlx::query(
        "INSERT INTO revenue.ingestion_job (id, source_id, object_kind, window_from, window_to, status, objects)
         VALUES ($1, $2, $3, make_timestamptz(2026, $4, 1, 0, 0, 0, 'UTC'), make_timestamptz(2026, $4, 2, 0, 0, 0, 'UTC'), $5, $6)",
    )
    .bind(Uuid::now_v7())
    .bind(source)
    .bind(kind)
    .bind(i32::try_from(month).unwrap())
    .bind(status)
    .bind(objects)
    .execute(w.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn the_status_reports_how_far_a_running_import_is() {
    let w = World::new().await;
    let service = wrapt_revenue::service(w.deps.clone());
    let cx = w.cx(member(&[Revenue]));
    let toucan = source(&w, "toucan", "active").await;
    let quince = source(&w, "quince", "active").await;
    // The windows of a finished import stay in the table; they are not progress.
    window(&w, quince, "customer", 1, "done", 40).await;
    assert!(service.status(&cx, None).await.unwrap().imports.is_empty());

    // Asked for, not planned yet, and waiting for its start.
    sqlx::query(
        "UPDATE revenue.source SET backfill_started_at = '2026-10-20T13:00:00Z',
            backfill_not_before = '2026-10-21T00:00:00Z', backfill_replan = '{customer,invoice}' WHERE id = $1",
    )
    .bind(toucan)
    .execute(w.test.admin())
    .await
    .unwrap();
    let imports = service.status(&cx, None).await.unwrap().imports;
    assert_eq!(imports.len(), 1);
    assert_eq!((imports[0].source_id, imports[0].first), (toucan, true));
    assert_eq!(
        imports[0].starts_at.unwrap().to_string(),
        "2026-10-21T00:00:00Z"
    );
    assert!(!imports[0].planned);

    sqlx::query("UPDATE revenue.source SET backfill_replan = '{}' WHERE id = $1")
        .bind(toucan)
        .execute(w.test.admin())
        .await
        .unwrap();
    window(&w, toucan, "customer", 1, "done", 1_200).await;
    window(&w, toucan, "subscription", 1, "done", 84).await;
    window(&w, toucan, "invoice", 1, "done", 18_000).await;
    window(&w, toucan, "invoice", 2, "running", 400).await;
    window(&w, toucan, "charge", 1, "planned", 0).await;
    window(&w, toucan, "charge", 2, "planned", 0).await;
    let imports = service.status(&cx, None).await.unwrap().imports;
    assert!(imports[0].planned);
    let of = |p: &wrapt_revenue_api::ImportPart| (p.read, p.months_done, p.months);
    assert_eq!(of(&imports[0].customers), (1_284, 2, 2));
    assert_eq!(of(&imports[0].payments), (18_400, 1, 4));

    // A later run over an account whose history is already in is not a first import.
    sqlx::query(
        "UPDATE revenue.source SET last_backfill_at = '2026-10-19T00:00:00Z' WHERE id = $1",
    )
    .bind(toucan)
    .execute(w.test.admin())
    .await
    .unwrap();
    assert!(!service.status(&cx, None).await.unwrap().imports[0].first);
    w.test.close().await.unwrap();
}
