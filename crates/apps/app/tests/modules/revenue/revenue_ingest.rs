//! Revenue's backfill through the composed app and the real Stripe connector against DT7a's fake
//! Stripe on loopback (DT7c D1 to D3, plan task D3): connecting Stripe creates the source, the
//! night-window backfill reads every object kind through the connector's client and limiter and
//! writes `revenue_raw` in the lane ClickHouse, and the run completes. Needs
//! `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CLICKHOUSE_*` (the test skips without the
//! latter, and fails under `CI`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use support::integrations::{borrowed, master_key};
use support::realtime::free_addr;
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_clickhouse::migrate::run;
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_integrations_api::IntegrationsService;
use wrapt_integrations_api::dto::{ConnectRequest, ScopeKind, SecretValue};
use wrapt_integrations_stripe::fake::{FakeConfig, FakeStripe, TokioClock};
use wrapt_jobs::Generation;
use wrapt_revenue_clickhouse::SCHEMA;
use wrapt_testkit::TestDb;

const ACCOUNT: &str = "acct_DT7cToucan01";
const WEBHOOK_SECRET: &str = "whsec_dt7c_example_secret";

#[tokio::test]
async fn connecting_stripe_backfills_the_fake_through_the_real_connector() {
    let Some(ch) = TestClickHouse::require("revenue_ingest") else {
        return;
    };
    ch.ensure_dict_user().await;
    let dbs = ch.databases(&["revenue_raw", "revenue_dict", "revenue_api"]);
    let handle = ch.handle(dbs.clone());
    let fake = FakeStripe::start(FakeConfig::default()).await;
    let test = TestDb::new().await.unwrap();
    support::grant_platform_roles(&test).await;
    let hooks = free_addr();
    let settings = vec![
        ("WRAPT__SERVER__HOOKS_LISTEN".to_owned(), hooks.to_string()),
        (
            "WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY".to_owned(),
            master_key(),
        ),
        (
            "WRAPT__INTEGRATIONS__STRIPE__BASE_URL".to_owned(),
            fake.base_url(),
        ),
    ];
    // The clock follows real time (the connector's limiter sleeps on it), started inside the
    // night window so the connect flow's backfill is due at once. The fake's objects are from
    // October 2024: the run plans three monthly windows per kind.
    let start = "2024-12-01T01:00:00Z".parse().unwrap();
    let clock: Arc<dyn Clock> = Arc::new(TokioClock::new(start));
    let app = Box::pin(build_with(
        support::config(&test, &borrowed(&settings)),
        ProcessRole::Server,
        Overrides {
            db: Some(support::app_pool(&test).await),
            clock: Some(clock.clone()),
            clickhouse: Some(handle.clone()),
            ..Overrides::default()
        },
    ))
    .await
    .unwrap();
    let spec = *app
        .clickhouse_schemas
        .iter()
        .find(|s| s.owner == SCHEMA.owner)
        .expect("the revenue schema is registered");
    run(&handle, &spec, handle.databases(), &ch.lock())
        .await
        .unwrap();
    let cx = Ctx::system("revenue.ingest.test", clock.clone());
    app.jobs.sync(test.db(), &cx, Generation(1)).await.unwrap();

    // Connect Stripe as the platform would for an admin.
    let mut config = Map::new();
    config.insert("source_key".to_owned(), json!("toucan"));
    config.insert("label".to_owned(), json!("Toucan"));
    config.insert("account_id".to_owned(), json!(ACCOUNT));
    let connection = app
        .platform
        .integrations
        .connect(
            &cx,
            ConnectRequest {
                provider: "stripe".to_owned(),
                scope_kind: ScopeKind::Org,
                config,
                secrets: [
                    ("api_key".to_owned(), SecretValue::new(fake.key())),
                    (
                        "webhook_secret".to_owned(),
                        SecretValue::new(WEBHOOK_SECRET),
                    ),
                ]
                .into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(connection.external_account_id, ACCOUNT);
    let webhook_path = connection.webhook_path.clone().expect("a webhook path");

    // The event consumer makes the source; the jobs run until the backfill is complete.
    let completed = || async {
        let events: Vec<Value> = sqlx::query_scalar(
            "SELECT payload FROM events.outbox WHERE type = 'revenue.backfill.completed'",
        )
        .fetch_all(test.admin())
        .await
        .unwrap();
        events
    };
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        wrapt_testkit::events::drain(&app.platform.events, test.db())
            .await
            .unwrap();
        wrapt_testkit::jobs::drain_until_idle(
            &app.jobs,
            test.db(),
            wrapt_testkit::jobs::DrainOptions::new(),
        )
        .await
        .unwrap();
        if !completed().await.is_empty() {
            break;
        }
        assert!(Instant::now() < deadline, "the backfill did not complete");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }

    let source: (String, String, String) =
        sqlx::query_as("SELECT key, stripe_account_id, status FROM revenue.source")
            .fetch_one(test.admin())
            .await
            .unwrap();
    assert_eq!(
        source,
        ("toucan".to_owned(), ACCOUNT.to_owned(), "active".to_owned())
    );
    let raw = dbs.get("revenue_raw").unwrap().to_owned();
    for (table, objects) in [
        ("stripe_customers", 3),
        ("stripe_products", 4),
        ("stripe_prices", 9),
        ("stripe_subscriptions", 3),
        ("stripe_invoices", 4),
        ("stripe_charges", 4),
        ("stripe_refunds", 3),
        ("stripe_credit_notes", 2),
        ("stripe_balance_transactions", 6),
        ("stripe_checkout_sessions", 2),
    ] {
        let rows: u64 = handle
            .client()
            .query_raw(&format!(
                "SELECT count() FROM {raw}.{table} WHERE source_id = 'toucan' AND _fetch_reason = 'backfill'"
            ))
            .fetch_one()
            .await
            .unwrap();
        let distinct: u64 = handle
            .client()
            .query_raw(&format!("SELECT uniqExact(id) FROM {raw}.{table}"))
            .fetch_one()
            .await
            .unwrap();
        assert_eq!((rows, distinct), (objects, objects), "{table}");
    }
    let lines: u64 = handle
        .client()
        .query_raw(&format!("SELECT count() FROM {raw}.stripe_invoice_lines"))
        .fetch_one()
        .await
        .unwrap();
    assert!(lines > 0, "the invoices' lines were written");
    // The environment is dirty for a build, and the connector's event stream has its cursor (the
    // connect flow's own backfill of the `stripe_event` stream seeds it).
    let dirty: bool = sqlx::query_scalar("SELECT dirty_since IS NOT NULL FROM revenue.build_state")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert!(dirty);
    let cursor: Option<Value> = sqlx::query_scalar(
        "SELECT cursor FROM integrations.sync_cursor WHERE stream = 'stripe_event'",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert!(cursor.is_some(), "the stripe_event cursor is seeded");
    // The limiter and the client saw the backfill: every object kind was listed.
    let listed: std::collections::BTreeSet<String> = fake
        .requests()
        .into_iter()
        .filter(|r| r.method == "GET")
        .map(|r| r.path.split('?').next().unwrap_or_default().to_owned())
        .collect();
    for path in [
        "/v1/customers",
        "/v1/invoices",
        "/v1/checkout/sessions",
        "/v1/balance_transactions",
    ] {
        assert!(listed.contains(path), "{path} in {listed:?}");
    }

    // A signed webhook is a notification: the connector verifies it and forwards it to Revenue's
    // `StripeEvents`, which requests a fetch; ten seconds later the job retrieves the invoice
    // through the same client and the raw row says where it came from.
    let invoice: String = handle
        .client()
        .query_raw(&format!(
            "SELECT id FROM {raw}.stripe_invoices ORDER BY id LIMIT 1"
        ))
        .fetch_one()
        .await
        .unwrap();
    let before = fake
        .requests()
        .into_iter()
        .filter(|r| r.method == "GET" && r.path == format!("/v1/invoices/{invoice}"))
        .count();
    let now = clock.now().as_jiff().as_second();
    let body = json!({
        "id": "evt_DT7cWebhook01", "object": "event", "type": "invoice.paid", "created": now,
        "api_version": "2024-11-20.acacia",
        "data": {"object": {"id": invoice, "object": "invoice"}}
    })
    .to_string();
    let signature = wrapt_integrations_stripe::webhook::sign(WEBHOOK_SECRET, body.as_bytes(), now);
    // The hooks listener's application, called in process (the socket adds nothing here).
    let hooks_app = wrapt_app::http::hooks_app(&app).unwrap();
    let answer = tower::ServiceExt::oneshot(
        hooks_app,
        axum::http::Request::post(&webhook_path)
            .header("content-type", "application/json")
            .header("stripe-signature", &signature)
            .body(axum::body::Body::from(body.clone()))
            .unwrap(),
    )
    .await
    .unwrap();
    assert!(answer.status().is_success(), "{}", answer.status());
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        wrapt_testkit::events::drain(&app.platform.events, test.db())
            .await
            .unwrap();
        wrapt_testkit::jobs::drain_until_idle(
            &app.jobs,
            test.db(),
            wrapt_testkit::jobs::DrainOptions::new(),
        )
        .await
        .unwrap();
        let fetched: u64 = handle
            .client()
            .query_raw(&format!(
                "SELECT count() FROM {raw}.stripe_invoices WHERE id = '{invoice}' AND _fetch_reason = 'webhook'"
            ))
            .fetch_one()
            .await
            .unwrap();
        if fetched > 0 {
            break;
        }
        assert!(Instant::now() < deadline, "the webhook was not fetched");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let event: String = handle
        .client()
        .query_raw(&format!(
            "SELECT _event_id FROM {raw}.stripe_invoices WHERE id = '{invoice}' AND _fetch_reason = 'webhook'"
        ))
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(event, "evt_DT7cWebhook01");
    let via: (String, Option<i64>) =
        sqlx::query_as("SELECT received_via, lag_ms FROM revenue.stripe_event WHERE event_id = 'evt_DT7cWebhook01'")
            .fetch_one(test.admin())
            .await
            .unwrap();
    assert_eq!(via.0, "webhook");
    let after = fake
        .requests()
        .into_iter()
        .filter(|r| r.method == "GET" && r.path == format!("/v1/invoices/{invoice}"))
        .count();
    assert_eq!(after, before + 1, "one retrieve for the event");
}
