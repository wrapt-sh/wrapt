//! The read API (plan DT7c D17, task I1) over fixture marts in a build database. The marts are the
//! DDL snapshot of the real dbt output plus the fictional rows below; the figures are computed by
//! hand in the comments. Needs `WRAPT_TEST_CLICKHOUSE_*` (skipped without it).
//!
//! | customer | name | movements |
//! |---|---|---|
//! | A | Acme Robotics | new 5000 (Jan 10), expansion 2000 (Feb 10), churn -7000 inferred (Mar 10) |
//! | B | (none; `birch.example`) | new 4000 (Jan 15), churn -4000 (Feb 15), reactivation 4000 (Mar 15) |
//! | C | Cedar Systems | new 9000 (Jan 20), contraction -3000 (Feb 20), expansion 1000 (Mar 18) |
//! | D | Dune Analytics | new 6000 (Feb 25), contraction -1000 by MRR override (Mar 28) |
//! | E | Ember Games | new 5000 (Mar 25), billed yearly |
//!
//! MRR: end of January 18000, February 19000, March 21000.

use uuid::Uuid;
#[allow(non_upper_case_globals)]
const CrmPii: wrapt_core::principal::DataClass = wrapt_core::principal::DataClass::CrmPii;
#[allow(non_upper_case_globals)]
const Revenue: wrapt_core::principal::DataClass = wrapt_core::principal::DataClass::Revenue;
use wrapt_revenue::{Need, authorize};
use wrapt_revenue_api::{
    CohortMode, CohortPeriod, CohortQuery, CustomerQuery, Granularity, MovementQuery, ReadQuery,
    RevenueError, RevenueReads,
};

use crate::marts;
use crate::support::{Ch, World, admin, agent, guest, member};

fn ch(w: &World) -> &Ch {
    w.ch.as_ref().unwrap()
}

async fn run(w: &World, sql: &str) {
    ch(w)
        .handle
        .client()
        .query_raw(sql)
        .execute()
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

async fn pg_source(w: &World, key: &str, currency: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, currency, reporting_timezone, project_id)
         VALUES ($1, $2, $2, $3, $4, '2026-01-28', $5, 'UTC', '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(id)
    .bind(key)
    .bind(Uuid::now_v7())
    .bind(format!("acct_DT7cRd{key}"))
    .bind(currency)
    .execute(w.test.admin())
    .await
    .unwrap();
    id
}

/// A world with the fixture build published as build 1 of source `demo`.
pub(crate) async fn world(name: &str) -> Option<(World, Uuid)> {
    let w = World::with_clickhouse(name).await?;
    let source = pg_source(&w, "demo", "usd").await;
    let db = marts::build_db(ch(&w), 1);
    marts::create(&ch(&w).handle, &db).await;
    fill(&w, &db).await;
    sqlx::query(
        "INSERT INTO revenue.build (id, number, database, kind, status, trigger, is_current, data_through, started_at, models_ok, tests_passed, tests_warned)
         VALUES ($1, 1, $2, 'incremental', 'published', 'dirty', true, '2026-03-31T12:00:00Z', '2026-03-31T12:00:00Z', 40, 18, 0)",
    )
    .bind(Uuid::now_v7())
    .bind(&db)
    .execute(w.test.admin())
    .await
    .unwrap();
    Some((w, source))
}

async fn fill(w: &World, db: &str) {
    let events = [
        (
            "A",
            "new",
            5000,
            5000,
            "cycle_state",
            "2026-01-10 12:00:00",
            "",
            "in_A1",
        ),
        (
            "A",
            "expansion",
            2000,
            7000,
            "cycle_state",
            "2026-02-10 12:00:00",
            "",
            "in_A2",
        ),
        (
            "A",
            "churn",
            -7000,
            0,
            "terminal_zero_state",
            "2026-03-10 12:00:00",
            "",
            "in_A3",
        ),
        (
            "B",
            "new",
            4000,
            4000,
            "cycle_state",
            "2026-01-15 12:00:00",
            "",
            "in_B1",
        ),
        (
            "B",
            "churn",
            -4000,
            0,
            "cancel_state",
            "2026-02-15 12:00:00",
            "",
            "in_B2",
        ),
        (
            "B",
            "reactivation",
            4000,
            4000,
            "cycle_state",
            "2026-03-15 12:00:00",
            "",
            "in_B3",
        ),
        (
            "C",
            "new",
            9000,
            9000,
            "cycle_state",
            "2026-01-20 12:00:00",
            "",
            "in_C1",
        ),
        (
            "C",
            "contraction",
            -3000,
            6000,
            "cycle_state",
            "2026-02-20 12:00:00",
            "",
            "in_C2",
        ),
        (
            "C",
            "renewal_continuation",
            0,
            6000,
            "cycle_state",
            "2026-03-05 12:00:00",
            "",
            "in_C3",
        ),
        (
            "C",
            "expansion",
            1000,
            7000,
            "cycle_state",
            "2026-03-18 12:00:00",
            "",
            "in_C4",
        ),
        (
            "D",
            "new",
            6000,
            6000,
            "cycle_state",
            "2026-02-25 12:00:00",
            "",
            "in_D1",
        ),
        (
            "D",
            "contraction",
            -1000,
            5000,
            "cycle_state",
            "2026-03-28 12:00:00",
            "override:0192c000-0000-7000-8000-0000000000d1",
            "",
        ),
        (
            "E",
            "new",
            5000,
            5000,
            "cycle_state",
            "2026-03-25 12:00:00",
            "",
            "in_E1",
        ),
    ];
    let values: Vec<String> = events
        .iter()
        .map(|(c, reason, delta, after, state, ts, origin, invoice)| {
            format!("('demo', 'sub_DT7cRd{c}', 'cus_DT7cRd{c}', toDateTime('{ts}', 'UTC'), {delta}, '{reason}', '{state}', {after}, '{origin}', '{invoice}')")
        })
        .collect();
    run(w, &format!("INSERT INTO `{db}`.subscription_mrr_events (source_id, subscription_id, customer_id, event_ts, mrr_delta, reason, state_kind, customer_mrr_after, origin, invoice_id) VALUES {}", values.join(", "))).await;
    run(w, &format!("INSERT INTO `{db}`.subscription_mrr (source_id, subscription_id, customer_id, status, currency, mrr, quantity, paid_seats, free_seats, unlimited_lines, subscription_created_at) VALUES
        ('demo', 'sub_DT7cRdA', 'cus_DT7cRdA', 'past_due', 'usd', 0, 0, 0, 0, 0, toDateTime('2026-01-10 12:00:00', 'UTC')),
        ('demo', 'sub_DT7cRdB', 'cus_DT7cRdB', 'active', 'usd', 4000, 4, 4, 0, 0, toDateTime('2026-01-15 12:00:00', 'UTC')),
        ('demo', 'sub_DT7cRdC', 'cus_DT7cRdC', 'active', 'usd', 7000, 7, 6, 1, 0, toDateTime('2026-01-20 12:00:00', 'UTC')),
        ('demo', 'sub_DT7cRdD', 'cus_DT7cRdD', 'active', 'usd', 5000, 5, 5, 0, 0, toDateTime('2026-02-25 12:00:00', 'UTC')),
        ('demo', 'sub_DT7cRdE', 'cus_DT7cRdE', 'active', 'usd', 5000, 4, 4, 0, 1, toDateTime('2026-03-25 12:00:00', 'UTC'))")).await;
    run(w, &format!("INSERT INTO `{db}`.customer_snapshot (source_id, customer_id, email, customer_name, status, current_mrr, total_quantity, currency) VALUES
        ('demo', 'cus_DT7cRdA', 'billing@acme.example', 'Acme Robotics', 'churned', 0, 0, 'usd'),
        ('demo', 'cus_DT7cRdB', 'ops@birch.example', '', 'active', 4000, 4, 'usd'),
        ('demo', 'cus_DT7cRdC', 'finance@cedar.example', 'Cedar Systems', 'active', 7000, 7, 'usd'),
        ('demo', 'cus_DT7cRdD', 'pay@dune.example', 'Dune Analytics', 'active', 5000, 5, 'usd'),
        ('demo', 'cus_DT7cRdE', 'ap@ember.example', 'Ember Games', 'active', 5000, 4, 'usd')")).await;
    run(w, &format!("INSERT INTO `{db}`.subscription_item_classified (source_id, item_id, subscription_id, price_id, product_name, unit_amount, quantity, recurring_interval, item_kind) VALUES
        ('demo', 'si_A', 'sub_DT7cRdA', 'price_A', 'Team', 1000, 5, 'month', 'seat'),
        ('demo', 'si_B', 'sub_DT7cRdB', 'price_B', 'Team', 1000, 4, 'month', 'seat'),
        ('demo', 'si_C', 'sub_DT7cRdC', 'price_C', 'Team', 1000, 7, 'month', 'seat'),
        ('demo', 'si_D', 'sub_DT7cRdD', 'price_D', 'Pilot', 1000, 5, 'month', 'seat'),
        ('demo', 'si_E', 'sub_DT7cRdE', 'price_E', 'Business', 15000, 4, 'year', 'seat')")).await;
    run(w, &format!("INSERT INTO `{db}`.stg_stripe__invoice_lines (source_id, invoice_id, line_id, customer_id, subscription_id, line_type, line_recurring_interval, line_recurring_interval_count, currency, period_end, amount, invoice_status, invoice_created_ts, invoice_amount_paid) VALUES
        ('demo', 'in_A1', 'il_A1', 'cus_DT7cRdA', 'sub_DT7cRdA', 'subscription', 'month', 1, 'usd', toDateTime('2026-02-10 12:00:00', 'UTC'), 5000, 'paid', toDateTime('2026-01-10 12:00:00', 'UTC'), 5000),
        ('demo', 'in_B1', 'il_B1', 'cus_DT7cRdB', 'sub_DT7cRdB', 'subscription', 'month', 1, 'usd', toDateTime('2026-04-15 12:00:00', 'UTC'), 4000, 'paid', toDateTime('2026-03-15 12:00:00', 'UTC'), 4000),
        ('demo', 'in_C1', 'il_C1', 'cus_DT7cRdC', 'sub_DT7cRdC', 'subscription', 'month', 1, 'usd', toDateTime('2026-04-18 12:00:00', 'UTC'), 7000, 'paid', toDateTime('2026-03-18 12:00:00', 'UTC'), 7000),
        ('demo', 'in_D1', 'il_D1', 'cus_DT7cRdD', 'sub_DT7cRdD', 'subscription', 'month', 1, 'usd', toDateTime('2026-03-25 12:00:00', 'UTC'), 6000, 'paid', toDateTime('2026-02-25 12:00:00', 'UTC'), 6000),
        ('demo', 'in_E1', 'il_E1', 'cus_DT7cRdE', 'sub_DT7cRdE', 'subscription', 'year', 1, 'usd', toDateTime('2027-03-25 12:00:00', 'UTC'), 60000, 'paid', toDateTime('2026-03-25 12:00:00', 'UTC'), 60000)")).await;
    run(w, &format!("INSERT INTO `{db}`.mrr_daily (source_id, date, currency, mrr, arr, active_customers, active_subscriptions, total_quantity, new_mrr, expansion_mrr, contraction_mrr, churn_mrr, reactivation_mrr) VALUES
        ('demo', '2026-01-10', 'usd', 5000, 60000, 1, 1, 5, 5000, 0, 0, 0, 0),
        ('demo', '2026-01-15', 'usd', 9000, 108000, 2, 2, 9, 4000, 0, 0, 0, 0),
        ('demo', '2026-01-20', 'usd', 18000, 216000, 3, 3, 16, 9000, 0, 0, 0, 0),
        ('demo', '2026-02-10', 'usd', 20000, 240000, 3, 3, 16, 0, 2000, 0, 0, 0),
        ('demo', '2026-02-15', 'usd', 16000, 192000, 2, 2, 12, 0, 0, 0, 4000, 0),
        ('demo', '2026-02-20', 'usd', 13000, 156000, 2, 2, 12, 0, 0, 3000, 0, 0),
        ('demo', '2026-02-25', 'usd', 19000, 228000, 3, 3, 17, 6000, 0, 0, 0, 0),
        ('demo', '2026-03-10', 'usd', 12000, 144000, 2, 2, 12, 0, 0, 0, 7000, 0),
        ('demo', '2026-03-15', 'usd', 16000, 192000, 3, 3, 16, 0, 0, 0, 0, 4000),
        ('demo', '2026-03-18', 'usd', 17000, 204000, 3, 3, 16, 0, 1000, 0, 0, 0),
        ('demo', '2026-03-25', 'usd', 22000, 264000, 4, 4, 20, 5000, 0, 0, 0, 0),
        ('demo', '2026-03-28', 'usd', 21000, 252000, 4, 4, 20, 0, 0, 1000, 0, 0)")).await;
    run(w, &format!("INSERT INTO `{db}`.customer_mrr_monthly (source_id, customer_id, snapshot_month, mrr, active_items, is_active_customer) VALUES
        ('demo', 'cus_DT7cRdB', '2026-01-01', 4000, 1, 1), ('demo', 'cus_DT7cRdB', '2026-02-01', 0, 0, 0), ('demo', 'cus_DT7cRdB', '2026-03-01', 4000, 1, 1)")).await;
    run(w, &format!("INSERT INTO `{db}`.customer_activity (source_id, event_ts, customer_id, subscription_id, event_type, amount, currency, description) VALUES
        ('demo', toDateTime64('2026-03-15 12:00:00', 3, 'UTC'), 'cus_DT7cRdB', 'sub_DT7cRdB', 'invoice_paid', 4000, 'usd', 'Payment: $40 USD'),
        ('demo', toDateTime64('2026-03-20 09:00:00', 3, 'UTC'), 'cus_DT7cRdB', 'sub_DT7cRdB', 'refund', 1000, 'usd', 'Refund: $10 USD'),
        ('demo', toDateTime64('2026-02-15 09:00:00', 3, 'UTC'), 'cus_DT7cRdB', 'sub_DT7cRdB', 'invoice_payment_failed', 4000, 'usd', 'Payment failed: $40 USD')")).await;
    run(w, &format!("INSERT INTO `{db}`.cashflow_daily (source_id, date, currency, gross_subscription_cash, gross_cash_in, refunds, transaction_fees, net_cash) VALUES
        ('demo', '2026-01-20', 'usd', 9000, 9000, 0, 270, 9000),
        ('demo', '2026-02-25', 'usd', 6000, 6000, 0, 180, 6000),
        ('demo', '2026-03-02', 'usd', 3000, 3000, 0, 90, 3000),
        ('demo', '2026-03-15', 'usd', 4000, 4000, 1000, 120, 3000),
        ('demo', '2026-03-25', 'usd', 60000, 60000, 0, 1800, 60000),
        ('demo', '2026-03-31', 'usd', 1500, 1500, 0, 45, 1500)")).await;
    run(w, &format!("INSERT INTO `{db}`.metered_revenue_daily (source_id, date, plan_key, product_name, currency, paid_amount_cents, open_amount_cents, line_count) VALUES
        ('demo', '2026-03-10', 'api', 'API calls', 'usd', 1200, 300, 3),
        ('demo', '2026-03-11', 'api', 'API calls', 'usd', 800, 0, 2),
        ('demo', '2026-03-11', 'batch', 'Batch jobs', 'usd', 500, 100, 1)")).await;
    for (table, rows) in [
        (
            "cohort_matrix",
            "('demo', '2026-01-01', 0, 3, 18000, 3, 18000, 100, 100), ('demo', '2026-01-01', 1, 3, 18000, 2, 13000, 72.2, 66.7), ('demo', '2026-01-01', 2, 3, 18000, 2, 11000, 61.1, 66.7), ('demo', '2026-02-01', 0, 1, 6000, 1, 6000, 100, 100), ('demo', '2026-02-01', 1, 1, 6000, 1, 5000, 83.3, 100)",
        ),
        (
            "cohort_matrix_weekly",
            "('demo', '2026-01-05', 0, 2, 9000, 2, 9000, 100, 100)",
        ),
        (
            "cohort_matrix_quarterly",
            "('demo', '2026-01-01', 0, 4, 24000, 4, 24000, 100, 100), ('demo', '2026-01-01', 1, 4, 24000, 3, 22000, 91.7, 75)",
        ),
        (
            "cohort_matrix_yearly",
            "('demo', '2026-01-01', 0, 5, 30000, 5, 30000, 100, 100), ('demo', '2026-01-01', 1, 5, 30000, 4, 33000, 110, 80)",
        ),
    ] {
        run(w, &format!("INSERT INTO `{db}`.{table} (source_id, cohort_month, period_offset, cohort_size, initial_mrr, retained_customers, retained_mrr, revenue_retention_pct, logo_retention_pct) VALUES {rows}")).await;
    }
}

/// Links customer C to the CRM company C-7 and puts a live MRR override on D's subscription.
pub(crate) async fn link_and_override(w: &World, source: Uuid) {
    let company = w.crm.add_company("C-7", "Cedar Systems Inc");
    sqlx::query(
        "INSERT INTO revenue.customer_link (id, source_id, stripe_customer_id, account_ref, account_method, account_confidence, company_id, company_key, company_method, company_confidence)
         VALUES ($1, $2, 'cus_DT7cRdC', 'quince:ws_cedar', 'product_trait', 1, $3, 'C-7', 'manual', 1)",
    )
    .bind(Uuid::now_v7())
    .bind(source)
    .bind(company.id)
    .execute(w.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO revenue.mrr_override (id, source_id, stripe_subscription_id, stripe_customer_id, mrr_cents, currency, effective_from, reason)
         VALUES ($1, $2, 'sub_DT7cRdD', 'cus_DT7cRdD', 5000, 'usd', '2026-03-28T00:00:00Z', 'Custom contract')",
    )
    .bind(Uuid::now_v7())
    .bind(source)
    .execute(w.test.admin())
    .await
    .unwrap();
}

fn svc(w: &World) -> wrapt_revenue::Service {
    wrapt_revenue::service(w.deps.clone())
}

pub(crate) fn march() -> ReadQuery {
    ReadQuery {
        from: Some("2026-03-01".into()),
        to: Some("2026-03-31".into()),
        ..ReadQuery::default()
    }
}

fn pii_reader() -> wrapt_core::principal::Principal {
    member(&[Revenue, CrmPii])
}

#[tokio::test]
async fn the_summary_tiles_follow_the_definitions_on_a_hand_computed_fixture() {
    let Some((w, source)) = world("rd_summary").await else {
        return;
    };
    link_and_override(&w, source).await;
    let summary = svc(&w)
        .summary(&w.cx(member(&[Revenue])), &march())
        .await
        .unwrap();
    let t = &summary.tiles;
    // MRR 21000 at the end of March against 19000 at the end of February.
    assert_eq!((t.mrr_cents, t.previous_mrr_cents), (21_000, 19_000));
    assert_eq!(t.mrr_change_bp, Some(1053)); // 21000 / 19000 - 1 = 10.526 %
    assert_eq!(t.arr_cents, 252_000); // MRR x 12
    // In: new 5000 + expansion 1000 + reactivation 4000; out: contraction 1000 + churn 7000.
    assert_eq!(
        (t.mrr_in_cents, t.mrr_out_cents, t.net_new_mrr_cents),
        (10_000, 8_000, 2_000)
    );
    assert_eq!(
        (t.active_customers, t.active_subscriptions, t.seats),
        (4, 4, 20)
    );
    assert_eq!(t.churned_customers, 1);
    assert_eq!(t.gross_mrr_churn_bp, Some(4211)); // (7000 + 1000) / 19000
    assert_eq!(t.net_mrr_retention_bp, Some(8421)); // (19000 + 1000 + 4000 - 1000 - 7000) / 19000
    assert_eq!(t.arpa_cents, Some(5250)); // 21000 / 4
    assert_eq!(t.arpa_per_seat_cents, Some(1050)); // 21000 / 20
    assert_eq!(summary.non_stripe_mrr_bp, 2381); // the 5000 override of 21000
    assert_eq!(summary.currency, "usd");
    assert_eq!(summary.source, "demo"); // one source: the default
    assert_eq!(summary.definitions.len(), 6);
    insta::assert_json_snapshot!("summary", summary);
    w.test.close().await.unwrap();
}

/// A2-8: the default period follows the published build's reporting time zone, not UTC.
#[tokio::test]
async fn default_periods_use_the_builds_reporting_time_zone() {
    let Some((w, _source)) = world("rd_tz").await else {
        return;
    };
    // 2026-03-31 23:30 UTC is 2026-04-01 00:30 in London (BST since 29 March).
    sqlx::query(
        "UPDATE revenue.build SET data_through = '2026-03-31T23:30:00Z', reporting_timezone = 'Europe/London' WHERE is_current",
    )
    .execute(w.test.admin())
    .await
    .unwrap();
    let summary = svc(&w)
        .summary(&w.cx(member(&[Revenue])), &ReadQuery::default())
        .await
        .unwrap();
    assert_eq!(
        (summary.from.as_str(), summary.to.as_str()),
        ("2026-04-01", "2026-04-01")
    );
    // A movement at 23:15 UTC on 31 March is 1 April in London: the SQL dates follow the zone.
    let db = marts::build_db(ch(&w), 1);
    run(&w, &format!("INSERT INTO `{db}`.subscription_mrr_events (source_id, subscription_id, customer_id, event_ts, mrr_delta, reason, state_kind, customer_mrr_after, origin, invoice_id) VALUES ('demo', 'sub_DT7cRdB', 'cus_DT7cRdB', toDateTime('2026-03-31 23:15:00', 'UTC'), 500, 'expansion', 'cycle_state', 4500, '', 'in_tz')")).await;
    let moved = svc(&w)
        .largest_movements(
            &w.cx(member(&[Revenue])),
            &MovementQuery {
                from: Some("2026-04-01".into()),
                to: Some("2026-04-01".into()),
                ..MovementQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(moved.total, 1, "{moved:?}");
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn movements_come_by_type_with_the_net_and_the_largest_first() {
    let Some((w, source)) = world("rd_movements").await else {
        return;
    };
    link_and_override(&w, source).await;
    let s = svc(&w);
    let cx = w.cx(member(&[Revenue]));
    let series = s
        .movement_series(
            &cx,
            &ReadQuery {
                from: Some("2026-01-01".into()),
                to: Some("2026-03-31".into()),
                granularity: Some(Granularity::Month),
                ..ReadQuery::default()
            },
        )
        .await
        .unwrap();
    insta::assert_json_snapshot!("movement_series", series);
    let march = series.items.last().unwrap();
    assert_eq!(
        (march.period.as_str(), march.net_cents),
        ("2026-03-01", 2_000)
    );
    assert_eq!(
        (march.contraction_cents, march.churn_cents),
        (-1_000, -7_000)
    );

    let mrr = s
        .mrr_series(
            &cx,
            &ReadQuery {
                from: Some("2026-01-01".into()),
                to: Some("2026-03-31".into()),
                ..ReadQuery::default()
            },
        )
        .await
        .unwrap();
    let months: Vec<_> = mrr
        .items
        .iter()
        .map(|p| (p.period.as_str(), p.mrr_cents))
        .collect();
    assert_eq!(
        months,
        [
            ("2026-01-01", 18_000),
            ("2026-02-01", 19_000),
            ("2026-03-01", 21_000)
        ]
    );

    let largest = s
        .largest_movements(
            &cx,
            &MovementQuery {
                from: Some("2026-03-01".into()),
                to: Some("2026-03-31".into()),
                limit: Some(3),
                ..MovementQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(largest.total, 5);
    let names: Vec<_> = largest
        .items
        .iter()
        .map(|m| m.customer.name.as_str())
        .collect();
    assert_eq!(names, ["Acme Robotics", "Ember Games", "birch.example"]);
    insta::assert_json_snapshot!("largest", largest);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn activities_show_before_and_after_and_label_overrides_and_inferred_churn() {
    let Some((w, source)) = world("rd_activities").await else {
        return;
    };
    link_and_override(&w, source).await;
    let list = svc(&w)
        .activities(
            &w.cx(member(&[Revenue])),
            &MovementQuery {
                from: Some("2026-03-01".into()),
                to: Some("2026-03-31".into()),
                ..MovementQuery::default()
            },
        )
        .await
        .unwrap();
    // Newest first: D's override (Mar 28), E (25), C (18), B (15), A (10).
    let kinds: Vec<_> = list
        .items
        .iter()
        .map(|m| (m.customer.name.as_str(), m.kind.as_str()))
        .collect();
    assert_eq!(
        kinds,
        [
            ("Dune Analytics", "contraction"),
            ("Ember Games", "new"),
            ("Cedar Systems", "expansion"),
            ("birch.example", "reactivation"),
            ("Acme Robotics", "churn"),
        ]
    );
    let d = &list.items[0];
    assert!(d.mrr_override);
    assert_eq!(d.detail.as_deref(), Some("MRR override"));
    assert_eq!(
        (d.mrr_before_cents, d.mrr_after_cents, d.mrr_delta_cents),
        (6_000, 5_000, -1_000)
    );
    let a = &list.items[4];
    assert!(a.inferred);
    assert_eq!(a.detail.as_deref(), Some("Payment stopped"));
    assert_eq!((a.mrr_before_cents, a.mrr_after_cents), (7_000, 0));
    assert_eq!(a.plan.as_deref(), Some("Team"));
    assert_eq!(list.items[1].billing_interval.as_deref(), Some("year"));
    // The linked company comes with its CRM name.
    let c = &list.items[2].customer;
    assert_eq!(
        c.company
            .as_ref()
            .map(|x| (x.key.as_str(), x.name.as_str())),
        Some(("C-7", "Cedar Systems Inc"))
    );
    insta::assert_json_snapshot!("activities", list);

    // A kind filter.
    let churn = svc(&w)
        .activities(
            &w.cx(member(&[Revenue])),
            &MovementQuery {
                from: Some("2026-01-01".into()),
                to: Some("2026-03-31".into()),
                kind: Some("churn".into()),
                ..MovementQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(churn.total, 2);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn cohorts_come_in_four_periods_and_both_modes() {
    let Some((w, _)) = world("rd_cohorts").await else {
        return;
    };
    let s = svc(&w);
    let cx = w.cx(member(&[Revenue]));
    let monthly = s.cohorts(&cx, &CohortQuery::default()).await.unwrap();
    assert_eq!(monthly.period, CohortPeriod::Month);
    assert_eq!(monthly.mode, CohortMode::Revenue);
    let january = &monthly.cohorts[0];
    assert_eq!(
        (
            january.cohort.as_str(),
            january.size,
            january.initial_mrr_cents
        ),
        ("2026-01-01", 3, 18_000)
    );
    let cells: Vec<_> = january
        .cells
        .iter()
        .map(|c| (c.offset, c.revenue_retention_bp, c.logo_retention_bp))
        .collect();
    // 13000 / 18000 = 72.22 %, 2 / 3 = 66.67 %; 11000 / 18000 = 61.11 %.
    assert_eq!(
        cells,
        [(0, 10_000, 10_000), (1, 7_222, 6_667), (2, 6_111, 6_667)]
    );
    assert_eq!(monthly.cohorts[1].cells[1].revenue_retention_bp, 8_333);
    insta::assert_json_snapshot!("cohorts_month", monthly);
    for (period, mode) in [
        (CohortPeriod::Week, CohortMode::Logo),
        (CohortPeriod::Quarter, CohortMode::Revenue),
        (CohortPeriod::Year, CohortMode::Logo),
    ] {
        let m = s
            .cohorts(
                &cx,
                &CohortQuery {
                    period: Some(period),
                    mode: Some(mode),
                    ..CohortQuery::default()
                },
            )
            .await
            .unwrap();
        assert_eq!((m.period, m.mode), (period, mode));
        insta::assert_json_snapshot!(format!("cohorts_{}", period.as_str()), m);
    }
    // Retention above 100 % when expansion outgrew churn (yearly: 33000 / 30000).
    let yearly = s
        .cohorts(
            &cx,
            &CohortQuery {
                period: Some(CohortPeriod::Year),
                ..CohortQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(yearly.cohorts[0].cells[1].revenue_retention_bp, 11_000);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn customers_list_with_seats_search_filters_and_a_keyset_cursor() {
    let Some((w, source)) = world("rd_customers").await else {
        return;
    };
    link_and_override(&w, source).await;
    let s = svc(&w);
    let cx = w.cx(member(&[Revenue]));
    let all = s.customers(&cx, &CustomerQuery::default()).await.unwrap();
    let names: Vec<_> = all.items.iter().map(|c| c.customer.name.as_str()).collect();
    // Active customers by MRR, ties by customer: C 7000, D 5000, E 5000, B 4000. A churned.
    assert_eq!(
        names,
        [
            "Cedar Systems",
            "Dune Analytics",
            "Ember Games",
            "birch.example"
        ]
    );
    assert_eq!(all.total, 4);
    assert_eq!(
        (
            all.seats.total,
            all.seats.paid,
            all.seats.free,
            all.seats.unlimited_customers
        ),
        (20, 19, 1, 1)
    );
    // Paid seats of the customers without an unlimited line: (4 + 6 + 5) / 3.
    assert!((all.seats.average_paid_per_customer - 5.0).abs() < 1e-9);
    let cedar = &all.items[0];
    assert_eq!(
        (
            cedar.plan.as_deref(),
            cedar.billing_interval.as_deref(),
            cedar.seats
        ),
        (Some("Team"), Some("month"), 7)
    );
    assert_eq!(cedar.paying_since.as_deref(), Some("2026-01-20"));
    assert_eq!(all.items[2].billing_interval.as_deref(), Some("year"));
    assert_eq!(
        cedar.customer.company.as_ref().unwrap().name,
        "Cedar Systems Inc"
    );
    assert!(cedar.email.is_none(), "the email needs dc:crm.pii");
    insta::assert_json_snapshot!("customers", all);

    // Search by name, by email domain, by Stripe id.
    for (q, expect) in [
        ("cedar", "Cedar Systems"),
        ("birch.example", "birch.example"),
        ("cus_DT7cRdD", "Dune Analytics"),
    ] {
        let found = s
            .customers(
                &cx,
                &CustomerQuery {
                    q: Some(q.into()),
                    ..CustomerQuery::default()
                },
            )
            .await
            .unwrap();
        let got: Vec<_> = found
            .items
            .iter()
            .map(|c| c.customer.name.as_str())
            .collect();
        assert_eq!(got, [expect], "search {q}");
    }
    // Filters.
    let team = s
        .customers(
            &cx,
            &CustomerQuery {
                plan: Some("Team".into()),
                ..CustomerQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(team.total, 2);
    let yearly = s
        .customers(
            &cx,
            &CustomerQuery {
                interval: Some("year".into()),
                ..CustomerQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(yearly.items.len(), 1);
    let churned = s
        .customers(
            &cx,
            &CustomerQuery {
                status: Some("churned".into()),
                ..CustomerQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(churned.items[0].customer.name, "Acme Robotics");
    let cohort = s
        .customers(
            &cx,
            &CustomerQuery {
                status: Some("all".into()),
                cohort: Some("2026-01-01".into()),
                ..CustomerQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(cohort.total, 3);
    let mapped = s
        .customers(
            &cx,
            &CustomerQuery {
                mapped: Some(true),
                ..CustomerQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(mapped.items.len(), 1);
    let unmapped = s
        .customers(
            &cx,
            &CustomerQuery {
                mapped: Some(false),
                ..CustomerQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(unmapped.total, 3);
    let mid = s
        .customers(
            &cx,
            &CustomerQuery {
                mrr_min: Some(4500),
                mrr_max: Some(5500),
                ..CustomerQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(mid.total, 2);

    // A keyset cursor walks the list without gaps.
    let first = s
        .customers(
            &cx,
            &CustomerQuery {
                limit: Some(3),
                ..CustomerQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!((first.items.len(), first.total), (3, 4));
    let cursor = first.next_cursor.clone().expect("a next page");
    let second = s
        .customers(
            &cx,
            &CustomerQuery {
                limit: Some(3),
                cursor: Some(cursor),
                ..CustomerQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(second.items.len(), 1);
    assert_eq!(second.items[0].customer.name, "birch.example");
    assert!(second.next_cursor.is_none());

    // With dc:crm.pii the email shows.
    let pii = s
        .customers(&w.cx(pii_reader()), &CustomerQuery::default())
        .await
        .unwrap();
    assert_eq!(pii.items[0].email.as_deref(), Some("finance@cedar.example"));
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_customer_page_has_history_subscriptions_movements_invoices_payments_and_the_mapping() {
    let Some((w, source)) = world("rd_customer").await else {
        return;
    };
    link_and_override(&w, source).await;
    let s = svc(&w);
    let b = s
        .customer(&w.cx(member(&[Revenue])), "demo", "cus_DT7cRdB")
        .await
        .unwrap();
    assert_eq!(b.customer.customer.name, "birch.example");
    assert!(b.customer.email.is_none() && b.link.is_none());
    let history: Vec<_> = b.mrr_history.iter().map(|p| p.mrr_cents).collect();
    assert_eq!(history, [4_000, 0, 4_000]);
    assert_eq!(b.subscriptions.len(), 1);
    assert_eq!(b.subscriptions[0].items[0].product, "Team");
    let kinds: Vec<_> = b.movements.iter().map(|m| m.kind.as_str()).collect();
    assert_eq!(kinds, ["reactivation", "churn", "new"]);
    assert_eq!(b.invoices.len(), 1);
    assert_eq!(b.invoices[0].amount_paid_cents, 4_000);
    assert_eq!(b.payments.len(), 2);
    assert_eq!(b.refunds.len(), 1);
    assert_eq!(b.refunds[0].amount_cents, 1_000);
    insta::assert_json_snapshot!("customer_b", b);

    let c = s
        .customer(&w.cx(pii_reader()), "demo", "cus_DT7cRdC")
        .await
        .unwrap();
    assert_eq!(c.customer.email.as_deref(), Some("finance@cedar.example"));
    let link = c.link.unwrap();
    assert_eq!(link.company.unwrap().name, "Cedar Systems Inc");
    assert_eq!(link.company_method.as_deref(), Some("manual"));
    assert_eq!(link.account_method.as_deref(), Some("product_trait"));

    let missing = s
        .customer(&w.cx(member(&[Revenue])), "demo", "cus_nobody")
        .await;
    assert_eq!(missing.unwrap_err(), RevenueError::NotFound);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn cash_flow_has_five_windows_a_daily_split_and_a_prepayments_table() {
    let Some((w, source)) = world("rd_cashflow").await else {
        return;
    };
    link_and_override(&w, source).await;
    let report = svc(&w)
        .cashflow(&w.cx(member(&[Revenue])), &ReadQuery::default())
        .await
        .unwrap();
    assert_eq!(report.as_of, "2026-03-31");
    let windows: Vec<_> = report
        .windows
        .iter()
        .map(|x| {
            (
                x.key.as_str(),
                x.gross_cents,
                x.refunds_cents,
                x.fees_cents,
                x.net_cents,
            )
        })
        .collect();
    assert_eq!(
        windows,
        [
            ("today", 1_500, 0, 45, 1_500),
            ("d7", 61_500, 0, 1_845, 61_500),
            ("d30", 68_500, 1_000, 2_055, 67_500),
            ("prev30", 6_000, 0, 180, 6_000),
            ("all", 83_500, 1_000, 2_505, 82_500),
        ]
    );
    // The annual invoice of E is a prepayment; the rest is monthly.
    let day = report
        .series
        .iter()
        .find(|d| d.date == "2026-03-25")
        .unwrap();
    assert_eq!((day.monthly_cents, day.prepayments_cents), (0, 60_000));
    let day = report
        .series
        .iter()
        .find(|d| d.date == "2026-03-15")
        .unwrap();
    assert_eq!((day.monthly_cents, day.refunds_cents), (4_000, 1_000));
    assert_eq!(report.prepayments.len(), 1);
    assert_eq!(report.prepayments[0].customer.name, "Ember Games");
    assert_eq!(report.prepayments[0].what, "Business, billed yearly");
    insta::assert_json_snapshot!("cashflow", report);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn churn_has_rates_per_bucket_and_the_churned_and_reactivated_lists() {
    let Some((w, source)) = world("rd_churn").await else {
        return;
    };
    link_and_override(&w, source).await;
    let report = svc(&w)
        .churn(
            &w.cx(member(&[Revenue])),
            &ReadQuery {
                from: Some("2026-01-01".into()),
                to: Some("2026-03-31".into()),
                ..ReadQuery::default()
            },
        )
        .await
        .unwrap();
    let rows: Vec<_> = report
        .series
        .iter()
        .map(|b| {
            (
                b.period.as_str(),
                b.start_mrr_cents,
                b.churned_customers,
                b.gross_mrr_churn_bp,
                b.net_mrr_churn_bp,
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("2026-01-01", 0, 0, None, None),
            // start 18000; (4000 + 3000) / 18000; (7000 - 2000) / 18000
            ("2026-02-01", 18_000, 1, Some(3_889), Some(2_778)),
            // start 19000; (7000 + 1000) / 19000; (7000 + 1000 - 1000 - 4000) / 19000
            ("2026-03-01", 19_000, 1, Some(4_211), Some(1_579)),
        ]
    );
    let churned: Vec<_> = report
        .churned
        .iter()
        .map(|m| (m.customer.name.as_str(), m.detail.as_deref()))
        .collect();
    assert_eq!(
        churned,
        [
            ("Acme Robotics", Some("Payment stopped")),
            ("birch.example", None)
        ]
    );
    assert_eq!(report.reactivated.len(), 1);
    assert_eq!(report.reactivated[0].customer.name, "birch.example");
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn metered_revenue_is_listed_per_day_and_plan_paid_versus_open() {
    let Some((w, _)) = world("rd_metered").await else {
        return;
    };
    let report = svc(&w)
        .metered(&w.cx(member(&[Revenue])), &march())
        .await
        .unwrap();
    assert_eq!((report.paid_cents, report.open_cents), (2_500, 400));
    let rows: Vec<_> = report
        .items
        .iter()
        .map(|r| {
            (
                r.date.as_str(),
                r.plan_key.as_str(),
                r.paid_cents,
                r.open_cents,
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("2026-03-10", "api", 1_200, 300),
            ("2026-03-11", "api", 800, 0),
            ("2026-03-11", "batch", 500, 100)
        ]
    );
    insta::assert_json_snapshot!("metered", report);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn source_all_needs_one_currency_and_one_source_is_the_default() {
    let Some((w, _)) = world("rd_sources").await else {
        return;
    };
    let s = svc(&w);
    let cx = w.cx(member(&[Revenue]));
    let all = ReadQuery {
        source: Some("all".into()),
        ..march()
    };
    assert_eq!(s.summary(&cx, &all).await.unwrap().source, "all");
    pg_source(&w, "euro", "eur").await;
    for q in [all.clone(), march()] {
        assert_eq!(
            s.summary(&cx, &q).await.unwrap_err(),
            RevenueError::CurrenciesDiffer
        );
    }
    let demo = ReadQuery {
        source: Some("demo".into()),
        ..march()
    };
    assert_eq!(s.summary(&cx, &demo).await.unwrap().tiles.mrr_cents, 21_000);
    let unknown = ReadQuery {
        source: Some("nope".into()),
        ..march()
    };
    assert_eq!(
        s.summary(&cx, &unknown).await.unwrap_err(),
        RevenueError::NotFound
    );
    let reversed = ReadQuery {
        from: Some("2026-04-01".into()),
        to: Some("2026-03-01".into()),
        source: Some("demo".into()),
        ..ReadQuery::default()
    };
    assert!(matches!(
        s.summary(&cx, &reversed).await.unwrap_err(),
        RevenueError::Invalid(_)
    ));
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn nothing_is_readable_without_dc_revenue_and_before_the_first_build() {
    let Some((w, _)) = world("rd_access").await else {
        return;
    };
    let s = svc(&w);
    let q = march();
    for who in [member(&[]), admin(&[])] {
        let cx = w.cx(who);
        assert_eq!(
            s.summary(&cx, &q).await.unwrap_err(),
            RevenueError::DataClassRequired,
            "summary"
        );
        assert!(s.customers(&cx, &CustomerQuery::default()).await.is_err());
        assert!(s.cohorts(&cx, &CohortQuery::default()).await.is_err());
        assert!(s.customer(&cx, "demo", "cus_DT7cRdB").await.is_err());
    }
    // A guest does not see the module at all; an agent with the scope reads.
    assert_eq!(
        s.summary(&w.cx(guest(&[Revenue])), &q).await.unwrap_err(),
        RevenueError::NotFound
    );
    s.summary(
        &w.cx(agent(&[Revenue], &["revenue:read", "dc:revenue"])),
        &q,
    )
    .await
    .unwrap();
    authorize(&member(&[Revenue]), Need::Read).unwrap();

    // No build published: the screens get the empty-state answer.
    sqlx::query("UPDATE revenue.build SET is_current = false")
        .execute(w.test.admin())
        .await
        .unwrap();
    w.clock.advance(jiff::SignedDuration::from_secs(60));
    assert_eq!(
        s.summary(&w.cx(member(&[Revenue])), &q).await.unwrap_err(),
        RevenueError::NotPublished
    );
    w.test.close().await.unwrap();
}

fn lines(csv: &str) -> Vec<&str> {
    csv.lines().collect()
}

#[tokio::test]
async fn every_table_and_the_monthly_series_export_as_csv_without_the_pii_a_caller_may_not_see() {
    use wrapt_revenue::csv;
    let Some((w, source)) = world("rd_csv").await else {
        return;
    };
    link_and_override(&w, source).await;
    let s = svc(&w);
    let cx = w.cx(member(&[Revenue]));
    let year = ReadQuery {
        from: Some("2026-01-01".into()),
        to: Some("2026-03-31".into()),
        ..ReadQuery::default()
    };

    let mrr = csv::mrr_series(&s.mrr_series(&cx, &year).await.unwrap());
    assert_eq!(
        lines(&mrr),
        [
            "period,mrr_cents,arr_cents,currency",
            "2026-01-01,18000,216000,usd",
            "2026-02-01,19000,228000,usd",
            "2026-03-01,21000,252000,usd"
        ]
    );
    let series = csv::movement_series(&s.movement_series(&cx, &year).await.unwrap());
    assert_eq!(
        lines(&series)[0],
        "period,new_cents,expansion_cents,reactivation_cents,contraction_cents,churn_cents,net_cents,currency"
    );
    assert_eq!(
        lines(&series)[3],
        "2026-03-01,5000,1000,4000,-1000,-7000,2000,usd"
    );

    let moves = s
        .activities(
            &cx,
            &MovementQuery {
                from: Some("2026-03-01".into()),
                to: Some("2026-03-31".into()),
                ..MovementQuery::default()
            },
        )
        .await
        .unwrap();
    let text = csv::movements(&moves);
    assert_eq!(lines(&text).len(), 6);
    assert!(lines(&text)[0].starts_with("at,customer,company,kind,mrr_delta_cents"));
    assert!(text.contains("Cedar Systems,Cedar Systems Inc (C-7),expansion,1000,6000,7000"));
    assert!(text.contains("MRR override") && text.contains("Payment stopped"));

    let customers = s.customers(&cx, &CustomerQuery::default()).await.unwrap();
    let text = csv::customers(&customers);
    assert!(
        lines(&text)[0]
            .starts_with("customer,company,email,plan,billing_interval,seats,mrr_cents,currency")
    );
    assert!(!text.contains('@'), "no email without dc:crm.pii: {text}");
    let with_pii = s
        .customers(&w.cx(pii_reader()), &CustomerQuery::default())
        .await
        .unwrap();
    assert!(csv::customers(&with_pii).contains("finance@cedar.example"));

    let cohorts = csv::cohorts(&s.cohorts(&cx, &CohortQuery::default()).await.unwrap());
    assert_eq!(
        lines(&cohorts)[0],
        "cohort,size,initial_mrr_cents,offset,customers,mrr_cents,revenue_retention_bp,logo_retention_bp,currency"
    );
    assert_eq!(
        lines(&cohorts)[2],
        "2026-01-01,3,18000,1,2,13000,7222,6667,usd"
    );

    let cash = s.cashflow(&cx, &ReadQuery::default()).await.unwrap();
    assert!(
        csv::cashflow(&cash, "series")
            .unwrap()
            .contains("2026-03-25,0,60000,0,1800,usd")
    );
    assert!(
        csv::cashflow(&cash, "prepayments")
            .unwrap()
            .contains("Ember Games,\"Business, billed yearly\",60000")
    );
    assert!(
        csv::cashflow(&cash, "windows")
            .unwrap()
            .contains("d30,Last 30 days,2026-03-02,2026-03-31,68500,1000,2055,67500")
    );
    assert!(csv::cashflow(&cash, "nope").is_none());

    let churn = s.churn(&cx, &year).await.unwrap();
    assert!(
        csv::churn(&churn, "series")
            .unwrap()
            .contains("2026-03-01,19000,1,7000,1000,1000,4000,4211,1579")
    );
    assert!(
        csv::churn(&churn, "churned")
            .unwrap()
            .contains("Acme Robotics")
    );
    assert!(
        csv::churn(&churn, "reactivated")
            .unwrap()
            .contains("birch.example")
    );

    let metered = csv::metered(&s.metered(&cx, &march()).await.unwrap());
    assert_eq!(
        lines(&metered)[1],
        "2026-03-10,api,API calls,1200,300,3,usd"
    );
    w.test.close().await.unwrap();
}

#[test]
fn csv_cells_are_quoted_and_text_that_could_run_as_a_formula_is_defused() {
    use wrapt_revenue::csv::{cell, text};
    assert_eq!(cell("plain"), "plain");
    assert_eq!(cell("a,b"), "\"a,b\"");
    assert_eq!(cell("say \"hi\""), "\"say \"\"hi\"\"\"");
    assert_eq!(text("=SUM(A1)"), "'=SUM(A1)");
    assert_eq!(text("+1"), "'+1");
    assert_eq!(text("-x"), "'-x");
    assert_eq!(text("@home"), "'@home");
    assert_eq!(text("Acme"), "Acme");
}

#[tokio::test]
async fn a_saved_segment_filters_the_customer_and_movement_lists_and_an_unknown_one_is_404() {
    use wrapt_revenue_api::{CreateSegment, RevenueConfig, SegmentFilter};
    let Some((w, source)) = world("rd_segment").await else {
        return;
    };
    link_and_override(&w, source).await;
    let s = svc(&w);
    let cx = w.cx(member(&[Revenue]));
    let segment = |filter: SegmentFilter| {
        let s = s.clone();
        let cx = w.cx(member(&[Revenue]));
        async move {
            s.create_segment(
                &cx,
                CreateSegment {
                    name: "Fixture".to_owned(),
                    filter,
                },
            )
            .await
            .unwrap()
            .id
            .to_string()
        }
    };
    let team = segment(SegmentFilter {
        plan: Some("Team".into()),
        ..SegmentFilter::default()
    })
    .await;
    let plan_only = s
        .customers(
            &cx,
            &CustomerQuery {
                plan: Some("Team".into()),
                ..CustomerQuery::default()
            },
        )
        .await
        .unwrap();
    let by_segment = s
        .customers(
            &cx,
            &CustomerQuery {
                segment: Some(team.clone()),
                ..CustomerQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(by_segment.total, 2);
    assert_eq!(by_segment.items, plan_only.items);
    // The query's own filters win over the segment's.
    let overridden = s
        .customers(
            &cx,
            &CustomerQuery {
                segment: Some(team.clone()),
                plan: Some("Business".into()),
                ..CustomerQuery::default()
            },
        )
        .await
        .unwrap();
    assert!(
        overridden
            .items
            .iter()
            .all(|c| c.plan.as_deref() != Some("Team"))
    );
    // A combined segment: Team and at least 6000 of MRR is Cedar Systems alone.
    let big = segment(SegmentFilter {
        plan: Some("Team".into()),
        mrr_min: Some(6_000),
        ..SegmentFilter::default()
    })
    .await;
    let big_list = s
        .customers(
            &cx,
            &CustomerQuery {
                segment: Some(big.clone()),
                ..CustomerQuery::default()
            },
        )
        .await
        .unwrap();
    let names: Vec<_> = big_list
        .items
        .iter()
        .map(|c| c.customer.name.as_str())
        .collect();
    assert_eq!(names, ["Cedar Systems"]);
    // Movements: only the segment's customers.
    let q = |segment: Option<String>| MovementQuery {
        from: Some("2026-01-01".into()),
        to: Some("2026-03-31".into()),
        segment,
        ..MovementQuery::default()
    };
    let everything = s.activities(&cx, &q(None)).await.unwrap();
    let cedar_only = s.activities(&cx, &q(Some(big))).await.unwrap();
    assert!(!cedar_only.items.is_empty());
    assert!(cedar_only.total < everything.total);
    assert!(
        cedar_only
            .items
            .iter()
            .all(|m| m.customer.name == "Cedar Systems")
    );
    let team_names: Vec<String> = s
        .customers(
            &cx,
            &CustomerQuery {
                plan: Some("Team".into()),
                status: Some("all".into()),
                ..CustomerQuery::default()
            },
        )
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|c| c.customer.name)
        .collect();
    let largest = s.largest_movements(&cx, &q(Some(team))).await.unwrap();
    assert!(!largest.items.is_empty());
    assert!(
        largest
            .items
            .iter()
            .all(|m| team_names.contains(&m.customer.name))
    );
    assert!(largest.total < everything.total);
    // Unknown or malformed ids are 404, not an empty list.
    for bad in [Uuid::now_v7().to_string(), "not-an-id".to_owned()] {
        assert_eq!(
            s.customers(
                &cx,
                &CustomerQuery {
                    segment: Some(bad.clone()),
                    ..CustomerQuery::default()
                }
            )
            .await
            .unwrap_err(),
            RevenueError::NotFound
        );
        assert_eq!(
            s.activities(&cx, &q(Some(bad))).await.unwrap_err(),
            RevenueError::NotFound
        );
    }
    w.test.close().await.unwrap();
}
