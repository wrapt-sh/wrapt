//! Publishing a build to the stable views (plan DT7c D13, task F4). Needs `WRAPT_TEST_CLICKHOUSE_*`
//! (the tests skip without it, and fail under `CI`). The marts are the DDL snapshot of the real dbt
//! output plus fictional rows (`marts.rs`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_revenue::{PublishFaults, PublishPoint, PublishTarget, Publisher, Reconciled};
use wrapt_revenue_api::{RevenueBuilds, RevenueError};

use crate::archive::world;
use crate::marts::{self, FACTS_BASE, SUMMARY_BASE};
use crate::support::{Ch, World, admin};

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

/// Fails once, at one point.
struct FailAt {
    point: PublishPoint,
    fired: AtomicBool,
}

impl FailAt {
    fn new(point: PublishPoint) -> Arc<Self> {
        Arc::new(Self {
            point,
            fired: AtomicBool::new(false),
        })
    }
}

#[async_trait]
impl PublishFaults for FailAt {
    async fn at(&self, point: PublishPoint) -> Result<(), String> {
        if point == self.point && !self.fired.swap(true, Ordering::SeqCst) {
            return Err(format!("injected failure at {point:?}"));
        }
        Ok(())
    }
}

fn ch(w: &World) -> &Ch {
    w.ch.as_ref().unwrap()
}

/// A Postgres build row in `status`, its database with fixture marts at `scale`.
async fn make_build(w: &World, number: i64, status: &str, scale: i64) -> PublishTarget {
    let c = ch(w);
    let db = marts::build_db(c, number);
    marts::create(&c.handle, &db).await;
    marts::fill(&c.handle, &db, scale).await;
    let through = format!("2026-07-01T0{number}:00:00Z");
    sqlx::query(
        "INSERT INTO revenue.build (id, number, database, kind, status, trigger, data_through, started_at, models_ok, tests_passed, tests_warned)
         VALUES ($1, $2, $3, 'incremental', $4, 'dirty', $5, $6, 40, 18, 0)",
    )
    .bind(Uuid::now_v7())
    .bind(number)
    .bind(&db)
    .bind(status)
    .bind(at(&through))
    .bind(at(&format!("2026-07-01T0{number}:05:00Z")))
    .execute(w.test.admin())
    .await
    .unwrap();
    Publisher::new(w.deps.clone()).target(number).await.unwrap()
}

/// Which build each view serves, read from the amounts (scale 1 for build 1, 10 for build 2, ...).
async fn served(w: &World) -> (Option<i64>, Option<i64>) {
    let c = ch(w);
    let api = c.dbs.get("revenue_api").unwrap();
    let facts = c
        .strings(&format!(
            "SELECT toString(sum(abs(mrr_delta_cents))) FROM {api}.account_revenue_facts"
        ))
        .await[0]
        .parse::<i64>()
        .unwrap();
    let summary = c
        .strings(&format!(
            "SELECT toString(sum(initial_mrr_cents)) FROM {api}.account_revenue_summary"
        ))
        .await[0]
        .parse::<i64>()
        .unwrap();
    (
        (facts > 0).then_some(facts / FACTS_BASE),
        (summary > 0).then_some(summary / SUMMARY_BASE),
    )
}

async fn pointer(w: &World) -> (u64, u64) {
    let c = ch(w);
    let api = c.dbs.get("revenue_api").unwrap();
    let row = c
        .strings(&format!(
            "SELECT concat(toString(argMax(build, generation)), ',', toString(max(generation))) FROM {api}.publication"
        ))
        .await;
    let (b, g) = row[0].split_once(',').unwrap();
    (b.parse().unwrap(), g.parse().unwrap())
}

async fn current(w: &World) -> Option<i64> {
    sqlx::query_scalar("SELECT number FROM revenue.build WHERE is_current")
        .fetch_optional(w.test.admin())
        .await
        .unwrap()
}

async fn watermark(w: &World) -> Option<Timestamp> {
    let cx = w.cx(admin(&[wrapt_core::principal::DataClass::Revenue]));
    wrapt_revenue::service(w.deps.clone())
        .data_through(&cx)
        .await
        .unwrap()
}

async fn pointer_through(w: &World) -> Option<Timestamp> {
    let c = ch(w);
    let api = c.dbs.get("revenue_api").unwrap();
    let rows = c
        .strings(&format!(
            "SELECT toString(toUnixTimestamp(argMax(data_through, generation))) FROM {api}.publication"
        ))
        .await;
    let secs: i64 = rows[0].parse().unwrap();
    (secs > 0).then(|| Timestamp::from_jiff(jiff::Timestamp::from_second(secs).unwrap()))
}

async fn database_exists(w: &World, db: &str) -> bool {
    ch(w)
        .count(&format!(
            "SELECT count() FROM system.databases WHERE name = '{db}'"
        ))
        .await
        == 1
}

#[tokio::test]
async fn publish_serves_the_movements_with_account_and_company_from_the_dictionary() {
    let w = world!("publish_facts");
    let target = make_build(&w, 1, "publishing", 1).await;
    marts::link(ch(&w), "quince:ws_a").await;
    Publisher::new(w.deps.clone())
        .publish(&target)
        .await
        .unwrap();

    let api = ch(&w).dbs.get("revenue_api").unwrap().to_owned();
    let facts = ch(&w)
        .strings(&format!(
            "SELECT concat(stripe_customer_id, '|', account_ref, '|', company_ref, '|', toString(event_ts), '|', toString(kind), '|', toString(mrr_delta_cents), '|', toString(mrr_after_cents), '|', billing_interval, '|', plan_key, '|', currency, '|', toString(inferred)) FROM {api}.account_revenue_facts ORDER BY stripe_customer_id, event_ts"
        ))
        .await;
    assert_eq!(
        facts,
        vec![
            "cus_DT7cFixA|quince:ws_a|0192c000-0000-7000-8000-0000000000a1|2026-01-10 12:00:00|new|5000|5000|month|Team Seats|usd|0",
            "cus_DT7cFixA|quince:ws_a|0192c000-0000-7000-8000-0000000000a1|2026-02-10 12:00:00|expansion|2000|7000|month|Team Seats|usd|0",
            "cus_DT7cFixA|quince:ws_a|0192c000-0000-7000-8000-0000000000a1|2026-03-10 12:00:00|churn|-7000|0|month|Team Seats|usd|1",
            "cus_DT7cFixB|quince:ws_b||2026-01-15 12:00:00|new|4000|4000|quarter|Business Seats|usd|0",
            "cus_DT7cFixB|quince:ws_b||2026-02-15 12:00:00|churn|-4000|0|quarter|Business Seats|usd|1",
            "cus_DT7cFixB|quince:ws_b||2026-03-15 12:00:00|reactivation|4000|4000|quarter|Business Seats|usd|0",
            "cus_DT7cFixC|quince:ws_c|0192c000-0000-7000-8000-0000000000c3|2026-01-20 12:00:00|new|9000|9000|year|Enterprise|usd|0",
            "cus_DT7cFixC|quince:ws_c|0192c000-0000-7000-8000-0000000000c3|2026-02-20 12:00:00|contraction|-3000|6000|year|Enterprise|usd|0",
        ],
        "the two movements with no change in MRR or no customer-level kind are not published"
    );
    let summary = ch(&w)
        .strings(&format!(
            "SELECT concat(account_ref, '|', company_ref, '|', source_id, '|', toString(first_paid_at), '|', toString(initial_mrr_cents), '|', initial_interval, '|', toString(current_mrr_cents), '|', toString(status), '|', toString(last_movement_at)) FROM {api}.account_revenue_summary ORDER BY account_ref"
        ))
        .await;
    assert_eq!(
        summary,
        vec![
            "quince:ws_a|0192c000-0000-7000-8000-0000000000a1|demo|2026-01-10 12:00:00|5000|month|0|churned|2026-03-10 12:00:00",
            "quince:ws_b||demo|2026-01-15 12:00:00|4000|quarter|4000|paying|2026-03-15 12:00:00",
            "quince:ws_c|0192c000-0000-7000-8000-0000000000c3|demo|2026-01-20 12:00:00|9000|year|6000|past_due|2026-02-20 12:00:00",
        ]
    );

    // A corrected link shows after the dictionary reloads, with no rebuild.
    marts::link(ch(&w), "quince:ws_a_fixed").await;
    let accounts = ch(&w)
        .strings(&format!(
            "SELECT DISTINCT account_ref FROM {api}.account_revenue_facts WHERE stripe_customer_id = 'cus_DT7cFixA'"
        ))
        .await;
    assert_eq!(accounts, vec!["quince:ws_a_fixed"]);

    // Postgres: the build is current and published; the event carries the watermark.
    assert_eq!(current(&w).await, Some(1));
    let status: String = sqlx::query_scalar("SELECT status FROM revenue.build WHERE number = 1")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "published");
    let events = w.events_of("revenue.build.published").await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["number"], 1);
    assert_eq!(events[0]["data_through"], "2026-07-01T01:00:00Z");
    assert_eq!(watermark(&w).await, Some(at("2026-07-01T01:00:00Z")));
    marts::drop_all(ch(&w)).await;
}

#[tokio::test]
async fn the_published_views_keep_the_columns_and_types_of_the_placeholder_views() {
    let w = world!("publish_types");
    let api = ch(&w).dbs.get("revenue_api").unwrap().to_owned();
    let sql = format!(
        "SELECT concat(table, '.', name, ' ', type) FROM system.columns WHERE database = '{api}' AND table IN ('account_revenue_facts', 'account_revenue_summary') ORDER BY table, position"
    );
    let placeholder = ch(&w).strings(&sql).await;
    assert_eq!(placeholder.len(), 12 + 9);
    let target = make_build(&w, 1, "publishing", 1).await;
    Publisher::new(w.deps.clone())
        .publish(&target)
        .await
        .unwrap();
    assert_eq!(ch(&w).strings(&sql).await, placeholder);
    marts::drop_all(ch(&w)).await;
}

/// Build 1 is published (scale 1); build 2 (scale 10) is publishing and the publisher fails at
/// `point`. Both views must serve the same build, and the watermark never leads them.
async fn crash_at(name: &str, point: PublishPoint) -> Option<World> {
    let w = World::with_clickhouse_and_runner(name).await?;
    let first = make_build(&w, 1, "publishing", 1).await;
    marts::link(ch(&w), "quince:ws_a").await;
    Publisher::new(w.deps.clone())
        .publish(&first)
        .await
        .unwrap();
    let second = make_build(&w, 2, "publishing", 10).await;
    let err = Publisher::new(w.deps.clone())
        .with_faults(FailAt::new(point))
        .publish(&second)
        .await
        .unwrap_err();
    assert_eq!(err, RevenueError::Unavailable);
    let (facts, summary) = served(&w).await;
    assert_eq!(
        facts, summary,
        "both views serve the same build after a crash at {point:?}"
    );
    // The watermark is never ahead of what the views serve.
    assert!(watermark(&w).await.unwrap() <= pointer_through(&w).await.unwrap());
    Some(w)
}

async fn converged(w: &World) {
    assert_eq!(pointer(w).await.0, 2);
    assert_eq!(current(w).await, Some(2));
    assert_eq!(served(w).await, (Some(10), Some(10)));
    assert_eq!(watermark(w).await, Some(at("2026-07-01T02:00:00Z")));
    let status: String = sqlx::query_scalar("SELECT status FROM revenue.build WHERE number = 2")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "published");
    assert_eq!(w.events_of("revenue.build.published").await.len(), 2);
}

macro_rules! crash_case {
    ($name:ident, $point:expr, serves: $before:expr) => {
        #[tokio::test]
        async fn $name() {
            let Some(w) = crash_at(stringify!($name), $point).await else {
                return;
            };
            assert_eq!(
                served(&w).await,
                ($before, $before),
                "the view keeps serving the previous build"
            );
            // The retry converges.
            Publisher::new(w.deps.clone())
                .publish(&Publisher::new(w.deps.clone()).target(2).await.unwrap())
                .await
                .unwrap();
            converged(&w).await;
            marts::drop_all(ch(&w)).await;
        }
    };
}

crash_case!(a_crash_after_the_facts_view_is_invisible_and_the_retry_converges, PublishPoint::AfterFactsView, serves: Some(1));
crash_case!(a_crash_after_both_views_before_the_pointer_is_invisible_and_the_retry_converges, PublishPoint::AfterViews, serves: Some(1));
crash_case!(a_crash_after_the_pointer_switches_both_views_together_and_the_retry_converges, PublishPoint::AfterPointer, serves: Some(10));
crash_case!(a_crash_before_the_postgres_commit_switches_both_views_together_and_the_retry_converges, PublishPoint::BeforeCommit, serves: Some(10));

#[tokio::test]
async fn the_ticks_reconciliation_finishes_step_four_for_a_build_in_publishing() {
    let Some(w) = crash_at("reconcile_complete", PublishPoint::BeforeCommit).await else {
        return;
    };
    // The pointer names build 2; Postgres still has build 1 current and build 2 in `publishing`.
    assert_eq!((pointer(&w).await.0, current(&w).await), (2, Some(1)));
    // The build tick reconciles before it decides anything else.
    wrapt_revenue::service(w.deps.clone())
        .run_build_tick()
        .await
        .unwrap();
    converged(&w).await;
    assert_eq!(
        Publisher::new(w.deps.clone()).reconcile().await.unwrap(),
        Reconciled::Consistent
    );
    marts::drop_all(ch(&w)).await;
}

#[tokio::test]
async fn a_build_that_failed_after_the_pointer_moved_is_rolled_back_by_a_new_pointer_row() {
    let Some(w) = crash_at("reconcile_rollback", PublishPoint::AfterPointer).await else {
        return;
    };
    let (_, generation) = pointer(&w).await;
    sqlx::query("UPDATE revenue.build SET status = 'failed', error_code = 'publish_failed' WHERE number = 2")
        .execute(w.test.admin())
        .await
        .unwrap();
    wrapt_revenue::service(w.deps.clone())
        .run_build_tick()
        .await
        .unwrap();
    assert_eq!(
        pointer(&w).await,
        (1, generation + 1),
        "a new row, not an edit"
    );
    assert_eq!(served(&w).await, (Some(1), Some(1)));
    assert_eq!(current(&w).await, Some(1));
    assert_eq!(w.events_of("revenue.build.published").await.len(), 1);
    marts::drop_all(ch(&w)).await;
}

#[tokio::test]
async fn cleanup_keeps_the_new_the_previous_and_the_in_flight_databases_only() {
    let w = world!("publish_cleanup");
    let c = ch(&w);
    marts::link(c, "quince:ws_a").await;
    for n in 1..=3 {
        let target = make_build(&w, n, "publishing", n).await;
        Publisher::new(w.deps.clone())
            .publish(&target)
            .await
            .unwrap();
    }
    // A build in flight whose database dbt has started to fill.
    marts::create(&c.handle, &marts::build_db(c, 4)).await;
    sqlx::query("INSERT INTO revenue.build (id, number, database, kind, status, trigger) VALUES ($1, 4, $2, 'incremental', 'running', 'dirty')")
        .bind(Uuid::now_v7())
        .bind(marts::build_db(c, 4))
        .execute(w.test.admin())
        .await
        .unwrap();
    // A stale database of an old, failed build.
    marts::create(&c.handle, &marts::build_db(c, 9)).await;
    let target = Publisher::new(w.deps.clone()).target(3).await.unwrap();
    Publisher::new(w.deps.clone())
        .publish(&target)
        .await
        .unwrap();
    assert!(
        !database_exists(&w, &marts::build_db(c, 1)).await,
        "the older build is dropped"
    );
    assert!(
        database_exists(&w, &marts::build_db(c, 2)).await,
        "the previous build is kept"
    );
    assert!(database_exists(&w, &marts::build_db(c, 3)).await);
    assert!(
        database_exists(&w, &marts::build_db(c, 4)).await,
        "the in-flight build is kept"
    );
    assert!(
        !database_exists(&w, &marts::build_db(c, 9)).await,
        "other databases are dropped"
    );
    // Both views read the two kept builds only.
    let api = c.dbs.get("revenue_api").unwrap();
    let definition = c
        .strings(&format!("SELECT create_table_query FROM system.tables WHERE database = '{api}' AND name = 'account_revenue_facts'"))
        .await
        .join("");
    assert!(
        definition.contains(&marts::build_db(c, 3)) && definition.contains(&marts::build_db(c, 2))
    );
    assert!(!definition.contains(&marts::build_db(c, 1)));
    assert_eq!(served(&w).await, (Some(3), Some(3)));
    marts::drop_all(c).await;
}
