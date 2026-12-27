//! The company summary refresh costs a constant number of statements (audit P11): refreshing N
//! companies is one set of statements for any N, the advisory locks keep their key, the result
//! equals what the earlier per-company statements wrote (kept below as literal SQL), and the
//! batch callers (a meeting, a reconcile page, an account link) refresh once per call.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Date;
use wrapt_crm_api::LinkAccount;
use wrapt_testkit::statements::capture;

use crate::support::{Fx, SYSTEM, cmd, member};

const TODAY: &str = "2026-12-02T10:00:00Z";
const PROJECT: &str = "01930000-0000-7000-8000-00000000de01";

fn is_upsert(s: &str) -> bool {
    s.contains("INSERT INTO crm.company_summary")
}

/// The set form of the lock statement (the per-company form has no `unnest`).
fn is_set_lock(s: &str) -> bool {
    s.contains("crm.aggregate:") && s.contains("unnest")
}

fn is_any_lock(s: &str) -> bool {
    s.contains("crm.aggregate:")
}

/// Inserts `n` live companies numbered from `base + 1`, oldest number first.
async fn companies(fx: &Fx, n: i64, base: i64) -> Vec<Uuid> {
    let rows = sqlx::query(
        "INSERT INTO crm.company (id, number, name, status, created_by, updated_by, created_via, \
         updated_via, origin, project_id) \
         SELECT gen_random_uuid(), $2 + g, 'Fixture ' || ($2 + g), 'active', $1::uuid, $1::uuid, \
           '{}', '{}', 'manual', $4::uuid FROM generate_series(1, $3) g RETURNING number, id",
    )
    .bind(Uuid::parse_str(SYSTEM).unwrap())
    .bind(base)
    .bind(n)
    .bind(Uuid::parse_str(PROJECT).unwrap())
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    let mut rows: Vec<(i64, Uuid)> = rows
        .iter()
        .map(|r| (r.get("number"), r.get("id")))
        .collect();
    rows.sort();
    rows.into_iter().map(|r| r.1).collect()
}

async fn item(fx: &Fx, company: Uuid, kind: &str, at: &str, payload: Value, key: &str) {
    sqlx::query(
        "INSERT INTO crm.timeline_item (id, company_id, occurred_at, kind, source_module, \
         visibility_ref, visibility_entity_id, dedupe_key, payload, updated_at) \
         VALUES ($1, $2, $3::timestamptz, $4, 'test', 'C-0', $2, $5, $6, now())",
    )
    .bind(Uuid::now_v7())
    .bind(company)
    .bind(at)
    .bind(kind)
    .bind(format!("{key}:{company}"))
    .bind(payload)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn account(
    fx: &Fx,
    company: Uuid,
    name: &str,
    status: &str,
    health: Option<&str>,
    usage: &[(&str, i64)],
) {
    sqlx::query(
        "INSERT INTO crm.company_account (namespace, account_id, company_id, link_source, status, \
         linked_at, updated_at) VALUES ('quince', $1, $2, 'manual', $3, now(), now())",
    )
    .bind(name)
    .bind(company)
    .bind(status)
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO crm.product_account (namespace, account_id, name, health, health_as_of) \
         VALUES ('quince', $1, $1, $2, now())",
    )
    .bind(name)
    .bind(health)
    .execute(fx.test.admin())
    .await
    .unwrap();
    for (date, users) in usage {
        sqlx::query(
            "INSERT INTO crm.account_usage (namespace, account_id, date, active_users_7d, as_of) \
             VALUES ('quince', $1, $2::date, $3, now())",
        )
        .bind(name)
        .bind(date)
        .bind(users)
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
}

#[allow(clippy::too_many_arguments)]
async fn customer(
    fx: &Fx,
    company: Uuid,
    tag: &str,
    currency: &str,
    mrr: i64,
    status: &str,
    seats: Option<i64>,
    plan: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO crm.revenue_customer (source_id, customer_ref, company_id, source_label, \
         currency, mrr_cents, plan, billing_interval, seats, status, paying_since, as_of) \
         VALUES ('quince', $1, $2, 'Quince', $3, $4, $5, 'month', $6, $7, '2025-03-01', now())",
    )
    .bind(format!("{company}-{tag}"))
    .bind(company)
    .bind(currency)
    .bind(mrr)
    .bind(plan)
    .bind(seats)
    .bind(status)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

/// Web days, accounts with usage and health, revenue customers and meeting items, varied by the
/// position of the company in `ids`. Company 0 has the most of everything; every seventh has none.
async fn seed_signals(fx: &Fx, ids: &[Uuid]) {
    fx.clock.set(TODAY.parse().unwrap());
    for (i, id) in ids.iter().enumerate() {
        let id = *id;
        let i = i64::try_from(i).unwrap();
        if i % 3 == 0 {
            for (n, (day, views)) in [
                ("2026-11-30", 10 + i),
                ("2026-12-01", 20),
                ("2026-11-10", 99),
            ]
            .into_iter()
            .enumerate()
            {
                item(
                    fx,
                    id,
                    "web.day",
                    &format!("{day}T00:00:00Z"),
                    json!({"date": day, "pageviews": views, "people": 2 + i % 3}),
                    &format!("web.day{n}"),
                )
                .await;
            }
        } else if i % 7 == 1 {
            // Only a day outside the window: zero, not NULL.
            item(
                fx,
                id,
                "web.day",
                "2026-11-10T00:00:00Z",
                json!({"date": "2026-11-10", "pageviews": 5, "people": 1}),
                "web.day",
            )
            .await;
        }
        item(
            fx,
            id,
            "note.added",
            "2026-11-20T09:00:00Z",
            json!({}),
            "note",
        )
        .await;
        if i % 2 == 0 {
            item(
                fx,
                id,
                "meeting.held",
                "2026-11-25T09:00:00Z",
                json!({}),
                "held",
            )
            .await;
        }
        if i % 4 == 1 {
            item(
                fx,
                id,
                "meeting.scheduled",
                "2026-12-09T09:00:00Z",
                json!({}),
                "sched",
            )
            .await;
        }
        if i % 5 == 2 {
            // A private meeting later than everything else leaves no trace in the summary.
            item(
                fx,
                id,
                "meeting.held",
                "2026-12-01T09:00:00Z",
                json!({"private": true, "title": "Private meeting"}),
                "private",
            )
            .await;
        }
        if i % 2 == 0 {
            let health = ["healthy", "at_risk", "dormant"][usize::try_from(i % 3).unwrap()];
            account(
                fx,
                id,
                &format!("a{id}"),
                "linked",
                Some(health),
                &[("2026-11-29", 4), ("2026-12-01", 7 + i % 4)],
            )
            .await;
            if i % 4 == 0 {
                // A second account, healthier, reporting on an older newest date.
                account(
                    fx,
                    id,
                    &format!("b{id}"),
                    "linked",
                    Some("healthy"),
                    &[("2026-11-30", 3)],
                )
                .await;
            }
            if i % 6 == 0 {
                // Unlinked: its newer usage and dormant health must not count.
                account(
                    fx,
                    id,
                    &format!("c{id}"),
                    "unlinked",
                    Some("dormant"),
                    &[("2026-12-02", 50)],
                )
                .await;
            }
            if i % 8 == 2 {
                account(fx, id, &format!("d{id}"), "linked", None, &[]).await;
            }
        }
        match i % 8 {
            0 | 4 => {
                customer(fx, id, "usd", "USD", 5000, "paying", Some(10), Some("Team")).await;
                customer(
                    fx,
                    id,
                    "eur",
                    "EUR",
                    9000,
                    "paying",
                    Some(5),
                    Some("Business"),
                )
                .await;
                customer(fx, id, "gbp", "GBP", 100, "churned", None, None).await;
            }
            1 | 5 => customer(fx, id, "gbp", "GBP", 700, "churned", None, None).await,
            2 | 6 => {
                customer(
                    fx,
                    id,
                    "usd",
                    "USD",
                    5000,
                    "past_due",
                    Some(3),
                    Some("Team"),
                )
                .await;
            }
            3 => customer(fx, id, "usd", "USD", 0, "never_paid", None, None).await,
            _ => {}
        }
    }
}

async fn refresh(fx: &Fx, ids: &[Uuid]) -> Vec<String> {
    let cx = fx.cx(member(1));
    let mut tx = wrapt_db::Tx::begin(&fx.deps.db, wrapt_crm::SCHEMA, &cx)
        .await
        .unwrap();
    let cap = capture();
    wrapt_crm::refresh_summaries_for_tests(fx.deps.clone(), &mut tx, ids)
        .await
        .unwrap();
    let statements = cap.finish();
    tx.commit().await.unwrap();
    statements
}

// ------------------------------------------------------------------ the old per-company SQL

async fn old_canonical(conn: &mut sqlx::PgConnection, id: Uuid) -> Uuid {
    let mut at = id;
    for _ in 0..8 {
        let next: Option<Option<Uuid>> = sqlx::query_scalar(
            "SELECT merged_into_id FROM crm.company WHERE id = $1 FOR KEY SHARE",
        )
        .bind(at)
        .fetch_optional(&mut *conn)
        .await
        .unwrap();
        match next.flatten() {
            Some(next) => at = next,
            None => break,
        }
    }
    at
}

/// `refresh_summary` and `refresh_signal_columns` as they were before the set form, for the
/// columns SQL computes (the revenue columns come from a Rust function and are checked against
/// literal expectations instead).
async fn old_refresh(fx: &Fx, conn: &mut sqlx::PgConnection, company: Uuid) {
    let company = old_canonical(conn, company).await;
    let now = fx.deps.clock.now();
    sqlx::query(
        "INSERT INTO crm.company_summary (company_id, last_activity_at, last_meeting_at, \
             next_meeting_at, refreshed_at) \
         SELECT c.id, \
             max(t.occurred_at) FILTER (WHERE t.occurred_at <= $1), \
             max(t.occurred_at) FILTER (WHERE t.kind = 'meeting.held'), \
             min(t.occurred_at) FILTER (WHERE t.kind = 'meeting.scheduled' AND t.occurred_at >= $1), \
             $1 \
         FROM crm.company c LEFT JOIN crm.timeline_item t ON t.company_id = c.id \
             AND (t.payload->>'private') IS DISTINCT FROM 'true' \
         WHERE c.id = $2 GROUP BY c.id \
         ON CONFLICT (company_id) DO UPDATE SET last_activity_at = EXCLUDED.last_activity_at, \
             last_meeting_at = EXCLUDED.last_meeting_at, next_meeting_at = EXCLUDED.next_meeting_at, \
             refreshed_at = EXCLUDED.refreshed_at",
    )
    .bind(now)
    .bind(company)
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('crm.aggregate:' || $1::text, 0))")
        .bind(company)
        .execute(&mut *conn)
        .await
        .unwrap();
    let today = Date::from_jiff(now.as_jiff().to_zoned(jiff::tz::TimeZone::UTC).date()).unwrap();
    sqlx::query(
        "UPDATE crm.company_summary SET \
           web_views_7d = (SELECT CASE WHEN count(*) = 0 THEN NULL ELSE COALESCE(sum( \
               (payload->>'pageviews')::bigint) FILTER (WHERE (payload->>'date')::date \
               BETWEEN $2::date - 6 AND $2::date), 0)::bigint END \
             FROM crm.timeline_item WHERE company_id = $1 AND kind = 'web.day'), \
           web_people_7d = (SELECT CASE WHEN count(*) = 0 THEN NULL ELSE COALESCE(sum( \
               (payload->>'people')::bigint) FILTER (WHERE (payload->>'date')::date \
               BETWEEN $2::date - 6 AND $2::date), 0)::bigint END \
             FROM crm.timeline_item WHERE company_id = $1 AND kind = 'web.day') \
         WHERE company_id = $1",
    )
    .bind(company)
    .bind(today)
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query(
        "WITH linked AS (SELECT namespace, account_id FROM crm.company_account \
             WHERE company_id = $1 AND status = 'linked'), \
         newest AS (SELECT max(u.date) AS d FROM crm.account_usage u \
             JOIN linked l ON l.namespace = u.namespace AND l.account_id = u.account_id) \
         UPDATE crm.company_summary SET \
           product_active_users_7d = (SELECT CASE WHEN n.d IS NULL THEN NULL ELSE \
               (SELECT COALESCE(sum(u.active_users_7d), 0)::bigint FROM crm.account_usage u \
                JOIN linked l ON l.namespace = u.namespace AND l.account_id = u.account_id \
                WHERE u.date = n.d) END FROM newest n), \
           product_health = (SELECT p.health FROM crm.product_account p \
                JOIN linked l ON l.namespace = p.namespace AND l.account_id = p.account_id \
                WHERE p.health IS NOT NULL \
                ORDER BY CASE p.health WHEN 'dormant' THEN 0 WHEN 'at_risk' THEN 1 ELSE 2 END \
                LIMIT 1) \
         WHERE company_id = $1",
    )
    .bind(company)
    .execute(&mut *conn)
    .await
    .unwrap();
}

const REVENUE_KEYS: [&str; 7] = [
    "mrr_cents",
    "mrr_currency",
    "seats",
    "plan",
    "billing_status",
    "paying_since",
    "customer_of",
];

/// Every summary row as JSON, the revenue columns split off.
async fn snapshot(fx: &Fx) -> (BTreeMap<Uuid, Value>, BTreeMap<Uuid, Value>) {
    let rows = sqlx::query("SELECT company_id, to_jsonb(s) AS row FROM crm.company_summary s")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    let (mut rest, mut revenue) = (BTreeMap::new(), BTreeMap::new());
    for r in rows {
        let id: Uuid = r.get("company_id");
        let mut row: Value = r.get("row");
        let mut rev = serde_json::Map::new();
        for key in REVENUE_KEYS {
            rev.insert(
                key.to_owned(),
                row.as_object_mut().unwrap().remove(key).unwrap(),
            );
        }
        rest.insert(id, row);
        revenue.insert(id, Value::Object(rev));
    }
    (rest, revenue)
}

#[tokio::test]
async fn refreshing_n_companies_costs_the_same_statements_for_any_n() {
    let fx = Fx::new().await;
    let ids = companies(&fx, 100, 1000).await;
    seed_signals(&fx, &ids).await;
    let mut counts = Vec::new();
    for n in [1_usize, 10, 100] {
        let statements = refresh(&fx, &ids[..n]).await;
        println!("refresh_summaries({n}): {} statements", statements.len());
        counts.push(statements.len());
    }
    assert!(counts.iter().all(|c| *c == counts[0]), "{counts:?}");
    assert!(counts[0] <= 8, "{counts:?}");
}

#[tokio::test]
async fn the_set_refresh_writes_what_the_per_company_statements_wrote() {
    let fx = Fx::new().await;
    let ids = companies(&fx, 24, 1000).await;
    // A merged company: its refresh goes to the survivor.
    let merged = companies(&fx, 1, 2000).await[0];
    sqlx::query("UPDATE crm.company SET status = 'merged', merged_into_id = $2 WHERE id = $1")
        .bind(merged)
        .bind(ids[0])
        .execute(fx.test.admin())
        .await
        .unwrap();
    seed_signals(&fx, &ids).await;
    let mut all = vec![merged];
    all.extend(&ids);

    let mut conn = fx.test.admin().acquire().await.unwrap();
    let mut tx = sqlx::Connection::begin(&mut *conn).await.unwrap();
    for id in &all {
        old_refresh(&fx, &mut tx, *id).await;
    }
    tx.commit().await.unwrap();
    drop(conn);
    let (old, _) = snapshot(&fx).await;
    sqlx::query("DELETE FROM crm.company_summary")
        .execute(fx.test.admin())
        .await
        .unwrap();

    refresh(&fx, &all).await;
    let (new, revenue) = snapshot(&fx).await;
    assert_eq!(old.len(), ids.len(), "no summary for the merged company");
    assert_eq!(new, old);
    // Spot checks that the fixture exercised the cases: NULL web numbers, health order, the
    // newest usage date and an excluded unlinked account.
    let at = |i: usize, key: &str| new[&ids[i]][key].clone();
    assert_eq!(at(1, "web_views_7d"), json!(0));
    assert_eq!(at(2, "web_views_7d"), Value::Null);
    assert_eq!(at(0, "web_views_7d"), json!(30));
    assert_eq!(at(0, "product_health"), json!("healthy"));
    assert_eq!(at(2, "product_health"), json!("dormant"));
    assert_eq!(at(4, "product_health"), json!("at_risk"));
    assert_eq!(at(0, "product_active_users_7d"), json!(7));
    assert_eq!(at(1, "product_active_users_7d"), Value::Null);
    // The private meeting of 2026-12-01 is not the last meeting of company 2.
    assert_eq!(
        at(2, "last_meeting_at").as_str().unwrap()[..10],
        *"2026-11-25"
    );
    // Revenue columns: the largest currency wins, past_due, churned and never_paid shapes, and
    // companies with no customers stay empty.
    let r = |i: usize| revenue[&ids[i]].clone();
    assert_eq!(r(0)["mrr_currency"], json!("EUR"));
    assert_eq!(r(0)["mrr_cents"], json!(9000));
    assert_eq!(r(0)["seats"], json!(5));
    assert_eq!(r(0)["plan"], json!("Business"));
    assert_eq!(r(0)["billing_status"], json!("paying"));
    assert_eq!(r(0)["customer_of"], json!(["Quince"]));
    assert_eq!(r(1)["billing_status"], json!("churned"));
    assert_eq!(r(1)["mrr_cents"], json!(0));
    assert_eq!(r(2)["billing_status"], json!("past_due"));
    assert_eq!(r(3)["billing_status"], json!("never_paid"));
    assert_eq!(r(7)["mrr_cents"], Value::Null);
    assert_eq!(r(7)["customer_of"], json!([]));
}

#[tokio::test]
async fn the_set_refresh_holds_the_aggregate_lock_of_every_company() {
    let fx = Fx::new().await;
    let ids = companies(&fx, 4, 1000).await;
    let cx = fx.cx(member(1));
    let mut tx = wrapt_db::Tx::begin(&fx.deps.db, wrapt_crm::SCHEMA, &cx)
        .await
        .unwrap();
    wrapt_crm::refresh_summaries_for_tests(fx.deps.clone(), &mut tx, &ids[..3])
        .await
        .unwrap();
    // Another connection cannot take the keys `lock_aggregates` uses, except the untouched one.
    let mut other = fx.test.admin().begin().await.unwrap();
    let mut got = Vec::new();
    for id in &ids {
        got.push(
            sqlx::query_scalar::<_, bool>(
                "SELECT pg_try_advisory_xact_lock(hashtextextended('crm.aggregate:' || $1::text, 0))",
            )
            .bind(id)
            .fetch_one(&mut *other)
            .await
            .unwrap(),
        );
    }
    other.rollback().await.unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(got, [false, false, false, true]);
}

#[tokio::test]
async fn the_summary_upsert_takes_its_rows_in_id_order() {
    let fx = Fx::new().await;
    let ids = companies(&fx, 3, 1000).await;
    let statements = refresh(&fx, &ids).await;
    let upsert = statements
        .iter()
        .find(|s| is_upsert(s))
        .expect("the summary upsert");
    let order = upsert.find("ORDER BY c.id");
    let conflict = upsert.find("ON CONFLICT");
    assert!(
        matches!((order, conflict), (Some(o), Some(c)) if o < c),
        "the upsert must order its rows before ON CONFLICT: {upsert}"
    );
}

/// Two refreshes over the same companies listed in opposite orders must not deadlock on the
/// summary rows. (A true deadlock is timing-dependent; the structural test above is the one
/// that fails before the fix, this one passes before it too.)
#[tokio::test]
async fn concurrent_refreshes_of_overlapping_sets_do_not_deadlock() {
    let fx = Fx::new().await;
    let ids = companies(&fx, 3, 1000).await;
    seed_signals(&fx, &ids).await;
    let forward = vec![ids[0], ids[1], ids[2]];
    let backward = vec![ids[2], ids[1], ids[0]];
    for _ in 0..5 {
        let (a, b) = tokio::join!(
            refresh_checked(&fx, &forward),
            refresh_checked(&fx, &backward)
        );
        a.expect("forward refresh");
        b.expect("backward refresh");
    }
}

async fn refresh_checked(fx: &Fx, ids: &[Uuid]) -> Result<(), String> {
    let cx = fx.cx(member(1));
    let mut tx = wrapt_db::Tx::begin(&fx.deps.db, wrapt_crm::SCHEMA, &cx)
        .await
        .map_err(|e| format!("{e:?}"))?;
    wrapt_crm::refresh_summaries_for_tests(fx.deps.clone(), &mut tx, ids)
        .await
        .map_err(|e| format!("{e:?}"))?;
    tx.commit().await.map_err(|e| format!("{e:?}"))
}

// ------------------------------------------------------------------------ the callers

fn counts(statements: &[String]) -> (usize, usize, usize) {
    (
        statements.iter().filter(|s| is_upsert(s)).count(),
        statements.iter().filter(|s| is_set_lock(s)).count(),
        statements.iter().filter(|s| is_any_lock(s)).count(),
    )
}

async fn meeting_with(fx: &Fx, n: i64, number: i64, base: i64) -> (usize, usize) {
    let ids = companies(fx, n, base).await;
    let refs: Vec<String> = (1..=n).map(|g| format!("C-{}", base + g)).collect();
    let id = fx.entity("M", number, "Kickoff", "org", &[]).await;
    fx.clock.set(TODAY.parse().unwrap());
    let fact: wrapt_crm_api::MeetingFact = cmd(json!({
        "event_id": Uuid::now_v7(), "kind": "scheduled", "meeting_ref": format!("M-{number}"),
        "meeting_id": id, "version": 1, "starts_at": "2026-12-09T15:00:00Z",
        "title": "Kickoff", "company_refs": refs,
    }));
    let feed = wrapt_crm::meeting_feed(fx.deps.clone());
    let cap = capture();
    feed.apply(&fx.system_cx(), fact).await.unwrap();
    let statements = cap.finish();
    let held: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM crm.company_summary WHERE company_id = ANY($1) \
         AND next_meeting_at IS NOT NULL",
    )
    .bind(&ids)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(held, n, "every company's summary shows the meeting");
    let (upserts, set_locks, _) = counts(&statements);
    (upserts, set_locks)
}

#[tokio::test]
async fn a_meeting_refreshes_its_companies_once_whatever_their_number() {
    let fx = Fx::new().await;
    let two = meeting_with(&fx, 2, 43, 1000).await;
    let ten = meeting_with(&fx, 10, 44, 2000).await;
    println!("meeting: {two:?} for 2 companies, {ten:?} for 10");
    assert_eq!(two, (1, 1));
    assert_eq!(ten, (1, 1));
}

async fn reconcile_locks(n: i64) -> usize {
    let fx = Fx::new().await;
    companies(&fx, n, 1000).await;
    let cap = capture();
    fx.run_job("crm.reconcile").await;
    let statements = cap.finish();
    let summaries: i64 = fx.count_summaries().await;
    assert_eq!(summaries, n);
    statements.iter().filter(|s| is_any_lock(s)).count()
}

impl Fx {
    async fn count_summaries(&self) -> i64 {
        self.scalar("SELECT count(*) FROM crm.company_summary")
            .await
    }
}

#[tokio::test]
async fn a_reconcile_page_takes_its_locks_in_one_statement() {
    let (ten, hundred) = (reconcile_locks(10).await, reconcile_locks(100).await);
    println!("reconcile lock statements: {ten} for 10 companies, {hundred} for 100");
    assert_eq!((ten, hundred), (1, 1));
}

/// A company and an account with usage in `weeks` ISO weeks.
async fn linked_world(fx: &Fx, name: &str, weeks: i64) -> (String, String) {
    let created = fx
        .service
        .create_company(&fx.cx(member(1)), cmd(json!({"name": name, "deal": {}})))
        .await
        .unwrap();
    let account_id = format!("w{weeks}x{}", name.len());
    sqlx::query(
        "INSERT INTO crm.product_account (namespace, account_id, name, health, health_as_of) \
         VALUES ('quince', $1, $1, 'healthy', now())",
    )
    .bind(&account_id)
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO crm.account_usage (namespace, account_id, date, active_users_7d, as_of) \
         SELECT 'quince', $1, ('2026-12-01'::date - (7 * g)::int), 5 + g, now() \
         FROM generate_series(0, $2 - 1) g",
    )
    .bind(&account_id)
    .bind(weeks)
    .execute(fx.test.admin())
    .await
    .unwrap();
    (created.key, format!("quince:{account_id}"))
}

async fn link(fx: &Fx, company: &str, account: &str) -> (usize, usize) {
    let cx = fx.cx(member(1));
    let cap = capture();
    fx.service
        .link_account(
            &cx,
            company,
            LinkAccount {
                account_ref: account.to_owned(),
            },
        )
        .await
        .unwrap();
    let statements = cap.finish();
    let (upserts, set_locks, _) = counts(&statements);
    (upserts, set_locks)
}

#[tokio::test]
async fn linking_an_account_refreshes_each_summary_once_whatever_the_weeks() {
    let fx = Fx::new().await;
    fx.clock.set(TODAY.parse().unwrap());
    let (one, one_account) = linked_world(&fx, "One Week Co", 1).await;
    let (six, six_account) = linked_world(&fx, "Six Weeks Co", 6).await;
    let a = link(&fx, &one, &one_account).await;
    let b = link(&fx, &six, &six_account).await;
    // A move between two companies is still one refresh for both.
    let moved = link(&fx, &one, &six_account).await;
    println!("link: {a:?} (1 week), {b:?} (6 weeks), {moved:?} (move)");
    assert_eq!(a, (1, 1));
    assert_eq!(b, (1, 1));
    assert_eq!(moved, (1, 1));
    // Both summaries reflect the move.
    let users: Vec<Option<i64>> = sqlx::query_scalar(
        "SELECT product_active_users_7d FROM crm.company_summary s \
         JOIN crm.company c ON c.id = s.company_id ORDER BY c.number",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(users, [Some(10), None]);
}
