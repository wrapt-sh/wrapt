//! Fixture `revenue_api` tables shaped as ADR-0075 section 4 (plan DT4 D20), in the test's own
//! prefixed database: the facts and the per-account summary Revenue publishes as views. Fictional
//! data only.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use crate::fixture::Env;

/// One row of `account_revenue_facts`.
#[derive(Debug, Clone)]
pub struct Fact {
    pub account_ref: String,
    /// Unix milliseconds (the column has second precision).
    pub ts: i64,
    pub kind: &'static str,
    pub delta: i64,
    pub after: i64,
    pub interval: &'static str,
    pub plan: &'static str,
    pub inferred: bool,
}

/// One row of `account_revenue_summary`.
#[derive(Debug, Clone)]
pub struct Summary {
    pub account_ref: String,
    pub first_paid_at: i64,
    pub initial_mrr: i64,
    pub interval: &'static str,
}

pub fn fact(account_ref: &str, ts: i64, kind: &'static str, delta: i64, after: i64) -> Fact {
    Fact {
        account_ref: account_ref.to_owned(),
        ts,
        kind,
        delta,
        after,
        interval: "month",
        plan: "pro",
        inferred: false,
    }
}

pub fn summary(account_ref: &str, first_paid_at: i64, initial_mrr: i64) -> Summary {
    Summary {
        account_ref: account_ref.to_owned(),
        first_paid_at,
        initial_mrr,
        interval: "month",
    }
}

impl Env {
    /// Creates the `revenue_api` database with the two tables and fills them.
    pub async fn load_revenue(&self, facts: &[Fact], summaries: &[Summary]) {
        let r = self.revenue_api();
        self.handle
            .execute(&format!("CREATE DATABASE IF NOT EXISTS {r}"))
            .await
            .unwrap();
        self.handle
            .execute(&format!(
                "CREATE TABLE IF NOT EXISTS {r}.account_revenue_facts (source_id String, \
                 stripe_customer_id String, account_ref String, company_ref String, \
                 event_ts DateTime('UTC'), \
                 kind Enum8('new' = 1, 'expansion' = 2, 'contraction' = 3, 'churn' = 4, 'reactivation' = 5), \
                 mrr_delta_cents Int64, mrr_after_cents Int64, billing_interval LowCardinality(String), \
                 plan_key LowCardinality(String), currency LowCardinality(String), inferred UInt8) \
                 ENGINE = MergeTree ORDER BY (account_ref, event_ts)"
            ))
            .await
            .unwrap();
        self.handle
            .execute(&format!(
                "CREATE TABLE IF NOT EXISTS {r}.account_revenue_summary (account_ref String, \
                 company_ref String, source_id String, first_paid_at DateTime('UTC'), \
                 initial_mrr_cents Int64, initial_interval LowCardinality(String), \
                 current_mrr_cents Int64, status Enum8('paying' = 1, 'past_due' = 2, 'churned' = 3), \
                 last_movement_at DateTime('UTC')) ENGINE = MergeTree ORDER BY account_ref"
            ))
            .await
            .unwrap();
        for f in facts {
            self.handle
                .execute(&format!(
                    "INSERT INTO {r}.account_revenue_facts VALUES ('src', 'cus_example', '{}', '', \
                     toDateTime({}, 'UTC'), '{}', {}, {}, '{}', '{}', 'usd', {})",
                    f.account_ref,
                    f.ts / 1000,
                    f.kind,
                    f.delta,
                    f.after,
                    f.interval,
                    f.plan,
                    u8::from(f.inferred)
                ))
                .await
                .unwrap();
        }
        for s in summaries {
            self.handle
                .execute(&format!(
                    "INSERT INTO {r}.account_revenue_summary VALUES ('{}', '', 'src', \
                     toDateTime({}, 'UTC'), {}, '{}', {}, 'paying', toDateTime({}, 'UTC'))",
                    s.account_ref,
                    s.first_paid_at / 1000,
                    s.initial_mrr,
                    s.interval,
                    s.initial_mrr,
                    s.first_paid_at / 1000
                ))
                .await
                .unwrap();
        }
    }
}
