//! The nightly restatement, the 90-day back-fill and the retention purge (CC5 E3, D12, D13), with
//! a fake provider registered as a `SignalSource`.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_crm_api::{
    AccountRange, CompanyFact, CompanyKey, CompanyRange, CrmError, SignalSource, SignalSources,
};

use crate::signals_rules::{account, apply, at, buying, customer, id, movement, usage, world};
use crate::support::{Fx, cmd, member};

/// A provider that answers with what the test scripted and records what it was asked.
#[derive(Default)]
struct Fake {
    web: Mutex<Vec<CompanyFact>>,
    product: Mutex<Vec<CompanyFact>>,
    asked_web: Mutex<Vec<Vec<CompanyRange>>>,
    asked_product: Mutex<Vec<Vec<AccountRange>>>,
}

#[async_trait]
impl SignalSource for Fake {
    fn name(&self) -> &'static str {
        "fake"
    }
    async fn web_days(
        &self,
        _: &Ctx,
        companies: &[CompanyRange],
    ) -> Result<Vec<CompanyFact>, CrmError> {
        self.asked_web.lock().unwrap().push(companies.to_vec());
        Ok(self.web.lock().unwrap().clone())
    }
    async fn product_usage(
        &self,
        _: &Ctx,
        accounts: &[AccountRange],
    ) -> Result<Vec<CompanyFact>, CrmError> {
        self.asked_product.lock().unwrap().push(accounts.to_vec());
        Ok(self.product.lock().unwrap().clone())
    }
}

fn day(date: &str, pageviews: u32, as_of: &str) -> CompanyFact {
    cmd(json!({
        "kind": "web_day", "fact_id": id(), "company": {"domain": "kestrel-robotics.example"},
        "date": date, "people": 2, "pageviews": pageviews, "key_pages": ["/pricing"],
        "sources": ["identified"], "as_of": as_of,
    }))
}

async fn with_source(fake: &Arc<Fake>) -> (Fx, Uuid) {
    let fx = Fx::with_sources(SignalSources::new().with(fake.clone())).await;
    let company = fx
        .service
        .create_company(
            &fx.cx(member(1)),
            cmd(json!({"name": "Kestrel Robotics", "website": "kestrel-robotics.example", "deal": {"stage": "pilot"}})),
        )
        .await
        .unwrap();
    at(&fx, "2026-10-28T02:30:00Z");
    (fx, company.id.as_uuid())
}

async fn pageviews(fx: &Fx, date: &str) -> Option<i64> {
    sqlx::query_scalar(
        "SELECT (payload->>'pageviews')::bigint FROM crm.timeline_item WHERE dedupe_key LIKE $1",
    )
    .bind(format!("web.day:%:{date}"))
    .fetch_optional(fx.test.admin())
    .await
    .unwrap()
}

async fn backfills(fx: &Fx) -> i64 {
    fx.scalar("SELECT count(*) FROM jobs.job WHERE kind = 'crm.backfill_company'")
        .await
}

#[tokio::test]
async fn the_nightly_job_re_applies_three_days_from_every_source_and_fires_nothing() {
    let fake = Arc::new(Fake::default());
    let (fx, company) = with_source(&fake).await;
    apply(&fx, day("2026-10-27", 10, "2026-10-27T23:00:00Z")).await;
    let linked = crate::signals_rules::linked_account(&fx, company, 1).await;
    apply(&fx, usage(&linked, "2026-10-27", 6, "2026-10-27T23:00:00Z")).await;
    // The provider restates yesterday and sends things a re-read must never act on.
    *fake.web.lock().unwrap() = vec![
        day("2026-10-27", 14, "2026-10-28T02:00:00Z"),
        buying(&["/pricing"], 3),
        movement("mv-1", "churn", -45000, false, false),
    ];
    *fake.product.lock().unwrap() = vec![usage(&linked, "2026-10-27", 9, "2026-10-28T02:00:00Z")];
    let signals_before: i64 = fx
        .scalar("SELECT count(*) FROM crm.timeline_item WHERE signal_rule_key IS NOT NULL")
        .await;
    let report = fx.run_job("crm.signals_reconcile").await;
    assert_eq!(
        report.by_kind.get("crm.signals_reconcile"),
        Some(&1),
        "{report:?}"
    );
    // The restated day replaced the item; the usage replaced the day's value.
    assert_eq!(pageviews(&fx, "2026-10-27").await, Some(14));
    let users: i64 = fx
        .scalar("SELECT active_users_7d FROM crm.account_usage WHERE date = '2026-10-27'")
        .await;
    assert_eq!(users, 9);
    let week: i32 = fx.scalar("SELECT (payload->>'active_users_7d')::int FROM crm.timeline_item WHERE kind = 'product.week'").await;
    assert_eq!(week, 9);
    // Nothing fired, and the buying signal and the movement were not even written.
    let signals_after: i64 = fx
        .scalar("SELECT count(*) FROM crm.timeline_item WHERE signal_rule_key IS NOT NULL")
        .await;
    assert_eq!(signals_after, signals_before);
    assert_eq!(fx.count("signal_fire").await, 0);
    let kinds: i64 = fx
        .scalar(
            "SELECT count(*) FROM crm.timeline_item WHERE kind IN ('signal', 'revenue.movement')",
        )
        .await;
    assert_eq!(kinds, 0);
    // It asked for the last three days (today and the two before) of the company and the account.
    let asked = fake.asked_web.lock().unwrap().clone();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].len(), 1);
    assert_eq!(asked[0][0].company, CompanyKey::Company(company));
    assert_eq!(
        (asked[0][0].from.to_string(), asked[0][0].to.to_string()),
        ("2026-10-26".to_owned(), "2026-10-28".to_owned())
    );
    let asked = fake.asked_product.lock().unwrap().clone();
    assert_eq!(asked[0][0].account.to_string(), "quince:ws-1");
    assert_eq!(asked[0][0].from.to_string(), "2026-10-26");
}

#[tokio::test]
async fn the_nightly_job_without_sources_does_nothing_and_succeeds() {
    let (fx, _) = world("pilot", None).await;
    let report = fx.run_job("crm.signals_reconcile").await;
    assert_eq!(
        report.by_kind.get("crm.signals_reconcile"),
        Some(&1),
        "{report:?}"
    );
}

#[tokio::test]
async fn a_new_domain_enqueues_one_ninety_day_back_fill_only_when_a_source_exists() {
    // No source: nothing is queued.
    let (fx, _) = world("pilot", None).await;
    fx.service
        .add_domain(
            &fx.cx(member(1)),
            "C-1",
            cmd(json!({"domain": "kestrel.example", "primary": false})),
            None,
        )
        .await
        .unwrap();
    fx.drain().await;
    assert_eq!(backfills(&fx).await, 0);

    let fake = Arc::new(Fake::default());
    let (fx, company) = with_source(&fake).await;
    fx.service
        .add_domain(
            &fx.cx(member(1)),
            "C-1",
            cmd(json!({"domain": "kestrel.example", "primary": false})),
            None,
        )
        .await
        .unwrap();
    fx.drain().await;
    assert_eq!(backfills(&fx).await, 1);
    // Reading the feed twice enqueues once (unique per event).
    fx.drain().await;
    assert_eq!(backfills(&fx).await, 1);
    // The job re-applies 90 days for that company, firing nothing.
    *fake.web.lock().unwrap() = vec![day("2026-08-01", 5, "2026-10-28T02:00:00Z")];
    let report = fx.run_jobs(true).await;
    assert_eq!(
        report.by_kind.get("crm.backfill_company"),
        Some(&1),
        "{report:?}"
    );
    assert_eq!(pageviews(&fx, "2026-08-01").await, Some(5));
    let asked = fake.asked_web.lock().unwrap().clone();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0][0].company, CompanyKey::Company(company));
    assert_eq!(
        (asked[0][0].from.to_string(), asked[0][0].to.to_string()),
        ("2026-07-31".to_owned(), "2026-10-28".to_owned())
    );
}

#[tokio::test]
async fn linking_an_account_enqueues_a_back_fill_that_reads_the_accounts_usage() {
    let fake = Arc::new(Fake::default());
    let (fx, company) = with_source(&fake).await;
    apply(
        &fx,
        cmd(json!({
            "kind": "product_account", "fact_id": id(), "account": account(1), "name": "Kestrel QA",
            "created": false, "admin_domains": [], "members": 3, "occurred_at": "2026-10-20T00:00:00Z",
        })),
    )
    .await;
    fx.service
        .link_account(
            &fx.cx(member(1)),
            "C-1",
            cmd(json!({"account_ref": "quince:ws-1"})),
        )
        .await
        .unwrap();
    fx.drain().await;
    assert_eq!(backfills(&fx).await, 1);
    *fake.product.lock().unwrap() =
        vec![usage(&account(1), "2026-10-20", 7, "2026-10-28T02:00:00Z")];
    fx.run_jobs(true).await;
    let users: i64 = fx
        .scalar("SELECT active_users_7d FROM crm.account_usage WHERE date = '2026-10-20'")
        .await;
    assert_eq!(users, 7);
    let asked = fake.asked_product.lock().unwrap().clone();
    assert_eq!(asked[0][0].account.to_string(), "quince:ws-1");
    assert_eq!(asked[0][0].from.to_string(), "2026-07-31");
    let _ = company;
}

// ---------------------------------------------------------------------------------- retention

async fn item(fx: &Fx, company: Uuid, kind: &str, key: &str, occurred: &str, signal: bool) {
    sqlx::query(
        "INSERT INTO crm.timeline_item (id, company_id, occurred_at, kind, source_module, visibility_ref, \
         visibility_entity_id, dedupe_key, payload, signal_rule_key, severity, updated_at) \
         VALUES ($1, $2, $3::timestamptz, $4, 'web', 'C-1', $2, $5, '{\"v\":1}', $6, $7, now())",
    )
    .bind(Uuid::now_v7())
    .bind(company)
    .bind(occurred)
    .bind(kind)
    .bind(key)
    .bind(signal.then_some("web_buying_signal"))
    .bind(signal.then_some("notify"))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn has(fx: &Fx, key: &str) -> bool {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM crm.timeline_item WHERE dedupe_key = $1)")
        .bind(key)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn housekeeping_purges_rollups_and_signals_after_twenty_five_months() {
    let (fx, company) = world("pilot", None).await;
    at(&fx, "2026-10-28T03:30:00Z");
    // 25 months before 2026-10-28 is 2024-09-28.
    item(
        &fx,
        company,
        "web.day",
        "old-web",
        "2024-08-01T00:00:00Z",
        false,
    )
    .await; // 26 months
    item(
        &fx,
        company,
        "web.day",
        "new-web",
        "2024-10-28T00:00:00Z",
        false,
    )
    .await; // 24 months
    item(
        &fx,
        company,
        "product.week",
        "old-week",
        "2024-08-01T00:00:00Z",
        false,
    )
    .await;
    item(
        &fx,
        company,
        "signal",
        "old-signal",
        "2024-08-01T00:00:00Z",
        true,
    )
    .await;
    item(
        &fx,
        company,
        "signal",
        "new-signal",
        "2024-10-28T00:00:00Z",
        true,
    )
    .await;
    // Revenue movements and meetings are history, not rollups: they stay.
    item(
        &fx,
        company,
        "revenue.movement",
        "old-move",
        "2024-08-01T00:00:00Z",
        false,
    )
    .await;
    item(
        &fx,
        company,
        "meeting.held",
        "old-meeting",
        "2024-08-01T00:00:00Z",
        false,
    )
    .await;
    // Usage older than fifteen days goes.
    for (date, n) in [("2026-10-10", 1), ("2026-10-20", 2)] {
        sqlx::query("INSERT INTO crm.account_usage (namespace, account_id, date, active_users_7d, as_of) VALUES ('quince', 'ws-1', $1::date, $2, now())")
            .bind(date).bind(n).execute(fx.test.admin()).await.unwrap();
    }
    fx.run_job("crm.housekeeping").await;
    for (key, kept) in [
        ("old-web", false),
        ("new-web", true),
        ("old-week", false),
        ("old-signal", false),
        ("new-signal", true),
        ("old-move", true),
        ("old-meeting", true),
    ] {
        assert_eq!(has(&fx, key).await, kept, "{key}");
    }
    let dates: Vec<String> =
        sqlx::query_scalar("SELECT date::text FROM crm.account_usage ORDER BY date")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(dates, ["2026-10-20"]);
}

#[tokio::test]
async fn housekeeping_resolves_the_folded_items_of_past_days_only() {
    let (fx, _) = world("pilot", Some(2)).await;
    at(&fx, "2026-10-28T03:30:00Z");
    for (day, folded) in [("2026-10-26", 4), ("2026-10-27", 2), ("2026-10-28", 3)] {
        sqlx::query("INSERT INTO crm.signal_delivery (recipient, day, delivered, folded) VALUES ($1, $2::date, 10, $3)")
            .bind(crate::support::user(2).as_uuid()).bind(day).bind(folded)
            .execute(fx.test.admin()).await.unwrap();
    }
    sqlx::query("INSERT INTO crm.signal_delivery (recipient, day, delivered, folded) VALUES ($1, '2026-10-25'::date, 3, 0)")
        .bind(crate::support::user(2).as_uuid()).execute(fx.test.admin()).await.unwrap();
    fx.run_job("crm.housekeeping").await;
    let mut resolved = fx.inbox.resolved.lock().unwrap().clone();
    resolved.sort();
    assert_eq!(
        resolved,
        [
            (
                "crm.signal_folded".to_owned(),
                "folded:2026-10-26".to_owned()
            ),
            (
                "crm.signal_folded".to_owned(),
                "folded:2026-10-27".to_owned()
            ),
        ]
    );
    // Today's row stays for the cap; resolved days are not resolved again tomorrow.
    let days: Vec<String> =
        sqlx::query_scalar("SELECT day::text FROM crm.signal_delivery ORDER BY day")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(days, ["2026-10-28"]);
    fx.inbox.resolved.lock().unwrap().clear();
    fx.run_job("crm.housekeeping").await;
    assert!(fx.inbox.resolved.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_nightly_summary_repair_also_restores_the_signal_columns() {
    let (fx, company) = world("pilot", None).await;
    apply(
        &fx,
        customer("cus_1", 45000, "paying", "2026-10-28T10:00:00Z"),
    )
    .await;
    apply(&fx, day("2026-10-27", 10, "2026-10-27T23:00:00Z")).await;
    sqlx::query("UPDATE crm.company_summary SET mrr_cents = NULL, customer_of = '[]', web_views_7d = NULL WHERE company_id = $1")
        .bind(company).execute(fx.test.admin()).await.unwrap();
    fx.run_job("crm.reconcile").await;
    let row = sqlx::query("SELECT mrr_cents, customer_of, web_views_7d FROM crm.company_summary WHERE company_id = $1")
        .bind(company).fetch_one(fx.test.admin()).await.unwrap();
    assert_eq!(row.get::<Option<i64>, _>("mrr_cents"), Some(45000));
    assert_eq!(row.get::<Value, _>("customer_of"), json!(["Quince"]));
    assert_eq!(row.get::<Option<i64>, _>("web_views_7d"), Some(10));
}
