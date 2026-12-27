//! Fixture marts in a build database: the DDL snapshot of the real dbt output
//! (`tests/fixtures/marts.sql`, which CI diffs against a real build) plus a few fictional rows.
//! Shared by the publish and the build workflow tests.
#![allow(dead_code)]

use wrapt_clickhouse::ClickHouse;

use crate::support::Ch;

const DDL: &str = include_str!("../fixtures/marts.sql");

/// Fixture movements: base total of `abs(mrr_delta_cents)` over the published facts (scale 1).
pub const FACTS_BASE: i64 = 38_000;
/// Fixture first-movement MRR over the mapped accounts (scale 1).
pub const SUMMARY_BASE: i64 = 18_000;

/// The CRM company ids of the linked fixture customers A and C (fictional).
pub const COMPANY_A: &str = "0192c000-0000-7000-8000-0000000000a1";
/// See [`COMPANY_A`].
pub const COMPANY_C: &str = "0192c000-0000-7000-8000-0000000000c3";

pub fn stem(ch: &Ch) -> String {
    ch.raw().strip_suffix("_raw").unwrap().to_owned()
}

pub fn build_db(ch: &Ch, number: i64) -> String {
    format!("{}_b{number}", stem(ch))
}

async fn run(ch: &ClickHouse, sql: &str) {
    ch.client()
        .query_raw(sql)
        .execute()
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// Creates the database and the empty marts.
pub async fn create(ch: &ClickHouse, db: &str) {
    run(ch, &format!("CREATE DATABASE IF NOT EXISTS `{db}`")).await;
    for statement in DDL.split(";\n") {
        let statement: String = statement
            .lines()
            .filter(|l| !l.starts_with("--"))
            .collect::<Vec<_>>()
            .join("\n");
        if statement.trim().is_empty() {
            continue;
        }
        run(
            ch,
            &statement
                .replace("CREATE TABLE ", "CREATE TABLE IF NOT EXISTS ")
                .replace("${build}", &format!("`{db}`")),
        )
        .await;
    }
}

/// Fills the marts with three customers (source `demo`); `scale` multiplies every amount, so a
/// test can tell which build a view reads.
///
/// | customer | movements |
/// |---|---|
/// | `cus_DT7cFixA` | new 5000, expansion 2000, churn -7000 (inferred) |
/// | `cus_DT7cFixB` | new 4000, churn -4000, reactivation 4000 |
/// | `cus_DT7cFixC` | new 9000, contraction -3000 (subscription past due, billed yearly) |
///
/// Two more events must not be published: a zero expansion and a renewal continuation.
pub async fn fill(ch: &ClickHouse, db: &str, scale: i64) {
    let k = scale;
    let rows = [
        (
            "A",
            "new",
            5000 * k,
            5000 * k,
            "cycle_state",
            "2026-01-10 12:00:00",
        ),
        (
            "A",
            "expansion",
            2000 * k,
            7000 * k,
            "cycle_state",
            "2026-02-10 12:00:00",
        ),
        (
            "A",
            "expansion",
            0,
            7000 * k,
            "cycle_state",
            "2026-02-11 12:00:00",
        ),
        (
            "A",
            "churn",
            -7000 * k,
            0,
            "terminal_zero_state",
            "2026-03-10 12:00:00",
        ),
        (
            "B",
            "new",
            4000 * k,
            4000 * k,
            "cycle_state",
            "2026-01-15 12:00:00",
        ),
        (
            "B",
            "churn",
            -4000 * k,
            0,
            "terminal_zero_state",
            "2026-02-15 12:00:00",
        ),
        (
            "B",
            "reactivation",
            4000 * k,
            4000 * k,
            "cycle_state",
            "2026-03-15 12:00:00",
        ),
        (
            "C",
            "new",
            9000 * k,
            9000 * k,
            "cycle_state",
            "2026-01-20 12:00:00",
        ),
        (
            "C",
            "contraction",
            -3000 * k,
            6000 * k,
            "cycle_state",
            "2026-02-20 12:00:00",
        ),
        (
            "C",
            "renewal_continuation",
            500 * k,
            6500 * k,
            "cycle_state",
            "2026-03-20 12:00:00",
        ),
    ];
    let values: Vec<String> = rows
        .iter()
        .map(|(c, reason, delta, after, state, ts)| {
            format!(
                "('demo', 'sub_DT7cFix{c}', 'cus_DT7cFix{c}', toDateTime('{ts}', 'UTC'), {delta}, '{reason}', '{state}', {after})"
            )
        })
        .collect();
    run(
        ch,
        &format!(
            "INSERT INTO `{db}`.subscription_mrr_events (source_id, subscription_id, customer_id, event_ts, mrr_delta, reason, state_kind, customer_mrr_after) VALUES {}",
            values.join(", ")
        ),
    )
    .await;
    run(
        ch,
        &format!(
            "INSERT INTO `{db}`.subscription_mrr (source_id, subscription_id, customer_id, status, currency, mrr) VALUES
             ('demo', 'sub_DT7cFixA', 'cus_DT7cFixA', 'active', 'usd', 0),
             ('demo', 'sub_DT7cFixB', 'cus_DT7cFixB', 'active', 'usd', {b}),
             ('demo', 'sub_DT7cFixC', 'cus_DT7cFixC', 'past_due', 'usd', {c})",
            b = 4000 * k,
            c = 6000 * k
        ),
    )
    .await;
    run(
        ch,
        &format!(
            "INSERT INTO `{db}`.customer_snapshot (source_id, customer_id, status, current_mrr, currency) VALUES
             ('demo', 'cus_DT7cFixA', 'churned', 0, 'usd'),
             ('demo', 'cus_DT7cFixB', 'active', {b}, 'usd'),
             ('demo', 'cus_DT7cFixC', 'active', {c}, 'usd')",
            b = 4000 * k,
            c = 6000 * k
        ),
    )
    .await;
    run(
        ch,
        &format!(
            "INSERT INTO `{db}`.stg_stripe__invoice_lines (source_id, invoice_id, line_id, subscription_id, price_id, line_type, line_recurring_interval, line_recurring_interval_count, currency, period_end) VALUES
             ('demo', 'in_DT7cFixA', 'il_A', 'sub_DT7cFixA', 'price_DT7cFixA', 'subscription', 'month', 1, 'usd', toDateTime('2026-02-10 12:00:00', 'UTC')),
             ('demo', 'in_DT7cFixB', 'il_B', 'sub_DT7cFixB', 'price_DT7cFixB', 'subscription', 'month', 3, 'usd', toDateTime('2026-03-15 12:00:00', 'UTC')),
             ('demo', 'in_DT7cFixC', 'il_C', 'sub_DT7cFixC', 'price_DT7cFixC', 'subscription', 'year', 1, 'usd', toDateTime('2026-02-20 12:00:00', 'UTC'))"
        ),
    )
    .await;
    run(
        ch,
        &format!(
            "INSERT INTO `{db}`.subscription_item_classified (source_id, item_id, subscription_id, price_id, product_name, unit_amount, quantity, recurring_interval) VALUES
             ('demo', 'si_A', 'sub_DT7cFixA', 'price_DT7cFixA', 'Team Seats', 1000, 5, 'month'),
             ('demo', 'si_B', 'sub_DT7cFixB', 'price_DT7cFixB', 'Business Seats', 1000, 4, 'month'),
             ('demo', 'si_C', 'sub_DT7cFixC', 'price_DT7cFixC', 'Enterprise', 1000, 9, 'year')"
        ),
    )
    .await;
}

/// Runs one statement against the marts; `ALTER` mutations finish before it returns.
pub async fn exec(ch: &ClickHouse, sql: &str) {
    run(ch, sql).await;
}

/// One fixture movement of customer `sub_DT7cFix<c>`, keyed by an invoice line.
pub struct Ev<'a> {
    pub c: &'a str,
    pub reason: &'a str,
    pub delta: i64,
    pub after: i64,
    pub state: &'a str,
    pub ts: &'a str,
    pub invoice: &'a str,
    pub line: &'a str,
}

/// Adds one movement to the build database.
pub async fn add_event(ch: &ClickHouse, db: &str, e: &Ev<'_>) {
    run(
        ch,
        &format!(
            "INSERT INTO `{db}`.subscription_mrr_events (source_id, subscription_id, customer_id, event_ts, mrr_delta, reason, state_kind, customer_mrr_after, invoice_id, line_id) VALUES
             ('demo', 'sub_DT7cFix{c}', 'cus_DT7cFix{c}', toDateTime('{ts}', 'UTC'), {delta}, '{reason}', '{state}', {after}, '{invoice}', '{line}')",
            c = e.c, ts = e.ts, delta = e.delta, reason = e.reason, state = e.state, after = e.after, invoice = e.invoice, line = e.line
        ),
    )
    .await;
}

/// Adds a customer with one subscription and a snapshot (for customers beyond the fixture's three).
pub async fn add_customer(ch: &ClickHouse, db: &str, c: &str, mrr: i64) {
    run(
        ch,
        &format!(
            "INSERT INTO `{db}`.subscription_mrr (source_id, subscription_id, customer_id, status, currency, mrr) VALUES
             ('demo', 'sub_DT7cFix{c}', 'cus_DT7cFix{c}', 'active', 'usd', {mrr})"
        ),
    )
    .await;
    run(
        ch,
        &format!(
            "INSERT INTO `{db}`.customer_snapshot (source_id, customer_id, status, current_mrr, currency) VALUES
             ('demo', 'cus_DT7cFix{c}', 'active', {mrr}, 'usd')"
        ),
    )
    .await;
}

/// Maps the three fixture customers to accounts and companies and reloads the dictionary.
pub async fn link(c: &Ch, a_account: &str) {
    let ch = &c.handle;
    let dict = c.dbs.get("revenue_dict").unwrap();
    run(
        ch,
        &format!(
            "INSERT INTO {dict}.customer_links (source_id, stripe_customer_id, account_ref, company_id, company_key, version) VALUES
             ('demo', 'cus_DT7cFixA', '{a_account}', '{COMPANY_A}', 'C-1', toUInt64(toUnixTimestamp64Milli(now64(3)))),
             ('demo', 'cus_DT7cFixB', 'quince:ws_b', '', '', 1),
             ('demo', 'cus_DT7cFixC', 'quince:ws_c', '{COMPANY_C}', 'C-3', 1)"
        ),
    )
    .await;
    run(
        ch,
        &format!("SYSTEM RELOAD DICTIONARY {dict}.customer_links_dict"),
    )
    .await;
}

/// Drops every build database of this test's prefix.
pub async fn drop_all(ch: &Ch) {
    let names = ch
        .strings(&format!(
            "SELECT name FROM system.databases WHERE match(name, '^{}_b[0-9]+$')",
            stem(ch)
        ))
        .await;
    for name in names {
        run(&ch.handle, &format!("DROP DATABASE IF EXISTS `{name}`")).await;
    }
}
