//! Sources (plan DT7c D5, task D1): created by the connect flow's event or by an admin, paused and
//! resumed, "pull now", failure accounting, and the gate. The Stripe side is the in-memory fake.

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
#[allow(non_upper_case_globals)]
const Revenue: wrapt_core::principal::DataClass = wrapt_core::principal::DataClass::Revenue;
use wrapt_integrations_api::stripe::{StripeApiError, StripeObjectKind};
use wrapt_revenue_api::{BackfillSource, CreateSource, PauseSource, RevenueAdmin, RevenueError};

use crate::support::{World, admin, member};

const ACCOUNT: &str = "acct_DT7cToucan01";

fn connection() -> Uuid {
    Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_00c0_0001)
}

async fn row(w: &World, key: &str) -> sqlx::postgres::PgRow {
    sqlx::query("SELECT * FROM revenue.source WHERE key = $1")
        .bind(key)
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

async fn backfill_jobs(w: &World) -> Vec<wrapt_jobs::JobRow> {
    wrapt_testkit::jobs::jobs_of_kind(&w.jobs, w.test.db(), "revenue.backfill")
        .await
        .unwrap()
}

#[tokio::test]
async fn a_new_stripe_connection_creates_a_source_and_announces_it() {
    let w = World::new().await;
    w.integrations.add_stripe(
        connection(),
        ACCOUNT,
        &json!({"account_id": ACCOUNT, "seat_metadata_key": "tier", "currency": "usd"}),
    );
    w.announce_connection(connection(), "stripe").await;

    let source = row(&w, "default").await;
    assert_eq!(source.get::<String, _>("label"), "Default");
    assert_eq!(source.get::<String, _>("stripe_account_id"), ACCOUNT);
    assert_eq!(source.get::<String, _>("status"), "active");
    assert_eq!(source.get::<String, _>("currency"), "usd");
    assert_eq!(source.get::<String, _>("api_version"), "2024-11-20.acacia");
    assert_eq!(
        source.get::<String, _>("reporting_timezone"),
        "Europe/London"
    );
    // The seat settings are seeded from the connection's `seat_metadata_key`.
    let seat: String = sqlx::query_scalar("SELECT seat_metadata_key FROM revenue.seat_setting")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(seat, "tier");
    let connected = w.events_of("revenue.source.connected").await;
    assert_eq!(connected.len(), 1);
    assert_eq!(connected[0]["key"], "default");
    assert_eq!(connected[0]["stripe_account_id"], ACCOUNT);
    // Not forced: the backfill waits for the night window (13:06 UTC now, so tomorrow 00:00).
    let jobs = backfill_jobs(&w).await;
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].run_at.to_string(), "2026-10-21T00:00:00Z");
    // A second delivery of the event changes nothing.
    w.announce_connection(connection(), "stripe").await;
    assert_eq!(w.events_of("revenue.source.connected").await.len(), 1);
    assert_eq!(backfill_jobs(&w).await.len(), 1);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn other_providers_make_no_source_and_the_config_names_the_source() {
    let w = World::new().await;
    w.integrations.add_other(Uuid::from_u128(7), "github");
    w.announce_connection(Uuid::from_u128(7), "github").await;
    let none: i64 = sqlx::query_scalar("SELECT count(*) FROM revenue.source")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(none, 0);

    w.integrations.add_stripe(
        connection(),
        ACCOUNT,
        &json!({"account_id": ACCOUNT, "source_key": "quince_eu", "label": "Quince EU", "currency": "eur"}),
    );
    w.announce_connection(connection(), "stripe").await;
    let source = row(&w, "quince_eu").await;
    assert_eq!(source.get::<String, _>("label"), "Quince EU");
    assert_eq!(source.get::<String, _>("currency"), "eur");
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn an_admin_connects_a_source_and_its_backfill_starts_at_once() {
    let w = World::new().await;
    w.integrations
        .add_stripe(connection(), ACCOUNT, &json!({"account_id": ACCOUNT}));
    let service = wrapt_revenue::service(w.deps.clone());
    let input = || CreateSource {
        connection_id: connection(),
        key: None,
        label: None,
        project: None,
    };
    // Members cannot; an admin without the class gets the class error.
    assert_eq!(
        service
            .create_source(&w.cx(member(&[Revenue])), input())
            .await
            .unwrap_err(),
        RevenueError::Forbidden
    );
    assert_eq!(
        service
            .create_source(&w.cx(admin(&[])), input())
            .await
            .unwrap_err(),
        RevenueError::DataClassRequired
    );
    let summary = service
        .create_source(&w.cx(admin(&[Revenue])), input())
        .await
        .unwrap();
    assert_eq!(
        (summary.key.as_str(), summary.label.as_str()),
        ("default", "Default")
    );
    let jobs = backfill_jobs(&w).await;
    assert_eq!(jobs[0].run_at, w.clock_now(), "forced: no night wait");
    // The same connection again returns the same source.
    let again = service
        .create_source(&w.cx(admin(&[Revenue])), input())
        .await
        .unwrap();
    assert_eq!(again.id, summary.id);
    assert_eq!(w.events_of("revenue.source.connected").await.len(), 1);
    // A connection that is not Stripe is refused.
    w.integrations.add_other(Uuid::from_u128(9), "github");
    let refused = service
        .create_source(
            &w.cx(admin(&[Revenue])),
            CreateSource {
                connection_id: Uuid::from_u128(9),
                key: None,
                label: None,
                project: None,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(refused, RevenueError::Invalid(_)), "{refused:?}");
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn an_admin_who_connects_after_the_connect_flow_does_not_wait_for_the_night() {
    let w = World::new().await;
    w.integrations
        .add_stripe(connection(), ACCOUNT, &json!({"account_id": ACCOUNT}));
    // The connect flow's event is handled first: its import waits for the night.
    w.announce_connection(connection(), "stripe").await;
    let jobs = backfill_jobs(&w).await;
    assert_eq!(jobs[0].run_at.to_string(), "2026-10-21T00:00:00Z");
    // The administrator's own request for the same connection starts it now.
    wrapt_revenue::service(w.deps.clone())
        .create_source(
            &w.cx(admin(&[Revenue])),
            CreateSource {
                connection_id: connection(),
                key: None,
                label: None,
                project: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(w.events_of("revenue.source.connected").await.len(), 1);
    let now = w.clock_now();
    w.run_jobs(false).await;
    assert_eq!(w.clock_now().to_string()[..13], now.to_string()[..13]);
    assert_eq!(w.events_of("revenue.backfill.completed").await.len(), 1);
    // The night comes: the job that waited for it finds nothing left to read.
    w.run_jobs(true).await;
    assert_eq!(w.events_of("revenue.backfill.completed").await.len(), 1);
    // Once the import is done, asking again does not read the account a second time.
    wrapt_revenue::service(w.deps.clone())
        .create_source(
            &w.cx(admin(&[Revenue])),
            CreateSource {
                connection_id: connection(),
                key: None,
                label: None,
                project: None,
            },
        )
        .await
        .unwrap();
    let open: bool =
        sqlx::query_scalar("SELECT backfill_started_at IS NOT NULL FROM revenue.source")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert!(!open);
    w.test.close().await.unwrap();
}

#[test]
fn the_default_source_key_and_label_are_neutral_in_both_crates() {
    assert_eq!(
        wrapt_integrations_api::stripe::DEFAULT_SOURCE_KEY,
        "default"
    );
    assert_eq!(
        wrapt_integrations_api::stripe::DEFAULT_SOURCE_LABEL,
        "Default"
    );
}

#[tokio::test]
async fn an_existing_source_keeps_its_key_when_the_connection_names_none() {
    let w = World::new().await;
    // A source created earlier under the key `toucan`; its connection carries no `source_key`.
    sqlx::query(
        "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, currency, reporting_timezone, project_id)
         VALUES ($1, 'toucan', 'Toucan', $2, $3, '2024-11-20.acacia', 'usd', 'UTC', '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(Uuid::now_v7())
    .bind(connection())
    .bind(ACCOUNT)
    .execute(w.test.admin())
    .await
    .unwrap();
    w.integrations
        .add_stripe(connection(), ACCOUNT, &json!({"account_id": ACCOUNT}));
    let service = wrapt_revenue::service(w.deps.clone());
    let summary = service
        .create_source(
            &w.cx(admin(&[Revenue])),
            CreateSource {
                connection_id: connection(),
                key: None,
                label: None,
                project: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        (summary.key.as_str(), summary.label.as_str()),
        ("toucan", "Toucan")
    );
    let keys: Vec<String> = sqlx::query_scalar("SELECT key FROM revenue.source")
        .fetch_all(w.test.admin())
        .await
        .unwrap();
    assert_eq!(keys, ["toucan"], "no second source");
    w.test.close().await.unwrap();
}

async fn connected(w: &World) -> wrapt_revenue_api::SourceSummary {
    // The company names its source `toucan` in the connection's config (a test value).
    w.integrations.add_stripe(
        connection(),
        ACCOUNT,
        &json!({"account_id": ACCOUNT, "source_key": "toucan"}),
    );
    wrapt_revenue::service(w.deps.clone())
        .create_source(
            &w.cx(admin(&[Revenue])),
            CreateSource {
                connection_id: connection(),
                key: None,
                label: None,
                project: None,
            },
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn pause_and_resume_raise_their_events_and_a_paused_source_calls_nothing() {
    let w = World::new().await;
    connected(&w).await;
    let service = wrapt_revenue::service(w.deps.clone());
    let cx = w.cx(admin(&[Revenue]));
    let paused = service
        .pause_source(
            &cx,
            "toucan",
            PauseSource {
                reason: Some("vendor audit".to_owned()),
            },
        )
        .await
        .unwrap();
    assert_eq!(paused.status.as_str(), "paused");
    assert_eq!(paused.pause_reason.as_deref(), Some("vendor audit"));
    let events = w.events_of("revenue.source.paused").await;
    assert_eq!(events[0]["cause"], "admin");
    assert_eq!(events[0]["reason"], "vendor audit");
    // Pausing again changes nothing.
    service
        .pause_source(&cx, "toucan", no_reason())
        .await
        .unwrap();
    assert_eq!(w.events_of("revenue.source.paused").await.len(), 1);

    // The backfill job of a paused source returns without calling Stripe.
    w.run_jobs(true).await;
    assert!(w.stripe.calls().is_empty());
    // The run is still open: resuming continues it.
    let still_open: bool = sqlx::query_scalar(
        "SELECT backfill_started_at IS NOT NULL FROM revenue.source WHERE key = 'toucan'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert!(still_open);

    let resumed = service.resume_source(&cx, "toucan").await.unwrap();
    assert_eq!(resumed.status.as_str(), "active");
    assert!(resumed.pause_reason.is_none());
    assert_eq!(w.events_of("revenue.source.resumed").await.len(), 1);
    service.resume_source(&cx, "toucan").await.unwrap();
    assert_eq!(w.events_of("revenue.source.resumed").await.len(), 1);
    assert_eq!(
        service.resume_source(&cx, "nope").await.unwrap_err(),
        RevenueError::NotFound
    );
    w.test.close().await.unwrap();
}

fn no_reason() -> PauseSource {
    PauseSource { reason: None }
}

#[tokio::test]
async fn a_rejected_key_sets_invalid_credentials_pauses_and_raises_sync_failed() {
    let w = World::new().await;
    connected(&w).await;
    w.stripe.fail_next(None, StripeApiError::InvalidGrant, 1);
    w.run_jobs(true).await;

    let source = row(&w, "toucan").await;
    assert_eq!(source.get::<String, _>("status"), "invalid_credentials");
    assert_eq!(
        source.get::<String, _>("pause_reason"),
        "invalid_credentials"
    );
    let paused = w.events_of("revenue.source.paused").await;
    assert_eq!(paused[0]["cause"], "invalid_credentials");
    let failed = w.events_of("revenue.sync.failed").await;
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["kind"], "credentials");
    // After the first rejection nothing more is asked of Stripe.
    let calls = w.stripe.calls().len();
    w.run_jobs(true).await;
    assert_eq!(w.stripe.calls().len(), calls);

    // Reconnecting the connection resumes the source (the connect flow announces it again).
    w.announce_connection(connection(), "stripe").await;
    assert_eq!(row(&w, "toucan").await.get::<String, _>("status"), "active");
    assert_eq!(w.events_of("revenue.source.resumed").await.len(), 1);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn five_consecutive_transient_failures_pause_the_source() {
    let w = World::new().await;
    connected(&w).await;
    w.stripe.fail_next(
        None,
        StripeApiError::Transient("upstream unavailable".to_owned()),
        5,
    );
    w.run_jobs(true).await;
    let source = row(&w, "toucan").await;
    assert_eq!(source.get::<String, _>("status"), "paused");
    assert_eq!(source.get::<i64, _>("consecutive_failures"), 5);
    let paused = w.events_of("revenue.source.paused").await;
    assert_eq!(paused.len(), 1);
    assert_eq!(paused[0]["cause"], "failures");
    // A transient failure is not an authentication failure.
    assert!(w.events_of("revenue.sync.failed").await.is_empty());
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn the_gate_off_makes_the_backfill_do_nothing_and_the_admin_api_answer_503() {
    let w = World::new().await;
    connected(&w).await;
    w.gate(false).await;
    w.stripe.insert(
        StripeObjectKind::Customer,
        json!({"id": "cus_DT7cAcme01", "object": "customer", "created": 1_790_000_000}),
    );
    // Snoozes in 10-minute steps; a short drain with the clock stepping leaves Stripe untouched.
    w.run_jobs(false).await;
    assert!(w.stripe.calls().is_empty());
    let service = wrapt_revenue::service(w.deps.clone());
    assert_eq!(
        service
            .pause_source(&w.cx(admin(&[Revenue])), "toucan", no_reason())
            .await
            .unwrap_err(),
        RevenueError::Disabled
    );
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn pull_now_asks_the_integrations_service_to_sync_the_event_stream() {
    let w = World::new().await;
    connected(&w).await;
    let service = wrapt_revenue::service(w.deps.clone());
    let cx = w.cx(admin(&[Revenue]));
    let pulled = service.pull_source(&cx, "toucan").await.unwrap();
    assert!(pulled.last_pull_at.is_some());
    let jobs = wrapt_testkit::jobs::jobs_of_kind(&w.jobs, w.test.db(), "integrations.sync")
        .await
        .unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].args["stream"], "stripe_event");
    assert_eq!(jobs[0].args["mode"], "incremental");
    assert_eq!(jobs[0].args["connection_id"], connection().to_string());
    // A second press while one waits is the same job.
    service.pull_source(&cx, "toucan").await.unwrap();
    let jobs = wrapt_testkit::jobs::jobs_of_kind(&w.jobs, w.test.db(), "integrations.sync")
        .await
        .unwrap();
    assert_eq!(jobs.len(), 1);
    service
        .pause_source(&cx, "toucan", no_reason())
        .await
        .unwrap();
    assert_eq!(
        service.pull_source(&cx, "toucan").await.unwrap_err(),
        RevenueError::SourcePaused
    );
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_rerun_of_one_object_kind_is_added_to_the_run_and_unknown_kinds_are_refused() {
    let w = World::new().await;
    connected(&w).await;
    let service = wrapt_revenue::service(w.deps.clone());
    let cx = w.cx(admin(&[Revenue]));
    // Let the run finish on an empty account first.
    w.run_jobs(true).await;
    assert_eq!(w.events_of("revenue.backfill.completed").await.len(), 1);
    let refused = service
        .backfill_source(
            &cx,
            "toucan",
            BackfillSource {
                object_kind: Some("widget".to_owned()),
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(refused, RevenueError::Invalid(_)));
    service
        .backfill_source(
            &cx,
            "toucan",
            BackfillSource {
                object_kind: Some("invoice".to_owned()),
            },
        )
        .await
        .unwrap();
    let replan: Vec<String> = sqlx::query_scalar(
        "SELECT unnest(backfill_replan) FROM revenue.source WHERE key = 'toucan'",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    assert_eq!(replan, ["invoice"]);
    w.run_jobs(true).await;
    assert_eq!(w.events_of("revenue.backfill.completed").await.len(), 2);
    w.test.close().await.unwrap();
}
