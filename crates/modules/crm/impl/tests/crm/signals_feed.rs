//! The signals feed (CC5 B1, B2): typed company facts from Web, Product, Revenue and A/B resolve to
//! a company, are applied once, and become timeline items and the company summary. The experiments
//! are stand-in graph entities of a test-only module.

use std::sync::Arc;

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_crm_api::{CompanyFact, CrmError, FeedOutcome, SignalFeed};

use crate::support::{Fx, cmd, member};

fn feed(fx: &Fx) -> Arc<dyn SignalFeed> {
    wrapt_crm::signal_feed(fx.deps.clone())
}

fn at(fx: &Fx, when: &str) {
    fx.clock.set(when.parse().unwrap());
}

fn id() -> Value {
    json!({"event_id": Uuid::now_v7()})
}

const DOMAIN: &str = "kestrel-robotics.example";
const ACCOUNT: &str = r#"{"namespace": "quince", "account_id": "ws-1"}"#;

fn account() -> Value {
    serde_json::from_str(ACCOUNT).unwrap()
}

fn web_day(company: &Value, date: &str, views: u32, people: u32, as_of: &str) -> CompanyFact {
    cmd(json!({
        "kind": "web_day", "fact_id": id(), "company": company, "date": date, "people": people,
        "pageviews": views, "key_pages": ["/pricing"], "sources": ["identified"], "as_of": as_of,
    }))
}

fn usage(account: &Value, date: &str, users: u32, as_of: &str) -> CompanyFact {
    cmd(json!({
        "kind": "product_usage", "fact_id": id(), "account": account, "date": date,
        "active_users_7d": users, "as_of": as_of,
    }))
}

fn product_account(account: &Value, name: &str, at: &str) -> CompanyFact {
    cmd(json!({
        "kind": "product_account", "fact_id": id(), "account": account, "name": name,
        "created": true, "admin_domains": [], "members": 3, "occurred_at": at,
    }))
}

fn health(account: &Value, to: &str, as_of: &str) -> CompanyFact {
    cmd(json!({
        "kind": "product_health", "fact_id": id(), "account": account, "to": to,
        "occurred_at": as_of, "as_of": as_of,
    }))
}

fn customer(
    company: Option<&Value>,
    ref_: &str,
    mrr: i64,
    status: &str,
    as_of: &str,
) -> CompanyFact {
    cmd(json!({
        "kind": "revenue_customer", "fact_id": id(), "source": {"id": "quince", "label": "Quince"},
        "customer_ref": ref_, "company": company, "currency": "USD", "mrr_cents": mrr,
        "plan": "Business", "billing_interval": "month", "seats": 150, "status": status,
        "paying_since": "2025-03-01", "as_of": as_of,
    }))
}

fn movement(
    company: &Value,
    movement_id: &str,
    delta: i64,
    as_of: &str,
    restated: bool,
) -> CompanyFact {
    cmd(json!({
        "kind": "revenue_movement", "fact_id": id(), "movement_id": movement_id,
        "source": {"id": "quince", "label": "Quince"}, "customer_ref": "cus_1", "company": company,
        "movement_type": "contraction", "mrr_delta_cents": delta, "mrr_before_cents": 45000,
        "mrr_after_cents": 45000 + delta, "currency": "USD", "effective_at": "2026-10-27T00:00:00Z",
        "restated": restated, "detail": "130 \u{2192} 150 seats", "as_of": as_of,
        "evidence": {"module": "revenue", "target": "/revenue/customers/cus_1", "label": "Revenue"},
    }))
}

fn experiment(n: i64, ab: Uuid) -> Value {
    json!({"ref": format!("AB-{n}"), "id": ab, "title": "Pricing page"})
}

async fn world() -> (Fx, Uuid) {
    let fx = Fx::new().await;
    let company = fx
        .service
        .create_company(
            &fx.cx(member(1)),
            cmd(json!({"name": "Kestrel Robotics", "website": DOMAIN, "deal": {}})),
        )
        .await
        .unwrap();
    at(&fx, "2026-10-28T12:00:00Z");
    (fx, company.id.as_uuid())
}

fn by_domain() -> Value {
    json!({"domain": DOMAIN})
}

async fn link(fx: &Fx, company: Uuid, account: &Value) {
    sqlx::query("INSERT INTO crm.company_account (namespace, account_id, company_id, link_source, status, linked_at, updated_at) VALUES ($1, $2, $3, 'manual', 'linked', now(), now())")
        .bind(account["namespace"].as_str())
        .bind(account["account_id"].as_str())
        .bind(company)
        .execute(fx.test.admin())
        .await
        .unwrap();
}

async fn items(fx: &Fx, like: &str) -> Vec<(String, Value, Option<String>)> {
    sqlx::query("SELECT kind, payload, data_class FROM crm.timeline_item WHERE kind LIKE $1 ORDER BY occurred_at, id")
        .bind(like)
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect()
}

async fn count(fx: &Fx, table: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM crm.{table}"
    )))
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

async fn summary(fx: &Fx) -> sqlx::postgres::PgRow {
    sqlx::query("SELECT *, paying_since::text AS paying_since_text FROM crm.company_summary")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

// ---------------------------------------------------------------------------- B1 resolution

#[tokio::test]
async fn a_fact_resolves_by_company_id_by_domain_and_by_linked_account() {
    let (fx, company) = world().await;
    let feed = feed(&fx);
    let cx = fx.system_cx();
    link(&fx, company, &account()).await;
    for (key, date) in [
        (json!({"company": company}), "2026-10-26"),
        (
            json!({"domain": "WWW.Kestrel-Robotics.example"}),
            "2026-10-27",
        ),
        (json!({"account": account()}), "2026-10-28"),
    ] {
        let outcome = feed
            .apply(&cx, web_day(&key, date, 4, 2, "2026-10-28T02:00:00Z"))
            .await
            .unwrap();
        assert_eq!(outcome, FeedOutcome::Applied, "{key}");
    }
    assert_eq!(items(&fx, "web.day").await.len(), 3);
}

#[tokio::test]
async fn an_unknown_domain_an_unlinked_account_or_a_deleted_company_is_unmatched_and_writes_nothing()
 {
    let (fx, company) = world().await;
    let feed = feed(&fx);
    let cx = fx.system_cx();
    let deleted = Uuid::now_v7();
    sqlx::query("INSERT INTO crm.company (id, number, name, origin, created_by, updated_by, created_via, updated_via, deleted_at, project_id) VALUES ($1, 99, 'Gone', 'manual', $2::uuid, $2::uuid, '{}', '{}', now(), '01930000-0000-7000-8000-00000000de01')")
        .bind(deleted)
        .bind(crate::support::SYSTEM)
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query("INSERT INTO crm.company_domain (domain, company_id, is_primary, source, project_id) VALUES ('gone.example', $1, true, 'manual', '01930000-0000-7000-8000-00000000de01')")
        .bind(deleted)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let keys = [
        json!({"domain": "nobody.example"}),
        json!({"domain": "gone.example"}),
        json!({"company": deleted}),
        json!({"company": Uuid::now_v7()}),
        json!({"account": {"namespace": "quince", "account_id": "never-linked"}}),
        json!({"domain": "not a domain"}),
    ];
    for key in keys {
        let outcome = feed
            .apply(
                &cx,
                web_day(&key, "2026-10-27", 4, 2, "2026-10-28T02:00:00Z"),
            )
            .await
            .unwrap();
        assert_eq!(outcome, FeedOutcome::Unmatched, "{key}");
    }
    // An account whose link was removed does not resolve either.
    link(&fx, company, &account()).await;
    sqlx::query("UPDATE crm.company_account SET status = 'unlinked'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let outcome = feed
        .apply(
            &cx,
            web_day(
                &json!({"account": account()}),
                "2026-10-27",
                4,
                2,
                "2026-10-28T02:00:00Z",
            ),
        )
        .await
        .unwrap();
    assert_eq!(outcome, FeedOutcome::Unmatched);
    assert_eq!(count(&fx, "timeline_item WHERE kind = 'web.day'").await, 0);
    assert_eq!(count(&fx, "feed_event").await, 0, "nothing was written");
    // A product fact for an account the CRM never heard of is dropped too.
    let outcome = feed
        .apply(
            &cx,
            usage(&account(), "2026-10-27", 3, "2026-10-28T02:00:00Z"),
        )
        .await
        .unwrap();
    assert_eq!(outcome, FeedOutcome::Unmatched);
    assert_eq!(count(&fx, "account_usage").await, 0);
}

#[tokio::test]
async fn the_same_fact_id_twice_is_a_duplicate() {
    let (fx, _) = world().await;
    let feed = feed(&fx);
    let cx = fx.system_cx();
    let fact = web_day(&by_domain(), "2026-10-27", 4, 2, "2026-10-28T02:00:00Z");
    assert_eq!(
        feed.apply(&cx, fact.clone()).await.unwrap(),
        FeedOutcome::Applied
    );
    assert_eq!(feed.apply(&cx, fact).await.unwrap(), FeedOutcome::Duplicate);
    assert_eq!(items(&fx, "web.day").await.len(), 1);
}

#[tokio::test]
async fn one_decision_for_two_companies_applies_both_and_replays_as_duplicates() {
    let (fx, first) = world().await;
    fx.service
        .create_company(
            &fx.cx(member(1)),
            cmd(json!({"name": "Heron Labs", "website": "heron-labs.example"})),
        )
        .await
        .unwrap();
    let ab = fx.entity("AB", 14, "Pricing page", "org", &[]).await;
    let feed = feed(&fx);
    let cx = fx.system_cx();
    let event = Uuid::now_v7();
    let decision = |company: Value, part: &str| -> CompanyFact {
        cmd(json!({
            "kind": "ab_decision", "fact_id": {"event_id": event, "part": part}, "company": company,
            "experiment": experiment(14, ab), "decision": "ship", "variant": "B",
            "occurred_at": "2026-10-27T10:00:00Z",
        }))
    };
    let a = decision(json!({"company": first}), "C-1");
    let b = decision(json!({"domain": "heron-labs.example"}), "C-2");
    assert_eq!(
        feed.apply(&cx, a.clone()).await.unwrap(),
        FeedOutcome::Applied
    );
    assert_eq!(
        feed.apply(&cx, b.clone()).await.unwrap(),
        FeedOutcome::Applied
    );
    assert_eq!(feed.apply(&cx, a).await.unwrap(), FeedOutcome::Duplicate);
    assert_eq!(feed.apply(&cx, b).await.unwrap(), FeedOutcome::Duplicate);
    assert_eq!(items(&fx, "ab.decision").await.len(), 2);
}

#[tokio::test]
async fn an_evidence_target_must_be_a_path_or_an_entity_reference() {
    let (fx, _) = world().await;
    let feed = feed(&fx);
    let cx = fx.system_cx();
    let with = |target: &str, date: &str| -> CompanyFact {
        cmd(json!({
            "kind": "web_day", "fact_id": id(), "company": by_domain(), "date": date,
            "people": 1, "pageviews": 1, "as_of": "2026-10-28T02:00:00Z",
            "evidence": {"module": "web", "target": target, "label": "Web"},
        }))
    };
    for bad in [
        "https://evil.example/x",
        "//evil.example/x",
        "javascript:alert(1)",
        "evil.example",
    ] {
        let error = feed.apply(&cx, with(bad, "2026-10-27")).await.unwrap_err();
        assert!(matches!(error, CrmError::Invalid(_)), "{bad}");
    }
    assert_eq!(count(&fx, "feed_event").await, 0);
    for (good, date) in [
        ("/web/companies/C-1?date=2026-10-27", "2026-10-26"),
        ("AB-14", "2026-10-27"),
    ] {
        assert_eq!(
            feed.apply(&cx, with(good, date)).await.unwrap(),
            FeedOutcome::Applied
        );
    }
    let kept = items(&fx, "web.day").await;
    assert_eq!(kept.len(), 2);
    assert_eq!(kept[1].1["evidence"]["target"], "AB-14");
}

#[tokio::test]
async fn the_feed_records_items_while_the_module_is_off() {
    let (fx, _) = world().await;
    fx.gate(false).await;
    let outcome = feed(&fx)
        .apply(
            &fx.system_cx(),
            web_day(&by_domain(), "2026-10-27", 4, 2, "2026-10-28T02:00:00Z"),
        )
        .await
        .unwrap();
    assert_eq!(outcome, FeedOutcome::Applied);
    assert_eq!(items(&fx, "web.day").await.len(), 1);
}

// ------------------------------------------------------------------------- B2 items, summary

#[tokio::test]
async fn two_web_day_facts_for_one_day_keep_the_later_as_of_in_either_order() {
    for order in [[0, 1], [1, 0]] {
        let (fx, _) = world().await;
        let feed = feed(&fx);
        let cx = fx.system_cx();
        let facts = [
            web_day(&by_domain(), "2026-10-27", 4, 2, "2026-10-28T02:00:00Z"),
            web_day(&by_domain(), "2026-10-27", 9, 3, "2026-10-28T09:00:00Z"),
        ];
        let outcomes: Vec<_> = {
            let mut out = Vec::new();
            for i in order {
                out.push(feed.apply(&cx, facts[i].clone()).await.unwrap());
            }
            out
        };
        let all = items(&fx, "web.day").await;
        assert_eq!(all.len(), 1, "{order:?}");
        assert_eq!(all[0].1["pageviews"], 9, "{order:?}");
        assert_eq!(all[0].1["people"], 3, "{order:?}");
        let last = if order == [0, 1] {
            FeedOutcome::Applied
        } else {
            FeedOutcome::Stale
        };
        assert_eq!(outcomes[1], last, "{order:?}");
    }
}

#[tokio::test]
async fn an_older_nonzero_web_day_cannot_restore_a_day_a_newer_zero_retracted() {
    // Present first, then retracted: and an initially absent day.
    for seeded in [true, false] {
        let (fx, _) = world().await;
        let feed = feed(&fx);
        let cx = fx.system_cx();
        if seeded {
            feed.apply(
                &cx,
                web_day(&by_domain(), "2026-10-27", 4, 2, "2026-10-28T02:00:00Z"),
            )
            .await
            .unwrap();
        }
        let zero = web_day(&by_domain(), "2026-10-27", 0, 0, "2026-10-28T09:00:00Z");
        feed.apply(&cx, zero).await.unwrap();
        assert_eq!(items(&fx, "web.day").await.len(), 0, "{seeded}");
        let late = web_day(&by_domain(), "2026-10-27", 6, 3, "2026-10-28T05:00:00Z");
        let outcome = feed.apply(&cx, late).await.unwrap();
        assert_eq!(outcome, FeedOutcome::Stale, "{seeded}");
        assert_eq!(items(&fx, "web.day").await.len(), 0, "{seeded}");
        // A fact newer than the retraction is accepted again.
        let newer = web_day(&by_domain(), "2026-10-27", 2, 1, "2026-10-28T12:00:00Z");
        assert_eq!(feed.apply(&cx, newer).await.unwrap(), FeedOutcome::Applied);
        assert_eq!(items(&fx, "web.day").await.len(), 1, "{seeded}");
    }
}

#[tokio::test]
async fn key_pages_lose_query_strings_and_fragments() {
    let (fx, _) = world().await;
    let fact: CompanyFact = cmd(json!({
        "kind": "web_day", "fact_id": id(), "company": by_domain(), "date": "2026-10-27",
        "people": 1, "pageviews": 3,
        "key_pages": ["/pricing?token=secret#plans", "https://kestrel-robotics.example/docs?x=1", "/pricing"],
        "as_of": "2026-10-28T02:00:00Z",
    }));
    feed(&fx).apply(&fx.system_cx(), fact).await.unwrap();
    let all = items(&fx, "web.day").await;
    assert_eq!(all[0].1["key_pages"], json!(["/pricing", "/docs"]));
    assert!(!all[0].1.to_string().contains("secret"));
}

#[tokio::test]
async fn usage_of_two_accounts_sums_into_one_week_item_and_an_older_day_does_not_overwrite() {
    let (fx, company) = world().await;
    let feed = feed(&fx);
    let cx = fx.system_cx();
    let a = account();
    let b = json!({"namespace": "quince", "account_id": "ws-2"});
    for acc in [&a, &b] {
        feed.apply(
            &cx,
            product_account(acc, "Kestrel QA", "2026-10-01T00:00:00Z"),
        )
        .await
        .unwrap();
        link(&fx, company, acc).await;
    }
    // 2026-10-26 is a Monday; the week runs to 2026-11-01.
    for fact in [
        usage(&a, "2026-10-28", 8, "2026-10-29T02:00:00Z"),
        usage(&b, "2026-10-28", 5, "2026-10-29T02:00:00Z"),
        // An older day arriving later must not replace the newest day's total.
        usage(&a, "2026-10-27", 2, "2026-10-30T02:00:00Z"),
    ] {
        assert_eq!(feed.apply(&cx, fact).await.unwrap(), FeedOutcome::Applied);
    }
    let weeks = items(&fx, "product.week").await;
    assert_eq!(weeks.len(), 1);
    assert_eq!(weeks[0].1["active_users_7d"], 13);
    assert_eq!(weeks[0].1["date"], "2026-10-28");
    assert_eq!(
        weeks[0].1["accounts"],
        json!({"quince:ws-1": 8, "quince:ws-2": 5})
    );
    // A stale re-delivery of the same day is ignored.
    let stale = feed
        .apply(&cx, usage(&a, "2026-10-28", 99, "2026-10-28T00:00:00Z"))
        .await
        .unwrap();
    assert_eq!(stale, FeedOutcome::Stale);
    // The next day, with only one account reporting, counts the other as 0.
    feed.apply(&cx, usage(&a, "2026-10-29", 9, "2026-10-30T02:00:00Z"))
        .await
        .unwrap();
    let weeks = items(&fx, "product.week").await;
    assert_eq!(weeks[0].1["active_users_7d"], 9);
    assert_eq!(
        summary(&fx)
            .await
            .get::<Option<i64>, _>("product_active_users_7d"),
        Some(9)
    );
}

#[tokio::test]
async fn revenue_movements_carry_the_revenue_class_and_restatements_update_by_as_of() {
    let (fx, _) = world().await;
    let feed = feed(&fx);
    let cx = fx.system_cx();
    let key = by_domain();
    feed.apply(
        &cx,
        movement(&key, "mv_1", -30000, "2026-10-28T02:00:00Z", false),
    )
    .await
    .unwrap();
    let all = items(&fx, "revenue.movement").await;
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].2.as_deref(), Some("revenue"));
    assert_eq!(all[0].1["mrr_delta_cents"], -30000);
    assert_eq!(all[0].1["evidence"]["target"], "/revenue/customers/cus_1");
    // A restatement with a later as_of updates the item.
    let restated = feed
        .apply(
            &cx,
            movement(&key, "mv_1", -25000, "2026-10-29T02:00:00Z", true),
        )
        .await
        .unwrap();
    assert_eq!(restated, FeedOutcome::Applied);
    assert_eq!(
        items(&fx, "revenue.movement").await[0].1["mrr_delta_cents"],
        -25000
    );
    // An older restatement does not.
    let older = feed
        .apply(
            &cx,
            movement(&key, "mv_1", -1, "2026-10-28T12:00:00Z", true),
        )
        .await
        .unwrap();
    assert_eq!(older, FeedOutcome::Stale);
    let all = items(&fx, "revenue.movement").await;
    assert_eq!(
        (all.len(), &all[0].1["mrr_delta_cents"]),
        (1, &json!(-25000))
    );
    // A movement without a company is dropped.
    let none: CompanyFact = {
        let mut v = serde_json::to_value(movement(&key, "mv_2", -1, "2026-10-29T02:00:00Z", false))
            .unwrap();
        v["company"] = Value::Null;
        cmd(v)
    };
    assert_eq!(feed.apply(&cx, none).await.unwrap(), FeedOutcome::Unmatched);
}

#[tokio::test]
async fn ab_exposures_upsert_per_variant_and_decisions_are_written_once() {
    let (fx, _) = world().await;
    let ab = fx.entity("AB", 14, "Pricing page", "org", &[]).await;
    let feed = feed(&fx);
    let cx = fx.system_cx();
    let exposure = |variant: &str, date: &str, units: u32, as_of: &str| -> CompanyFact {
        cmd(json!({
            "kind": "ab_exposure", "fact_id": id(), "company": by_domain(), "experiment": experiment(14, ab),
            "variant": variant, "date": date, "units": units, "as_of": as_of,
        }))
    };
    feed.apply(&cx, exposure("A", "2026-10-26", 10, "2026-10-27T02:00:00Z"))
        .await
        .unwrap();
    feed.apply(&cx, exposure("B", "2026-10-26", 12, "2026-10-27T02:00:00Z"))
        .await
        .unwrap();
    feed.apply(&cx, exposure("A", "2026-10-27", 25, "2026-10-28T02:00:00Z"))
        .await
        .unwrap();
    let all = items(&fx, "ab.exposure").await;
    assert_eq!(all.len(), 2, "one item per variant");
    let a = all.iter().find(|i| i.1["variant"] == "A").unwrap();
    assert_eq!(
        (a.1["units"].clone(), a.1["date"].clone()),
        (json!(25), json!("2026-10-27"))
    );
    assert_eq!(a.1["evidence"]["target"], "AB-14");
    let decided = |decision: &str| -> CompanyFact {
        cmd(json!({
            "kind": "ab_decision", "fact_id": id(), "company": by_domain(), "experiment": experiment(14, ab),
            "decision": decision, "occurred_at": "2026-10-28T10:00:00Z",
        }))
    };
    assert_eq!(
        feed.apply(&cx, decided("ship")).await.unwrap(),
        FeedOutcome::Applied
    );
    assert_eq!(
        feed.apply(&cx, decided("stop")).await.unwrap(),
        FeedOutcome::Stale
    );
    let all = items(&fx, "ab.decision").await;
    assert_eq!((all.len(), &all[0].1["decision"]), (1, &json!("ship")));
}

#[tokio::test]
async fn the_summary_follows_web_product_and_revenue_facts() {
    let (fx, company) = world().await;
    let feed = feed(&fx);
    let cx = fx.system_cx();
    let acc = account();
    feed.apply(
        &cx,
        product_account(&acc, "Kestrel QA", "2026-10-01T00:00:00Z"),
    )
    .await
    .unwrap();
    link(&fx, company, &acc).await;
    // Today is 2026-10-28: 2026-10-21 is outside the seven days.
    for (date, views, people) in [
        ("2026-10-21", 100, 50),
        ("2026-10-26", 10, 3),
        ("2026-10-28", 5, 2),
    ] {
        feed.apply(
            &cx,
            web_day(&by_domain(), date, views, people, "2026-10-28T02:00:00Z"),
        )
        .await
        .unwrap();
    }
    feed.apply(&cx, usage(&acc, "2026-10-28", 14, "2026-10-28T02:00:00Z"))
        .await
        .unwrap();
    feed.apply(
        &cx,
        customer(
            Some(&json!({"company": company})),
            "cus_1",
            15000,
            "paying",
            "2026-10-28T02:00:00Z",
        ),
    )
    .await
    .unwrap();
    let s = summary(&fx).await;
    assert_eq!(s.get::<Option<i64>, _>("web_views_7d"), Some(15));
    assert_eq!(s.get::<Option<i64>, _>("web_people_7d"), Some(5));
    assert_eq!(s.get::<Option<i64>, _>("product_active_users_7d"), Some(14));
    assert_eq!(s.get::<Option<i64>, _>("mrr_cents"), Some(15000));
    assert_eq!(
        s.get::<Option<String>, _>("mrr_currency").as_deref(),
        Some("USD")
    );
    assert_eq!(s.get::<Option<i64>, _>("seats"), Some(150));
    assert_eq!(
        s.get::<Option<String>, _>("plan").as_deref(),
        Some("Business")
    );
    assert_eq!(
        s.get::<Option<String>, _>("billing_status").as_deref(),
        Some("paying")
    );
    assert_eq!(
        s.get::<Option<String>, _>("paying_since_text").as_deref(),
        Some("2025-03-01")
    );
    assert_eq!(s.get::<Value, _>("customer_of"), json!(["Quince"]));
    // A past-due customer still counts as a customer; a churned one does not.
    feed.apply(
        &cx,
        customer(
            Some(&json!({"company": company})),
            "cus_1",
            15000,
            "past_due",
            "2026-10-29T02:00:00Z",
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        summary(&fx)
            .await
            .get::<Option<String>, _>("billing_status")
            .as_deref(),
        Some("past_due")
    );
    feed.apply(
        &cx,
        customer(
            Some(&json!({"company": company})),
            "cus_1",
            0,
            "churned",
            "2026-10-30T02:00:00Z",
        ),
    )
    .await
    .unwrap();
    let s = summary(&fx).await;
    assert_eq!(
        s.get::<Option<String>, _>("billing_status").as_deref(),
        Some("churned")
    );
    assert_eq!(s.get::<Value, _>("customer_of"), json!([]));
}

#[tokio::test]
async fn a_customer_fact_without_a_company_clears_it_and_a_delayed_older_fact_cannot_bring_it_back()
{
    let (fx, company) = world().await;
    let feed = feed(&fx);
    let cx = fx.system_cx();
    let mapped = |as_of: &str| {
        customer(
            Some(&json!({"company": company})),
            "cus_1",
            15000,
            "paying",
            as_of,
        )
    };
    feed.apply(&cx, mapped("2026-10-28T02:00:00Z"))
        .await
        .unwrap();
    assert_eq!(
        summary(&fx).await.get::<Option<i64>, _>("mrr_cents"),
        Some(15000)
    );
    let unmapped = feed
        .apply(
            &cx,
            customer(None, "cus_1", 15000, "paying", "2026-10-29T02:00:00Z"),
        )
        .await
        .unwrap();
    assert_eq!(unmapped, FeedOutcome::Applied);
    let s = summary(&fx).await;
    assert_eq!(s.get::<Option<i64>, _>("mrr_cents"), None);
    assert_eq!(s.get::<Value, _>("customer_of"), json!([]));
    // The delayed older "mapped" fact is stale.
    let delayed = feed
        .apply(&cx, mapped("2026-10-28T12:00:00Z"))
        .await
        .unwrap();
    assert_eq!(delayed, FeedOutcome::Stale);
    assert_eq!(summary(&fx).await.get::<Option<i64>, _>("mrr_cents"), None);
    let row = sqlx::query("SELECT company_id FROM crm.revenue_customer")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(row.get::<Option<Uuid>, _>(0), None, "the tombstone stays");
}

#[tokio::test]
async fn product_health_is_kept_with_or_without_a_rule_and_the_company_shows_the_worst() {
    let (fx, company) = world().await;
    let feed = feed(&fx);
    let cx = fx.system_cx();
    let a = account();
    let b = json!({"namespace": "quince", "account_id": "ws-2"});
    for acc in [&a, &b] {
        feed.apply(
            &cx,
            product_account(acc, "Kestrel QA", "2026-10-01T00:00:00Z"),
        )
        .await
        .unwrap();
        link(&fx, company, acc).await;
    }
    let state = |acc: &Value| {
        let (ns, id) = (
            acc["namespace"].as_str().unwrap().to_owned(),
            acc["account_id"].as_str().unwrap().to_owned(),
        );
        let pool = fx.test.admin().clone();
        async move {
            sqlx::query_scalar::<_, Option<String>>(
                "SELECT health FROM crm.product_account WHERE namespace = $1 AND account_id = $2",
            )
            .bind(ns)
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let health_of = || async {
        summary(&fx)
            .await
            .get::<Option<String>, _>("product_health")
    };
    feed.apply(&cx, health(&a, "healthy", "2026-10-10T00:00:00Z"))
        .await
        .unwrap();
    feed.apply(&cx, health(&b, "at_risk", "2026-10-11T00:00:00Z"))
        .await
        .unwrap();
    assert_eq!(health_of().await.as_deref(), Some("at_risk"));
    feed.apply(&cx, health(&a, "dormant", "2026-10-12T00:00:00Z"))
        .await
        .unwrap();
    assert_eq!(health_of().await.as_deref(), Some("dormant"));
    // A stale fact is ignored.
    let stale = feed
        .apply(&cx, health(&a, "healthy", "2026-10-11T12:00:00Z"))
        .await
        .unwrap();
    assert_eq!(stale, FeedOutcome::Stale);
    assert_eq!(state(&a).await.as_deref(), Some("dormant"));
    // Recoveries are kept.
    feed.apply(&cx, health(&a, "healthy", "2026-10-13T00:00:00Z"))
        .await
        .unwrap();
    assert_eq!(state(&a).await.as_deref(), Some("healthy"));
    assert_eq!(
        health_of().await.as_deref(),
        Some("at_risk"),
        "ws-2 is still at risk"
    );
    feed.apply(&cx, health(&b, "healthy", "2026-10-14T00:00:00Z"))
        .await
        .unwrap();
    assert_eq!(health_of().await.as_deref(), Some("healthy"));
}

#[tokio::test]
async fn applying_the_same_facts_in_reverse_order_gives_the_same_items_and_summary() {
    async fn run(reverse: bool) -> (Vec<(String, Value, Option<String>)>, Vec<Value>) {
        let (fx, company) = world().await;
        let ab = fx
            .entity_as(
                Uuid::from_u128(0xab14),
                "AB",
                14,
                "Pricing page",
                "org",
                &[],
            )
            .await;
        let feed = feed(&fx);
        let cx = fx.system_cx();
        let acc = account();
        feed.apply(
            &cx,
            product_account(&acc, "Kestrel QA", "2026-10-01T00:00:00Z"),
        )
        .await
        .unwrap();
        link(&fx, company, &acc).await;
        let mut facts = vec![
            web_day(&by_domain(), "2026-10-27", 4, 2, "2026-10-28T02:00:00Z"),
            web_day(&by_domain(), "2026-10-27", 9, 3, "2026-10-28T09:00:00Z"),
            web_day(&by_domain(), "2026-10-26", 1, 1, "2026-10-27T02:00:00Z"),
            usage(&acc, "2026-10-26", 4, "2026-10-27T02:00:00Z"),
            usage(&acc, "2026-10-27", 7, "2026-10-28T02:00:00Z"),
            usage(&acc, "2026-10-27", 6, "2026-10-28T01:00:00Z"),
            health(&acc, "at_risk", "2026-10-26T00:00:00Z"),
            health(&acc, "healthy", "2026-10-27T00:00:00Z"),
            customer(
                Some(&json!({"company": company})),
                "cus_1",
                15000,
                "paying",
                "2026-10-28T02:00:00Z",
            ),
            customer(None, "cus_1", 15000, "paying", "2026-10-29T02:00:00Z"),
            customer(
                Some(&json!({"company": company})),
                "cus_2",
                5000,
                "past_due",
                "2026-10-28T02:00:00Z",
            ),
            movement(&by_domain(), "mv_1", -30000, "2026-10-28T02:00:00Z", false),
            movement(&by_domain(), "mv_1", -25000, "2026-10-29T02:00:00Z", true),
            cmd(json!({
                "kind": "ab_exposure", "fact_id": id(), "company": by_domain(), "experiment": experiment(14, ab),
                "variant": "A", "date": "2026-10-26", "units": 10, "as_of": "2026-10-27T02:00:00Z",
            })),
            cmd(json!({
                "kind": "ab_exposure", "fact_id": id(), "company": by_domain(), "experiment": experiment(14, ab),
                "variant": "A", "date": "2026-10-27", "units": 25, "as_of": "2026-10-28T02:00:00Z",
            })),
        ];
        if reverse {
            facts.reverse();
        }
        for fact in facts {
            feed.apply(&cx, fact).await.unwrap();
        }
        let mut all = items(&fx, "%").await;
        all.retain(|i| !i.0.starts_with("crm."));
        all.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.to_string().cmp(&b.1.to_string())));
        let s = summary(&fx).await;
        let columns = [
            "web_views_7d",
            "web_people_7d",
            "product_active_users_7d",
            "product_health",
            "mrr_cents",
            "mrr_currency",
            "seats",
            "plan",
            "billing_status",
            "customer_of",
        ];
        let values = columns
            .iter()
            .map(|c| {
                s.try_get::<Option<Value>, _>(*c)
                    .or_else(|_| s.try_get::<Option<i32>, _>(*c).map(|v| v.map(Value::from)))
                    .or_else(|_| s.try_get::<Option<i64>, _>(*c).map(|v| v.map(Value::from)))
                    .or_else(|_| {
                        s.try_get::<Option<String>, _>(*c)
                            .map(|v| v.map(Value::from))
                    })
                    .unwrap()
                    .unwrap_or(Value::Null)
            })
            .collect();
        (all, values)
    }
    let forward = run(false).await;
    let backward = run(true).await;
    assert_eq!(forward.0, backward.0);
    assert_eq!(forward.1, backward.1);
    assert!(!forward.0.is_empty());
}

#[tokio::test]
async fn the_timeline_carries_text_and_evidence_and_hides_revenue_from_others() {
    let (fx, _) = world().await;
    let feed = feed(&fx);
    let cx = fx.system_cx();
    feed.apply(
        &cx,
        movement(&by_domain(), "mv_1", -30000, "2026-10-28T02:00:00Z", false),
    )
    .await
    .unwrap();
    feed.apply(
        &cx,
        web_day(&by_domain(), "2026-10-27", 12, 3, "2026-10-28T02:00:00Z"),
    )
    .await
    .unwrap();
    let page = fx
        .service
        .timeline(&fx.cx(member(1)), "C-1", &[], None, None)
        .await
        .unwrap();
    let kinds: Vec<&str> = page.items.iter().map(|i| i.kind.as_str()).collect();
    assert!(kinds.contains(&"web.day"));
    assert!(
        !kinds.contains(&"revenue.movement"),
        "a member without dc:revenue does not see it"
    );
    assert_eq!(page.hidden_count, 1);
    let day = page.items.iter().find(|i| i.kind == "web.day").unwrap();
    assert_eq!(
        day.text.as_deref(),
        Some("12 pageviews from 3 people, top page /pricing")
    );
    let holder = fx
        .service
        .timeline(
            &fx.cx(crate::support::revenue_member(2)),
            "C-1",
            &[],
            None,
            None,
        )
        .await
        .unwrap();
    let movement = holder
        .items
        .iter()
        .find(|i| i.kind == "revenue.movement")
        .unwrap();
    assert_eq!(
        movement.text.as_deref(),
        Some("Contraction \u{2212}$300 MRR (130 \u{2192} 150 seats)")
    );
    assert_eq!(
        movement.evidence.as_ref().unwrap().target,
        "/revenue/customers/cus_1"
    );
    assert_eq!(holder.hidden_count, 0);
}

// ------------------------------------------------------------------------- zero web days (M5)

#[tokio::test]
async fn a_newer_zero_web_day_deletes_the_item_and_lowers_the_summary() {
    let (fx, _) = world().await;
    let feed = feed(&fx);
    let cx = fx.system_cx();
    for (date, views, people) in [("2026-10-27", 6, 2), ("2026-10-28", 9, 3)] {
        feed.apply(
            &cx,
            web_day(&by_domain(), date, views, people, "2026-10-28T02:00:00Z"),
        )
        .await
        .unwrap();
    }
    assert_eq!(
        summary(&fx).await.get::<Option<i64>, _>("web_views_7d"),
        Some(15)
    );
    // The day was emptied by an identity change: a newer zero fact retracts it.
    let outcome = feed
        .apply(
            &cx,
            web_day(&by_domain(), "2026-10-28", 0, 0, "2026-10-28T09:00:00Z"),
        )
        .await
        .unwrap();
    assert_eq!(outcome, FeedOutcome::Applied);
    let left = items(&fx, "web.day").await;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].1["date"], "2026-10-27");
    let s = summary(&fx).await;
    assert_eq!(s.get::<Option<i64>, _>("web_views_7d"), Some(6));
    assert_eq!(s.get::<Option<i64>, _>("web_people_7d"), Some(2));
    // Retracting the last day leaves "no web data".
    feed.apply(
        &cx,
        web_day(&by_domain(), "2026-10-27", 0, 0, "2026-10-28T09:00:00Z"),
    )
    .await
    .unwrap();
    assert!(items(&fx, "web.day").await.is_empty());
    let s = summary(&fx).await;
    assert_eq!(s.get::<Option<i64>, _>("web_views_7d"), None);
    assert_eq!(s.get::<Option<i64>, _>("web_people_7d"), None);
}

#[tokio::test]
async fn an_older_zero_web_day_is_stale_and_changes_nothing() {
    let (fx, _) = world().await;
    let feed = feed(&fx);
    let cx = fx.system_cx();
    feed.apply(
        &cx,
        web_day(&by_domain(), "2026-10-28", 9, 3, "2026-10-28T09:00:00Z"),
    )
    .await
    .unwrap();
    let outcome = feed
        .apply(
            &cx,
            web_day(&by_domain(), "2026-10-28", 0, 0, "2026-10-28T02:00:00Z"),
        )
        .await
        .unwrap();
    assert_eq!(outcome, FeedOutcome::Stale);
    assert_eq!(items(&fx, "web.day").await.len(), 1);
    assert_eq!(
        summary(&fx).await.get::<Option<i64>, _>("web_views_7d"),
        Some(9)
    );
}

#[tokio::test]
async fn a_zero_web_day_without_an_item_inserts_nothing() {
    let (fx, _) = world().await;
    let feed = feed(&fx);
    let cx = fx.system_cx();
    let outcome = feed
        .apply(
            &cx,
            web_day(&by_domain(), "2026-10-28", 0, 0, "2026-10-28T02:00:00Z"),
        )
        .await
        .unwrap();
    assert_eq!(outcome, FeedOutcome::Applied);
    assert!(items(&fx, "web.day").await.is_empty());
    assert_eq!(
        count(&fx, "company_summary WHERE web_views_7d IS NOT NULL").await,
        0
    );
    assert_eq!(count(&fx, "timeline_item WHERE kind = 'web.day'").await, 0);
}
